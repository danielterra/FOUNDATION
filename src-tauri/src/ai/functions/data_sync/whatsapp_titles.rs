//! The conversation identity belongs to the existing WhatsApp DataSync transform.
//! A subject has its own clock. Delivery time, message dates and push_name are
//! never evidence that a subject changed.
use super::{parse_datasync_entity_write, write_datasync_entities, DataSyncEntityWrite};
use crate::core_ontology::data_sync::{self as sync, RawRecordDetail};
use crate::data_sync::staging::{stage_structured_event, StructuredEventInput};
use crate::owl::{self, Connection, DbExecutor};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const EVENT: &str = "explicit-transform:whatsapp-group-title";
pub(super) const HISTORY: &str = "whatsapp-history-message";
pub(super) const RECOVERY: &str = "explicit-transform:whatsapp-history-message";
const APPLIED: &str = "foundation:syncLastAppliedRawRecord";
pub(super) const GENERIC: &str = "Grupo do WhatsApp";

fn group_id(chat: &str) -> bool {
    chat.strip_suffix("@g.us").is_some_and(|key| {
        !key.is_empty()
            && key.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            && key.bytes().any(|b| b.is_ascii_digit())
    })
}
pub(super) fn external(source: &str, chat: &str) -> String {
    format!(
        "conversation|{}|{chat}",
        crate::files::sha256_hex(source.as_bytes())
    )
}

pub(super) fn group<'a>(
    source: &str,
    entity: &'a DataSyncEntityWrite,
    raw: &RawRecordDetail,
) -> Option<&'a str> {
    if entity.class_iri != "foundation:Conversation"
        || !matches!(
            raw.raw_source_ref.as_deref(),
            Some("whatsapp-live" | HISTORY | RECOVERY | EVENT)
        )
    {
        return None;
    }
    let chat = entity.external_id.rsplit_once('|')?.1;
    (group_id(chat) && external(source, chat) == entity.external_id).then_some(chat)
}
fn placeholder(value: &str, chat: &str) -> bool {
    matches!(value.trim(), "" | GENERIC | "Conversa do WhatsApp") || value.trim() == chat
}
fn title(value: &str, chat: &str) -> Option<String> {
    let value = value.trim();
    (!placeholder(value, chat) && !value.chars().any(|c| c == '\0')).then(|| value.to_owned())
}

