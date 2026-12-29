//! DataSync owns both frontiers. Capture appends only request receipts. A worker
//! advances the contiguous import frontier from committed evidence, never from
//! a transport acknowledgement or an in-memory notification.
// @ac foundation:AcceptanceCriterion_1798319939853
// @ac foundation:AcceptanceCriterion_1798319939872
use super::*;
use crate::{
    core_ontology::data_sync as sync,
    owl::{self, Connection},
    whatsapp_store::WhatsAppRecoveryCheckpoint,
};
use std::collections::VecDeque;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Anchor {
    pub timestamp_ms: i64,
    pub message_id: String,
    pub from_me: bool,
}

impl From<&WhatsAppRecoveryCheckpoint> for Anchor {
    fn from(c: &WhatsAppRecoveryCheckpoint) -> Self {
        Self {
            timestamp_ms: c.timestamp_ms,
            message_id: c.message_id.clone(),
            from_me: c.from_me,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Page {
    request: String,
    fingerprint: String,
    before: Anchor,
    after: Option<Anchor>,
    end_type: Option<i32>,
}

#[derive(Default, Serialize, Deserialize)]
struct Progress {
    imported_through: Option<Anchor>,
    imported_pages: u64,
    pending: VecDeque<Page>,
    // Only a gap with a missing durable source can justify another capture.
    recapture_from: Option<Anchor>,
    #[serde(default)]
    repair_attempted: bool,
}

fn partition(chat: &str) -> String {
    format!(
        "whatsapp-import:{}",
        crate::files::sha256_hex(chat.as_bytes())
    )
}

fn load(conn: &Connection, ds: &str, chat: &str) -> Result<(Option<String>, Progress), String> {
    let cursor = read_checkpoint_in_connection(conn, ds, &partition(chat))?;
    let state = cursor
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    Ok((cursor, state))
}

fn save(
    conn: &mut Connection,
    ds: &str,
    chat: &str,
    expected: Option<&str>,
    state: &Progress,
) -> Result<(), String> {
    let next = serde_json::to_string(state).map_err(|e| e.to_string())?;
    if expected != Some(next.as_str()) {
        advance_checkpoint_in_transaction(conn, ds, &partition(chat), expected, &next, &[])?;
    }
    Ok(())
}

impl ExplicitHistoryDispatch {
    pub(crate) fn record_capture(
        &self,
        conn: &mut Connection,
        expected: &WhatsAppRecoveryCheckpoint,
        anchor: Option<&(i64, String, bool)>,
        end_type: Option<i32>,
    ) -> Result<Option<(Anchor, Option<i32>)>, String> {
        let fingerprint = self.persist_in_transaction(conn)?;
        let (cursor, mut state) = load(conn, &self.data_source, &self.conversation_key)?;
        // A terminal marker alone cannot prove a missing page.
        if self.raw_iris.is_empty() {
            if state.repair_attempted {
                return Err("Missing history repair content".into());
            }
            return Ok(None);
        }
        let mut restore = None;
        let before = Anchor::from(expected);
        let after = anchor.map(|(ts, id, from_me)| Anchor {
            timestamp_ms: *ts,
            message_id: id.clone(),
            from_me: *from_me,
        });
        let page = Page {
            request: self.request_id.clone(),
            fingerprint,
            before,
            after,
            end_type,
        };
        if state.repair_attempted {
            if state.recapture_from.as_ref() != Some(&page.before) {
                return Err("History repair cannot change the reserved anchor".into());
            }
            let missing = state
                .pending
                .front_mut()
                .ok_or("Missing gap for history repair")?;
            if missing.before != page.before
                || missing.after != page.after
                || missing.fingerprint != page.fingerprint
            {
                return Err("Recaptured range does not match the missing page".into());
            }
            *missing = page;
            // Later pages have already been captured. Do not request them again.
            if let Some(last) = state.pending.back() {
                restore = last.after.clone().map(|a| (a, last.end_type));
            }
            state.recapture_from = None;
            state.repair_attempted = false;
        } else {
            let previous = state
                .pending
                .back()
                .and_then(|p| p.after.as_ref())
                .or(state.imported_through.as_ref());
            if previous.is_some_and(|a| a != &page.before) {
                return Err("History capture is not contiguous with the previous receipt".into());
            }
            state.pending.push_back(page);
        }
        save(
            conn,
            &self.data_source,
            &self.conversation_key,
            cursor.as_deref(),
            &state,
        )?;
        Ok(restore)
    }
}

#[derive(PartialEq)]
enum Proof {
    Verified,
    Local,
    Missing,
}

fn page_proof(conn: &Connection, ds: &str, chat: &str, page: &Page) -> Result<Proof, String> {
    let Some(dispatch) = ExplicitHistoryDispatch::read(conn, ds, &page.request)? else {
        return Ok(Proof::Missing);
    };
    if dispatch.conversation_key != chat || dispatch.raw_iris.is_empty() {
        return Err("Invalid history receipt".into());
    }
    let hash = crate::files::sha256_hex(ds.as_bytes());
    let mut proof = Proof::Verified;
    for iri in dispatch.raw_iris {
        if !owl::is_instance_of(conn, &iri, "foundation:RawDataRecord") {
            return Ok(Proof::Missing);
        }
        let raw = inspect_raw_record(conn, &iri)?;
        if raw.data_source_iri.as_deref() != Some(ds)
            || raw.raw_source_ref.as_deref() != Some(RECOVERY_RAW_SOURCE)
        {
            return Err("History RAW source mismatch".into());
        }
        let Some(payload) = raw.raw_payload.as_deref() else {
            return Ok(Proof::Missing);
        };
        let envelope: serde_json::Value =
            serde_json::from_str(payload).map_err(|_| "Malformed history RAW")?;
        if envelope["recovery_request_id"] != page.request || envelope["conversation"]["id"] != chat
        {
            return Err("History RAW correlation mismatch".into());
        }
        if raw.transform_status.as_deref() != Some(sync::STATUS_TRANSFORMED) {
            proof = Proof::Local;
            continue;
        }
        let identity = HistoryIdentity::from_envelope(&envelope)?;
        if identity.chat != chat {
            return Err("History message conversation mismatch".into());
        }
        let actor = if identity.from_me {
            "whatsapp-account"
        } else {
            &identity.sender
        };
        let external = format!(
            "message|{hash}|{chat}|{}|{actor}|{}",
            identity.id, identity.from_me
        );
        let Some(target) = sync::lookup_sync_record_target(conn, ds, &external)? else {
            return Ok(Proof::Local);
        };
        let Some(conv) =
            sync::lookup_sync_record_target(conn, ds, &format!("conversation|{hash}|{chat}"))?
        else {
            return Ok(Proof::Local);
        };
        if !owl::is_instance_of(conn, &target, "foundation:Message")
            || !owl::is_instance_of(conn, &conv, "foundation:Conversation")
            || owl::get_iri_property(conn, &target, "foundation:partOfConversation")
                .map_err(|e| e.to_string())?
                != Some(conv)
            || !owl::get_all_property_values(conn, &iri, "foundation:transformedInto")
                .map_err(|e| e.to_string())?
                .contains(&target)
        {
            return Ok(Proof::Local);
        }
    }
    Ok(proof)
}

fn verify(conn: &Connection, source: &str, chat: &str, state: &mut Progress) -> Result<(), String> {
    while let Some(page) = state.pending.front() {
        match page_proof(conn, source, chat, page)? {
            Proof::Local => break,
            Proof::Missing => {
                state.recapture_from = Some(page.before.clone());
                break;
            }
            Proof::Verified => {
                state.imported_through = page
                    .after
                    .clone()
                    .or_else(|| state.imported_through.clone());
                state.imported_pages += 1;
                state.pending.pop_front();
                state.recapture_from = None;
                state.repair_attempted = false;
            }
        }
    }
    Ok(())
}

// Avoid holding the writer while verifying a page. CAS excludes a concurrent
// append or another worker. A failed CAS is retried by the same recovery lane.
pub(crate) async fn refresh(executor: &DbExecutor, source: &str, chat: &str) -> Result<(), String> {
    let ds = source.to_owned();
    let key = chat.to_owned();
    let update = executor
        .read(move |conn| {
            let (cursor, mut state) = load(conn, &ds, &key)?;
            if state.pending.is_empty() {
                return Ok(None);
            }
            verify(conn, &ds, &key, &mut state)?;
            let next = serde_json::to_string(&state).map_err(|e| e.to_string())?;
            Ok((cursor.as_deref() != Some(next.as_str())).then_some((ds, key, cursor, next)))
        })
        .await?;
    if let Some((ds, key, cursor, next)) = update {
        executor
            .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
                owl::with_transaction(conn, |conn| {
                    advance_checkpoint_in_transaction(
                        conn,
                        &ds,
                        &partition(&key),
                        cursor.as_deref(),
                        &next,
                        &[],
                    )
                })
            })
            .await?;
    }
    Ok(())
}

// Called only on an authorized, already recovering conversation, inside the
// reservation transaction. Never rewind on a timeout, a missing Message, a
// pending attachment, a failed transform, or an ambiguous response.
pub(crate) fn claim_missing_anchor(
    conn: &mut Connection,
    ds: &str,
    chat: &str,
    current: &WhatsAppRecoveryCheckpoint,
) -> Result<Option<Anchor>, String> {
    let (cursor, mut state) = load(conn, ds, chat)?;
    if state.repair_attempted {
        return Ok(None);
    }
    let Some(anchor) = state.recapture_from.clone() else {
        return Ok(None);
    };
    let first = state
        .pending
        .front()
        .ok_or("Missing history repair receipt")?;
    if first.before != anchor
        || state.pending.back().and_then(|p| p.after.as_ref()) != Some(&Anchor::from(current))
    {
        return Err("History repair cursor changed".into());
    }
    if page_proof(conn, ds, chat, first)? != Proof::Missing {
        return Ok(None);
    }
    state.repair_attempted = true;
    save(conn, ds, chat, cursor.as_deref(), &state)?;
    Ok(Some(anchor))
}
pub(crate) async fn repair_needed(db: &DbExecutor, ds: &str, chat: &str) -> Result<bool, String> {
    let Some(value) = load_checkpoint(db, ds, &partition(chat)).await? else {
        return Ok(false);
    };
    let state: Progress = serde_json::from_str(&value).map_err(|e| e.to_string())?;
    Ok(!state.repair_attempted && state.recapture_from.is_some())
}
