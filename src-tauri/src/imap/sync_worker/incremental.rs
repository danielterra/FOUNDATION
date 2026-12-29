//! Read-only IMAP capture. The occurrence cursor and the domain transform have
//! independent durability boundaries (RAW page, then per-item local ACK).
// @story foundation:UserStory_1797330106330
// @ac foundation:AcceptanceCriterion_1797330175132
// @ac foundation:AcceptanceCriterion_1797330175150
use super::*;
use crate::data_sync::{checkpoint, staging};
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize, Debug, PartialEq)]
struct Cursor {
    uid_validity: u32,
    last_uid: u32,
    // Original opt-in boundary, retained across mailbox rebuilds.
    since: i64,
    // If interrupted while rebuilding an epoch, the next run must still
    // exclude pre-existing mail until this frozen high-water mark.
    reconcile_through: Option<u32>,
}

fn partition(account: &str, folder: &str) -> String {
    let folder = if folder.eq_ignore_ascii_case("INBOX") {
        "INBOX"
    } else {
        folder
    };
    format!(
        "imap:{}",
        hex::encode(sha2::Sha256::digest(format!("{account}\0{folder}")))
    )
}

pub(super) fn scan(
    account: &AccountConfig,
    db: &DbExecutor,
    app: Option<&AppHandle>,
    cancel: &watch::Receiver<bool>,
) -> Result<usize, String> {
    if account.monitored_folders.is_empty()
        || account
            .monitored_folders
            .iter()
            .any(|s| s.trim().is_empty())
    {
        return Err("Select at least one IMAP mailbox before synchronization".into());
    }
    let tcp = tcp_connect(&account.host, account.port)?;
    let timeout = Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS));
    tcp.set_read_timeout(timeout).map_err(|e| e.to_string())?;
    tcp.set_write_timeout(timeout).map_err(|e| e.to_string())?;
    if account.use_tls {
        let stream = native_tls::TlsConnector::new()
            .map_err(|e| e.to_string())?
            .connect(&account.host, tcp)
            .map_err(|e| format!("TLS: {e}"))?;
        scan_stream(stream, account, db, app, cancel)
    } else {
        scan_stream(tcp, account, db, app, cancel)
    }
}

// imap-proto 0.16 does not parse RFC 8474 FETCH attributes. Share the
// authenticated transport only at tagged command boundaries, for one bounded
// metadata-only exchange. No body literal is ever handled by this extension.
struct Transport<'a, T>(&'a RefCell<BufReader<T>>);
impl<T: Read> Read for Transport<'_, T> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().read(b)
    }
}
impl<T: Write> Write for Transport<'_, T> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().get_mut().write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.borrow_mut().get_mut().flush()
    }
}

fn object_ids<T: Read + Write>(
    wire: &mut BufReader<T>,
    uids: &[u32],
) -> Result<HashMap<u32, String>, String> {
    const BAD: &str = "Invalid IMAP OBJECTID response";
    let tag = format!("obj{}", uids[0]);
    write!(
        wire.get_mut(),
        "{tag} UID FETCH {} (UID EMAILID)\r\n",
        uid_set(uids)
    )
    .map_err(|e| e.to_string())?;
    wire.get_mut().flush().map_err(|e| e.to_string())?;
    let mut ids = HashMap::new();
    let mut input = wire.take(65536);
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).map_err(|_| BAD)? == 0 || !line.ends_with("\r\n") {
            return Err(BAD.into());
        }
        let mut parts = line.split_ascii_whitespace();
        match parts.next() {
            Some(t) if t == tag => {
                if !parts.next().is_some_and(|s| s.eq_ignore_ascii_case("OK"))
                    || ids.len() != uids.len()
                {
                    return Err(BAD.into());
                }
                return Ok(ids);
            }
            Some("*") => (),
            _ => return Err(BAD.into()),
        }
        let _seq = parts.next().ok_or(BAD)?;
        if !parts
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("FETCH"))
        {
            if line.trim_end().ends_with('}') {
                return Err(BAD.into());
            }
            continue;
        }
        let attrs = line
            .split_once('(')
            .and_then(|(_, s)| s.trim_end().strip_suffix(')'))
            .ok_or(BAD)?;
        let fields: Vec<_> = attrs.split_ascii_whitespace().collect();
        if fields
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case("FLAGS"))
        {
            continue;
        }
        let (uid, token) = match fields.as_slice() {
            [u, n, e, t] if u.eq_ignore_ascii_case("UID") && e.eq_ignore_ascii_case("EMAILID") => {
                (n, t)
            }
            [e, t, u, n] if u.eq_ignore_ascii_case("UID") && e.eq_ignore_ascii_case("EMAILID") => {
                (n, t)
            }
            _ => return Err(BAD.into()),
        };
        let uid = uid.parse::<u32>().map_err(|_| BAD)?;
        let id = token
            .strip_prefix('(')
            .and_then(|t| t.strip_suffix(')'))
            .ok_or(BAD)?;
        if !uids.contains(&uid)
            || !(1..=255).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || ids.insert(uid, id.to_owned()).is_some()
        {
            return Err(BAD.into());
        }
    }
}