#[derive(Deserialize)]
struct History {
    conversation: Conversation,
}
#[derive(Deserialize)]
struct Conversation {
    id: String,
    name: Option<String>,
    display_name: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub(crate) enum Origin {
    Subject,
    Metadata,
}
#[derive(Serialize, Deserialize)]
struct Official {
    origin: Origin,
    chat: String,
    subject: String,
    subject_time: Option<u64>,
}

struct Candidate {
    chat: String,
    name: String,
    time: Option<u64>,
}
fn extract(kind: &str, payload: &str) -> Option<Candidate> {
    match kind {
        EVENT => {
            let event: Official = serde_json::from_str(payload).ok()?;
            if !group_id(&event.chat) {
                return None;
            }
            Some(Candidate {
                name: title(&event.subject, &event.chat)?,
                chat: event.chat,
                time: event.subject_time.filter(|t| *t > 0),
            })
        }
        HISTORY | RECOVERY => {
            // Serde skips the entire message and all participant fields.
            let c = serde_json::from_str::<History>(payload).ok()?.conversation;
            if !group_id(&c.id) {
                return None;
            }
            let name = c
                .name
                .as_deref()
                .and_then(|s| title(s, &c.id))
                .or_else(|| c.display_name.as_deref().and_then(|s| title(s, &c.id)))?;
            Some(Candidate {
                chat: c.id,
                name,
                time: None,
            })
        }
        _ => None,
    }
}
fn candidate(raw: &RawRecordDetail) -> Option<Candidate> {
    extract(raw.raw_source_ref.as_deref()?, raw.raw_payload.as_deref()?)
}

// Called inside the same writer transaction as the canonical group upsert.
// Unlike message provenance, this pointer advances only for a trusted title.
pub(super) fn apply(
    conn: &mut Connection,
    raw: &RawRecordDetail,
    chat: &str,
    target: &str,
    record: &str,
) -> Result<bool, String> {
    let Some(next) = candidate(raw).filter(|v| v.chat == chat) else {
        return Ok(false);
    };
    let current = owl::get_literal_property(conn, target, "rdfs:label")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    if next.time.is_none() && !placeholder(&current, chat) {
        return Ok(false);
    }
    if let Some(previous) =
        owl::get_iri_property(conn, record, APPLIED).map_err(|e| e.to_string())?
    {
        if previous == raw.iri {
            return Ok(false);
        }
        let prior = sync::inspect_raw_record(conn, &previous)?;
        if prior.data_source_iri != raw.data_source_iri {
            return Err("Group title provenance source mismatch".into());
        }
        let Some(old) = candidate(&prior).filter(|v| v.chat == chat) else {
            return Ok(false);
        };
        if old.time.is_some() && next.time <= old.time {
            return Ok(false);
        }
    }
    if current != next.name {
        owl::replace_all_property_literals(conn, target, "rdfs:label", &[&next.name], "data_sync")
            .map_err(|e| e.to_string())?;
    }
    owl::replace_all_property_iris(conn, record, APPLIED, &[&raw.iri], "data_sync")
        .map_err(|e| e.to_string())?;
    Ok(true)
}

// Only this lane owns these explicit RAWs. They must never enter the message
// automation, which requires a sender, a message id and message content.
fn transform(conn: &mut Connection, source: &str, iri: &str) -> Result<String, String> {
    let raw = sync::inspect_raw_record(conn, iri)?;
    if raw.data_source_iri.as_deref() != Some(source)
        || raw.raw_source_ref.as_deref() != Some(EVENT)
    {
        return Err("Expected a group title RAW from this source".into());
    }
    if raw.transform_status.as_deref() == Some(sync::STATUS_TRANSFORMED) {
        return Ok(String::new());
    }
    let event = candidate(&raw).ok_or("Invalid group subject metadata")?;
    let id = external(source, &event.chat);
    let mut properties = serde_json::json!({});
    if sync::lookup_sync_record_target(conn, source, &id)?.is_none() {
        properties["foundation:hasStatus"] = "foundation:Status_1773183515321".into();
    }
    let entity = parse_datasync_entity_write(&serde_json::json!({
        "class_iri":"foundation:Conversation","external_id":id,"properties":properties
    }))?;
    write_datasync_entities(conn, source, iri, &[entity], true)
}
pub(crate) async fn capture(
    executor: &DbExecutor,
    source: &str,
    chat: &str,
    subject: &str,
    subject_time: Option<u64>,
    origin: Origin,
) -> Result<(), String> {
    let Some(subject) = title(subject, chat).filter(|_| group_id(chat)) else {
        return Ok(());
    };
    let payload = serde_json::to_string(&Official {
        origin,
        chat: chat.into(),
        subject,
        subject_time,
    })
    .map_err(|e| e.to_string())?;
    let raw = stage_structured_event(
        executor,
        StructuredEventInput {
            data_source_iri: source,
            source_ref: EVENT.into(),
            external_id: Some(format!("group-title|{chat}")),
            revision: Some(crate::files::sha256_hex(payload.as_bytes())),
            structured_payload: payload,
        },
    )
    .await?;
    let source = source.to_owned();
    executor
        .write(move |conn| transform(conn, &source, &raw))
        .await?;
    Ok(())
}

// Discover just RAW identifiers via the source-ref index. Bound reads to small
// groups, and project only history conversation fields for this account.
// Never requeue message RAWs or change any of their state.
pub(crate) async fn recover(
    executor: &DbExecutor,
    source: &str,
    scan_history: bool,
) -> Result<(usize, usize, usize), String> {
    let ids = executor
        .read(move |conn| {
            let mut ids = Vec::new();
            for kind in [EVENT, HISTORY, RECOVERY] {
                if !scan_history && kind != EVENT {
                    continue;
                }
                let matches =
                    owl::query_by_predicate_literal_value(conn, "foundation:rawSourceRef", kind)
                        .map_err(|e| e.to_string())?;
                ids.extend(matches.triples.into_iter().map(|t| (kind, t.subject)));
            }
            Ok(ids)
        })
        .await?;
    let mut names = BTreeMap::<String, Option<(String, String)>>::new();
    for batch in ids.chunks(48) {
        let parts = batch.to_vec();
        let ds = source.to_owned();
        let (pending, entries) = executor
            .read(move |conn| {
                let mut entries = Vec::new();
                let mut pending = Vec::new();
                for (kind, iri) in parts {
                    if owl::get_iri_property(conn, &iri, "foundation:belongsToDataSource")
                        .map_err(|e| e.to_string())?
                        .as_deref()
                        != Some(&ds)
                    {
                        continue;
                    }
                    if kind == EVENT {
                        if owl::get_iri_property(conn, &iri, "foundation:hasStatus")
                            .map_err(|e| e.to_string())?
                            .as_deref()
                            == Some(sync::STATUS_PENDING)
                        {
                            pending.push(iri)
                        }
                    } else if let Some(v) =
                        owl::get_literal_property(conn, &iri, "foundation:rawPayload")
                            .map_err(|e| e.to_string())?
                            .and_then(|s| extract(kind, &s))
                    {
                        entries.push((v.chat, v.name, iri));
                    }
                }
                Ok((pending, entries))
            })
            .await?;
        for id in pending {
            let ds = source.to_owned();
            executor
                .write(move |conn| transform(conn, &ds, &id))
                .await?;
        }
        for (chat, name, id) in entries {
            names
                .entry(chat)
                .and_modify(|v| {
                    // Arrival order is not a clock. Conflicting undated evidence
                    // cannot decide a title.
                    if v.as_ref().is_some_and(|(other, _)| other != &name) {
                        *v = None
                    }
                })
                .or_insert(Some((name, id)));
        }
    }
    let mut updated = 0;
    let mut ambiguous = 0;
    let count = names.len();
    for (chat, item) in names {
        let Some((name, iri)) = item else {
            ambiguous += 1;
            continue;
        };
        let ds = source.to_owned();
        let status = executor
            .write(move |conn| {
                owl::with_transaction(conn, |conn| {
                    let raw = sync::inspect_raw_record(conn, &iri)?;
                    if raw.data_source_iri.as_deref() != Some(&ds)
                        || !matches!(raw.raw_source_ref.as_deref(), Some(HISTORY | RECOVERY))
                        || !candidate(&raw).is_some_and(|v| v.name == name && v.chat == chat)
                    {
                        return Ok(String::new());
                    }
                    let id = external(&ds, &chat);
                    let Some(target) = sync::lookup_sync_record_target(conn, &ds, &id)? else {
                        return Ok(String::new());
                    };
                    if !owl::is_instance_of(conn, &target, "foundation:Conversation") {
                        return Err("Unexpected group identity".into());
                    }
                    let ns = owl::get_literal_property(conn, &ds, "foundation:syncNamespace")
                        .map_err(|e| e.to_string())?
                        .unwrap_or_else(|| "foundation".to_owned());
                    let record = sync::sync_record_identity_candidate(&ns, &id);
                    Ok(apply(conn, &raw, &chat, &target, &record)?.to_string())
                })
            })
            .await?;
        updated += usize::from(status == "true");
    }
    Ok((count, updated, ambiguous))
}