struct Capture<'a> {
    account: &'a AccountConfig,
    db: &'a DbExecutor,
    app: Option<&'a AppHandle>,
    cancel: &'a watch::Receiver<bool>,
    rt: tokio::runtime::Handle,
    objectid: bool,
    uncertain: std::cell::Cell<bool>,
}

fn scan_stream<T: Read + Write>(
    stream: T,
    account: &AccountConfig,
    db: &DbExecutor,
    app: Option<&AppHandle>,
    cancel: &watch::Receiver<bool>,
) -> Result<usize, String> {
    let wire = RefCell::new(BufReader::new(stream));
    let mut client = imap::Client::new(Transport(&wire));
    client.read_greeting().map_err(|e| e.to_string())?;
    let mut session = client
        .login(&account.username, &account.password)
        .map_err(|(e, _)| format!("login: {e}"))?;
    let objectid = session
        .capabilities()
        .map_err(|e| e.to_string())?
        .has_str("OBJECTID");
    let ctx = Capture {
        account,
        db,
        app,
        cancel,
        rt: tokio::runtime::Handle::current(),
        objectid,
        uncertain: std::cell::Cell::new(false),
    };
    let mut total = 0;
    let mut failure: Option<String> = None;
    let mut seen = std::collections::HashSet::new();
    for folder in &account.monitored_folders {
        ctx.active()?;
        let key = partition(&account.source_account_identifier, folder);
        if !seen.insert(key.clone()) {
            continue;
        }
        let since = chrono::Utc::now().timestamp();
        let mailbox = match session.examine(folder) {
            Ok(m) => m,
            Err(imap::error::Error::No(_)) => {
                failure = Some("IMAP selected folder unavailable".into());
                continue;
            }
            Err(_) => return Err("IMAP EXAMINE failed".into()),
        };
        match ctx.folder(&mut session, &wire, folder, &key, mailbox, since) {
            Ok(count) => total += count,
            // A failed protocol exchange may have left the stream unaligned.
            // Never switch mailboxes on that transport.
            Err(error) if ctx.uncertain.get() => return Err(error),
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    session.logout().ok();
    if let Some(msg) = failure {
        return Err(msg);
    }
    Ok(total)
}

fn uid_set(ids: &[u32]) -> String {
    ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

impl Capture<'_> {
    fn exchange<T>(
        &self,
        result: Result<T, impl std::fmt::Display>,
        error: &str,
    ) -> Result<T, String> {
        result.map_err(|_| {
            self.uncertain.set(true);
            error.to_owned()
        })
    }

    fn active(&self) -> Result<(), String> {
        if *self.cancel.borrow() {
            Err("IMAP capture cancelled".into())
        } else {
            Ok(())
        }
    }

    fn folder<T: Read + Write>(
        &self,
        s: &mut imap::Session<Transport<'_, T>>,
        wire: &RefCell<BufReader<T>>,
        folder: &str,
        key: &str,
        mb: imap::types::Mailbox,
        now: i64,
    ) -> Result<usize, String> {
        let source = &self.account.iri;
        let validity = mb
            .uid_validity
            .filter(|v| *v > 0)
            .ok_or("Invalid or missing IMAP UIDVALIDITY")?;
        let mut expected = self
            .rt
            .block_on(checkpoint::load_checkpoint(self.db, source, key))?;
        let saved = expected
            .as_deref()
            .map(serde_json::from_str::<Cursor>)
            .transpose()
            .map_err(|_| "Invalid IMAP checkpoint")?;
        let high = match mb.uid_next {
            Some(n) if n > 0 => n - 1,
            None => self
                .exchange(s.uid_search("ALL"), "IMAP high watermark unavailable")?
                .into_iter()
                .max()
                .unwrap_or(0),
            _ => return Err("Invalid IMAP UIDNEXT".into()),
        };
        let mut cursor = match saved {
            None => Cursor {
                uid_validity: validity,
                last_uid: high,
                since: now,
                reconcile_through: None,
            },
            Some(c) if c.uid_validity != validity => Cursor {
                uid_validity: validity,
                last_uid: 0,
                since: c.since,
                reconcile_through: Some(high),
            },
            Some(c) => c,
        };
        let mut count = 0;
        if cursor.last_uid < high {
            // Freeze the upper bound. Rev1's n:* range can otherwise include
            // the old last message when n is greater than the highest UID.
            let mut query = format!("UID {}:{high}", cursor.last_uid + 1);
            if cursor.reconcile_through.is_some_and(|limit| high <= limit) {
                // Narrow the server scan first. Include a calendar day of
                // timezone slack, then enforce the exact opt-in boundary below.
                let lower = chrono::DateTime::from_timestamp(cursor.since, 0)
                    .and_then(|t| t.checked_sub_signed(chrono::Duration::days(1)))
                    .ok_or("Invalid IMAP reconciliation boundary")?;
                query.push_str(&format!(" SINCE {}", lower.format("%d-%b-%Y")));
            }
            let mut ids: Vec<_> = self
                .exchange(s.uid_search(query), "IMAP UID search failed")?
                .into_iter()
                .filter(|u| *u > cursor.last_uid && *u <= high)
                .collect();
            ids.sort_unstable();
            for page in ids.chunks(MAX_EMAILS_PER_FETCH) {
                self.active()?;
                let eligible = if let Some(through) = cursor.reconcile_through {
                    // INTERNALDATE is authoritative to the second. A day-based
                    // SINCE filter alone could pull mail from before opt-in.
                    let meta = self.exchange(
                        s.uid_fetch(uid_set(page), "(UID INTERNALDATE)"),
                        "IMAP reset metadata unavailable",
                    )?;
                    let mut dates = HashMap::new();
                    for m in meta.iter() {
                        if let (Some(u), Some(d)) = (m.uid, m.internal_date()) {
                            dates.insert(u, d.timestamp());
                        }
                    }
                    if page.iter().any(|u| !dates.contains_key(u)) {
                        return Err("Incomplete IMAP reset metadata".into());
                    }
                    page.iter()
                        .copied()
                        .filter(|u| *u > through || dates[u] >= cursor.since)
                        .collect()
                } else {
                    page.to_vec()
                };
                let mut staged = Vec::with_capacity(eligible.len());
                if !eligible.is_empty() {
                    let objects = if self.objectid {
                        self.exchange(
                            object_ids(&mut *wire.borrow_mut(), &eligible),
                            "Invalid IMAP OBJECTID response",
                        )?
                    } else {
                        HashMap::new()
                    };
                    self.active()?;
                    let messages = self.exchange(
                        s.uid_fetch(uid_set(&eligible), "(UID BODY.PEEK[])"),
                        "IMAP page fetch failed",
                    )?;
                    let mut bodies = HashMap::new();
                    for m in messages.iter() {
                        if let (Some(uid), Some(body)) = (m.uid, m.body()) {
                            if eligible.contains(&uid) && bodies.insert(uid, body).is_some() {
                                return Err("Ambiguous IMAP UID in page".into());
                            }
                        }
                    }
                    for uid in eligible {
                        self.active()?;
                        let body = bodies
                            .get(&uid)
                            .ok_or("Incomplete IMAP page; retaining checkpoint")?;
                        let ack = DataSyncImapAckContext {
                            account_iri: self.account.source_account_identifier.clone(),
                            folder: folder.into(),
                            uid,
                            uid_validity: validity,
                        };
                        let payload = payload(body, &ack, objects.get(&uid).map(String::as_str))?;
                        staged.push(self.rt.block_on(staging::stage_structured_event(
                            self.db,
                            staging::StructuredEventInput {
                                data_source_iri: source,
                                structured_payload: payload,
                                external_id: Some(ack.external_id()),
                                revision: None,
                                source_ref:
                                    serde_json::to_string(&ack).map_err(|e| e.to_string())?,
                            },
                        ))?);
                    }
                }
                cursor.last_uid = *page.last().unwrap();
                self.commit(key, &mut expected, cursor, &staged)?;
                count += staged.len();
                if let Some(app) = self.app.filter(|_| !staged.is_empty()) {
                    let _ = self.rt.block_on(
                        crate::ai::functions::data_sync::trigger_transform_after_event(app, source),
                    );
                }
            }
        }
        // UID gaps are normal after expunges. Never move an existing cursor back.
        cursor.last_uid = cursor.last_uid.max(high);
        cursor.reconcile_through = None;
        self.commit(key, &mut expected, cursor, &[])?;
        Ok(count)
    }

    fn commit(
        &self,
        key: &str,
        expected: &mut Option<String>,
        cursor: Cursor,
        staged: &[String],
    ) -> Result<(), String> {
        self.active()?;
        let next = serde_json::to_string(&cursor).map_err(|e| e.to_string())?;
        if expected.as_deref() != Some(&next) {
            self.rt
                .block_on(checkpoint::advance_checkpoint_after_staged_page(
                    self.db,
                    &self.account.iri,
                    key,
                    expected.as_deref(),
                    &next,
                    staged,
                ))?;
            *expected = Some(next);
        }
        Ok(())
    }
}

fn payload(
    raw: &[u8],
    ack: &DataSyncImapAckContext,
    object_id: Option<&str>,
) -> Result<String, String> {
    let occurrence = ack.external_id();
    let fallback = format!("imap-uid:{occurrence}");
    let parsed = parse_raw_email_with_fallback(raw, &fallback)?;
    let headers = mailparse::parse_headers(raw)
        .map_err(|_| "Invalid IMAP headers")?
        .0;
    let ids = headers.get_all_values("Message-ID");
    let valid = matches!(ids.as_slice(),[one] if one.trim()==format!("<{}>",parsed.message_id))
        && parsed
            .message_id
            .split_once('@')
            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('@'))
        && !parsed
            .message_id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>'));
    // IDs are scoped by the DataSource in the existing transform. Without
    // OBJECTID never merge based on a claimed Message-ID alone.
    let key = match object_id {
        Some(id) => format!("object:{id}"),
        None if valid => format!("message:{}", hex::encode(sha2::Sha256::digest(raw))),
        None => fallback,
    };
    let mut event = serde_json::to_value(&parsed).map_err(|e| e.to_string())?;
    if !valid {
        event["message_id"] = key.clone().into();
        if parsed.references.is_empty() && parsed.in_reply_to.is_empty() {
            event["conversation_key"] = key.clone().into();
        }
    }
    event["canonical_message_id"] = key.into();
    serde_json::to_string(&event).map_err(|e| e.to_string())
}

// The canonical sync key is intentionally opaque. Keep the RFC 5322 parent
// lookup independent of it so changing identity does not orphan new replies.
// This index cannot merge messages. A second distinct target permanently
// disqualifies an ambiguous header from automatic linking within this source.
pub(super) fn index_reply_header(
    conn: &mut crate::owl::Connection,
    source: &str,
    namespace: &str,
    raw: &str,
    targets: &[String],
) -> Result<(), String> {
    use crate::core_ontology::data_sync::{lookup_sync_record_target, upsert_sync_record};
    #[derive(serde::Deserialize)]
    struct Header {
        canonical_message_id: Option<String>,
        message_id: Option<String>,
    }
    let Some(json) = crate::owl::get_literal_property(conn, raw, "foundation:rawPayload")
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let Ok(Header {
        canonical_message_id: Some(key),
        message_id: Some(id),
    }) = serde_json::from_str::<Header>(&json)
    else {
        return Ok(());
    };
    if key == id || !id.contains('@') {
        return Ok(());
    }
    let canonical = format!("imap-message:{source}:{key}");
    let Some(target) = lookup_sync_record_target(conn, source, &canonical)? else {
        // A custom transform may use its own identity contract.
        return Ok(());
    };
    if !targets.contains(&target)
        || !crate::owl::is_instance_of(conn, &target, "foundation:Message")
    {
        return Err("IMAP result does not match its durable message".into());
    }
    let alias = format!("imap-reply:{id}");
    let conflict = format!("imap-reply-ambiguous:{id}");
    if lookup_sync_record_target(conn, source, &conflict)?.is_some() {
        return Ok(());
    }
    let parent = lookup_sync_record_target(conn, source, &alias)?;
    let legacy = lookup_sync_record_target(conn, source, &format!("imap-message:{source}:{id}"))?;
    let index = if parent.iter().chain(&legacy).any(|iri| *iri != target) {
        conflict
    } else if parent.is_none() {
        alias
    } else {
        return Ok(());
    };
    crate::owl::with_transaction(conn, |conn| {
        upsert_sync_record(conn, source, namespace, &index, &target)?;
        Ok(())
    })
}
