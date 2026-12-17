use crate::owl::{DbExecutor, Object, RecordListCursor};
use crate::commands::whatsapp::WhatsAppClientExt;
use std::str::FromStr;
use std::sync::Arc;

const ORIGIN: &str = "whatsapp_raw_history_recovery";
const CLASS: &str = "foundation:WhatsAppRawHistoryRecovery";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRecoveryPoint {
    pub checkpoint_iri: String,
    pub chat_key: String,
    pub event_iri: String,
    pub message_id: String,
    pub from_me: bool,
    pub timestamp_ms: i64,
    pub state: String,
    pub current_request: Option<String>,
    pub current_request_state: Option<String>,
}

pub struct RawRecoveryPage {
    pub points: Vec<RawRecoveryPoint>,
    pub snapshot_tx: i64,
    pub next_cursor: Option<RecordListCursor>,
    pub inconclusive_count: usize,
}

pub struct RawSchedulePage {
    pub snapshot_tx: i64,
    pub next_cursor: Option<RecordListCursor>,
    pub sent: usize,
    pub waiting_or_inconclusive: usize,
}

fn one(
    conn: &crate::owl::Connection,
    iri: &str,
    property: &str,
    snapshot: i64,
) -> Result<Object, String> {
    let page = crate::owl::get_property_values_page(conn, iri, property, 2, snapshot, None)?;
    if page.has_more || page.items.len() != 1 {
        return Err(format!("Invalid recovery property: {property}"));
    }
    Ok(page.items[0].object.clone())
}

fn optional(
    conn: &crate::owl::Connection,
    subject: &str,
    property: &str,
    snapshot: i64,
) -> Result<Option<Object>, String> {
    let page = crate::owl::get_property_values_page(conn, subject, property, 2, snapshot, None)?;
    if page.has_more || page.items.len() > 1 {
        return Err(format!("Ambiguous recovery property: {property}"));
    }
    Ok(page.items.into_iter().next().map(|item| item.object))
}

fn text(value: Object) -> Result<String, String> {
    match value {
        Object::Literal {
            value,
            datatype: Some(datatype),
            ..
        } if datatype == "xsd:string" && !value.is_empty() => Ok(value),
        _ => Err("Invalid recovery text".into()),
    }
}

fn iri(value: Object) -> Result<String, String> {
    match value {
        Object::Iri(value) if !value.is_empty() => Ok(value),
        _ => Err("Invalid recovery reference".into()),
    }
}

fn literal(value: String) -> Object {
    Object::Literal {
        value,
        datatype: Some("xsd:string".into()),
        language: None,
    }
}

fn checkpoint_iri(account_scope: &str, chat_key: &str) -> String {
    crate::whatsapp_store::stable_iri(
        "WhatsAppRawHistoryRecovery",
        &format!("{account_scope}\0{chat_key}"),
    )
}

fn integer(value: Object) -> Result<i64, String> {
    match value {
        Object::Integer(value) => Ok(value),
        Object::Literal {
            value,
            datatype: Some(datatype),
            ..
        } if datatype == "xsd:integer" => value.parse().map_err(|_| "Invalid integer".into()),
        _ => Err("Invalid integer".into()),
    }
}

fn transport_slot(
    conn: &mut crate::owl::Connection,
    session: &str,
    scope: &str,
    chat: &str,
    snapshot: i64,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String, String> {
    let mut available = None;
    for ordinal in 0..4i64 {
        let slot = crate::whatsapp_store::stable_iri(
            "WhatsAppRawTransportSlot",
            &format!("{session}\0{ordinal}"),
        );
        let item = crate::owl::Individual::new(&slot);
        if !crate::owl::Individual::exists(conn, &slot).map_err(|e| e.to_string())? {
            item.assert_without_icon(
                conn,
                "foundation:WhatsAppRawTransportSlot",
                "Vaga de transporte WhatsApp",
                ORIGIN,
            )
            .map_err(|e| e.to_string())?;
            for (property, value) in [
                (
                    "foundation:hasStatus",
                    Object::Iri("foundation:Pending".into()),
                ),
                (
                    "foundation:whatsappRawTransportSlotSession",
                    Object::Iri(session.into()),
                ),
                (
                    "foundation:whatsappRawTransportSlotOrdinal",
                    Object::Integer(ordinal),
                ),
            ] {
                item.add_property(conn, property, vec![value], ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            if available.is_none() {
                available = Some(slot);
            }
            continue;
        }
        let types = crate::owl::match_instances_batch_as_of(
            conn,
            "foundation:WhatsAppRawTransportSlot",
            &[slot.clone()],
            snapshot,
        )
        .map_err(|e| e.to_string())?;
        if types.len() != 1
            || !types[0].matches
            || types[0].has_malformed_type
            || iri(one(
                conn,
                &slot,
                "foundation:whatsappRawTransportSlotSession",
                snapshot,
            )?)? != session
            || integer(one(
                conn,
                &slot,
                "foundation:whatsappRawTransportSlotOrdinal",
                snapshot,
            )?)? != ordinal
        {
            return Err("RAW transport slot identity conflict".into());
        }
        let Some(attempt) = optional(
            conn,
            &slot,
            "foundation:whatsappRawTransportSlotAttempt",
            snapshot,
        )?
        else {
            if available.is_none() {
                available = Some(slot);
            }
            continue;
        };
        let attempt = iri(attempt)?;
        let request = iri(one(
            conn,
            &attempt,
            "foundation:whatsappRawAttemptRequest",
            snapshot,
        )?)?;
        let target = iri(one(
            conn,
            &request,
            "foundation:whatsappRawRequestTarget",
            snapshot,
        )?)?;
        let occupied_scope = iri(one(
            conn,
            &target,
            "foundation:whatsappRawRecoveryScope",
            snapshot,
        )?)?;
        let occupied_chat = text(one(
            conn,
            &target,
            "foundation:whatsappRawRecoveryChatKey",
            snapshot,
        )?)?;
        let state = text(one(
            conn,
            &attempt,
            "foundation:whatsappRawAttemptState",
            snapshot,
        )?)?;
        let until = one(
            conn,
            &attempt,
            "foundation:whatsappRawAttemptResponseWaitUntil",
            snapshot,
        )?;
        let until = match until {
            Object::DateTime(value) => value,
            Object::Literal {
                value,
                datatype: Some(datatype),
                ..
            } if datatype == "xsd:dateTime" => value,
            _ => return Err("Invalid transport deadline".into()),
        };
        let deadline = chrono::DateTime::parse_from_rfc3339(&until)
            .map_err(|_| "Invalid transport deadline")?
            .with_timezone(&chrono::Utc);
        let active = match state.as_str() {
            "sending_uncertain" => deadline > now,
            "expired" | "page_observed" => false,
            _ => return Err("Invalid transport attempt state".into()),
        };
        if active && occupied_scope == scope && occupied_chat == chat {
            return Err("Conversation already has a network attempt".into());
        }
        if !active && available.is_none() {
            available = Some(slot);
        }
    }
    available.ok_or_else(|| "RAW transport capacity full".into())
}

fn release_transport_slot(
    conn: &mut crate::owl::Connection,
    session: &str,
    attempt: &str,
    snapshot: i64,
) -> Result<(), String> {
    for ordinal in 0..4i64 {
        let slot = crate::whatsapp_store::stable_iri(
            "WhatsAppRawTransportSlot",
            &format!("{session}\0{ordinal}"),
        );
        let Some(value) = optional(
            conn,
            &slot,
            "foundation:whatsappRawTransportSlotAttempt",
            snapshot,
        )?
        else {
            continue;
        };
        if iri(value)? == attempt {
            crate::owl::Individual::clear_property(
                conn,
                &slot,
                "foundation:whatsappRawTransportSlotAttempt",
                ORIGIN,
            )
            .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn can_mark_inconclusive(
    current_request: Option<&str>,
    request: &str,
    current_anchor: &str,
    request_anchor: &str,
) -> bool {
    current_request == Some(request) && current_anchor == request_anchor
}

fn is_prepared_request(state: Option<&str>) -> bool {
    state == Some("prepared")
}

fn advance_exploration(
    conn: &mut crate::owl::Connection,
    target: &str,
    request: &str,
    scope: &str,
    manifest: Vec<(String, String)>,
    snapshot: i64,
) -> Result<bool, String> {
    let current_request = optional(
        conn,
        target,
        "foundation:whatsappRawRecoveryCurrentRequest",
        snapshot,
    )?
    .map(iri)
    .transpose()?;
    let current_anchor = iri(one(
        conn,
        target,
        "foundation:whatsappRawRecoveryAnchor",
        snapshot,
    )?)?;
    let request_anchor = iri(one(
        conn,
        request,
        "foundation:whatsappRawRequestAnchor",
        snapshot,
    )?)?;
    let recovery_state = text(one(
        conn,
        target,
        "foundation:whatsappRawRecoveryState",
        snapshot,
    )?)?;
    if matches!(recovery_state.as_str(), "exhausted" | "no_access")
        || !can_mark_inconclusive(
            current_request.as_deref(),
            request,
            &current_anchor,
            &request_anchor,
        )
    {
        return Ok(false);
    }
    let session = iri(one(
        conn,
        target,
        "foundation:whatsappRawRecoverySession",
        snapshot,
    )?)?;
    let chat = text(one(
        conn,
        target,
        "foundation:whatsappRawRecoveryChatKey",
        snapshot,
    )?)?;
    let (_, _, old_timestamp) = anchor(conn, &request_anchor, &session, scope, &chat, snapshot)?;
    let mut oldest: Option<(i64, String)> = None;
    for (_, event) in manifest {
        let kind = optional(conn, &event, "foundation:whatsappRawEventKind", snapshot)?
            .and_then(|value| text(value).ok());
        if kind.as_deref() != Some("message") {
            continue;
        }
        if let Ok((_, _, timestamp)) = anchor(conn, &event, &session, scope, &chat, snapshot) {
            if timestamp < old_timestamp
                && oldest
                    .as_ref()
                    .is_none_or(|current| (timestamp, &event) < (current.0, &current.1))
            {
                oldest = Some((timestamp, event));
            }
        }
    }
    crate::owl::Individual::new(target)
        .add_property(
            conn,
            "foundation:whatsappRawRecoveryState",
            vec![literal("inconclusive".into())],
            ORIGIN,
        )
        .map_err(|e| e.to_string())?;
    let advanced = oldest.is_some();
    if let Some((_, event)) = oldest {
        crate::owl::Individual::new(target)
            .add_property(
                conn,
                "foundation:whatsappRawRecoveryAnchor",
                vec![Object::Iri(event)],
                ORIGIN,
            )
            .map_err(|e| e.to_string())?;
        crate::owl::Individual::new(request)
            .add_property(
                conn,
                "foundation:whatsappRawRequestState",
                vec![literal("inconclusive".into())],
                ORIGIN,
            )
            .map_err(|e| e.to_string())?;
        crate::owl::Individual::clear_property(
            conn,
            target,
            "foundation:whatsappRawRecoveryCurrentRequest",
            ORIGIN,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(advanced)
}

fn apply_raw_delivery(
    conn: &mut crate::owl::Connection,
    attempt: &str,
    request: &str,
    target: &str,
    scope: &str,
    record: &str,
    notification_job: &str,
    manifest: Option<Vec<(String, String)>>,
    snapshot: i64,
) -> Result<(bool, bool), String> {
    let state = text(one(
        conn,
        attempt,
        "foundation:whatsappRawAttemptState",
        snapshot,
    )?)?;
    if !matches!(state.as_str(), "sending_uncertain" | "page_observed") {
        return Err("RAW response attempt is not eligible".into());
    }
    let delivery = crate::whatsapp_store::stable_iri(
        "WhatsAppRawRecoveryDelivery",
        &format!("{attempt}\0{record}\0{notification_job}"),
    );
    let created = if crate::owl::Individual::exists(conn, &delivery).map_err(|e| e.to_string())? {
        if iri(one(
            conn,
            &delivery,
            "foundation:whatsappRawDeliveryAttempt",
            snapshot,
        )?)? != attempt
            || iri(one(
                conn,
                &delivery,
                "foundation:whatsappRawDeliveryRecord",
                snapshot,
            )?)? != record
            || iri(one(
                conn,
                &delivery,
                "foundation:whatsappRawDeliveryNotification",
                snapshot,
            )?)? != notification_job
        {
            return Err("RAW response delivery identity conflict".into());
        }
        false
    } else {
        let item = crate::owl::Individual::new(&delivery);
        item.assert_without_icon(
            conn,
            "foundation:WhatsAppRawRecoveryDelivery",
            "Entrega de histórico bruto",
            ORIGIN,
        )
        .map_err(|e| e.to_string())?;
        for (property, value) in [
            (
                "foundation:hasStatus",
                Object::Iri("foundation:Pending".into()),
            ),
            (
                "foundation:whatsappRawDeliveryAttempt",
                Object::Iri(attempt.into()),
            ),
            (
                "foundation:whatsappRawDeliveryRecord",
                Object::Iri(record.into()),
            ),
            (
                "foundation:whatsappRawDeliveryNotification",
                Object::Iri(notification_job.into()),
            ),
        ] {
            item.add_property(conn, property, vec![value], ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        true
    };
    if state != "page_observed" {
        crate::owl::Individual::new(attempt)
            .add_property(
                conn,
                "foundation:whatsappRawAttemptState",
                vec![literal("page_observed".into())],
                ORIGIN,
            )
            .map_err(|e| e.to_string())?;
    }
    let session = iri(one(
        conn,
        target,
        "foundation:whatsappRawRecoverySession",
        snapshot,
    )?)?;
    release_transport_slot(conn, &session, attempt, snapshot)?;
    let advanced = match manifest {
        Some(manifest) => advance_exploration(conn, target, request, scope, manifest, snapshot)?,
        None => false,
    };
    Ok((created || state != "page_observed", advanced))
}

fn anchor(
    conn: &crate::owl::Connection,
    event: &str,
    session: &str,
    account_scope: &str,
    chat: &str,
    snapshot: i64,
) -> Result<(String, bool, i64), String> {
    let matches = crate::owl::match_instances_batch_as_of(
        conn,
        "foundation:WhatsAppRawEvent",
        &[event.to_string()],
        snapshot,
    )
    .map_err(|e| e.to_string())?;
    if matches.len() != 1 || !matches[0].matches || matches[0].has_malformed_type {
        return Err("RAW anchor is not a WhatsApp event".into());
    }
    if iri(one(
        conn,
        event,
        "foundation:whatsappRawEventSession",
        snapshot,
    )?)? != session
        || iri(one(
            conn,
            event,
            "foundation:whatsappRawEventScope",
            snapshot,
        )?)? != account_scope
        || text(one(
            conn,
            event,
            "foundation:whatsappRawEventChatKey",
            snapshot,
        )?)? != chat
    {
        return Err("RAW anchor belongs to a different session or conversation".into());
    }
    let source = iri(one(
        conn,
        event,
        "foundation:whatsappRawEventSourceRecord",
        snapshot,
    )?)?;
    if source == event {
        return Err("RAW anchor source cannot be itself".into());
    }
    let _file = iri(one(conn, &source, "foundation:rawFile", snapshot)?)?;
    let _path = text(one(
        conn,
        event,
        "foundation:whatsappRawEventPath",
        snapshot,
    )?)?;
    let _version = text(one(
        conn,
        event,
        "foundation:whatsappRawEventLocatorVersion",
        snapshot,
    )?)?;
    let id = text(one(
        conn,
        event,
        "foundation:whatsappRawEventMessageId",
        snapshot,
    )?)?;
    let from_me = match one(conn, event, "foundation:whatsappRawEventFromMe", snapshot)? {
        Object::Boolean(value) => value,
        Object::Literal {
            value,
            datatype: Some(datatype),
            ..
        } if datatype == "xsd:boolean" => match value.as_str() {
            "true" | "1" => true,
            "false" | "0" => false,
            _ => return Err("Invalid RAW direction".into()),
        },
        _ => return Err("Invalid RAW direction".into()),
    };
    let timestamp = match one(
        conn,
        event,
        "foundation:whatsappRawEventTimestampMs",
        snapshot,
    )? {
        Object::Integer(value) if value > 0 => value,
        Object::Literal {
            value,
            datatype: Some(datatype),
            ..
        } if datatype == "xsd:integer" => value
            .parse::<i64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or("Invalid RAW timestamp")?,
        _ => return Err("Invalid RAW timestamp".into()),
    };
    Ok((id, from_me, timestamp))
}

pub async fn upsert_anchor(
    executor: &DbExecutor,
    session: String,
    account_scope: String,
    chat_key: String,
    event_iri: String,
) -> Result<(), String> {
    if session.is_empty() || account_scope.is_empty() || chat_key.is_empty() || event_iri.is_empty()
    {
        return Err("Missing RAW recovery identity".into());
    }
    executor
        .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                anchor(
                    conn,
                    &event_iri,
                    &session,
                    &account_scope,
                    &chat_key,
                    snapshot,
                )?;
                let checkpoint = checkpoint_iri(&account_scope, &chat_key);
                let item = crate::owl::Individual::new(&checkpoint);
                if crate::owl::Individual::exists(conn, &checkpoint).map_err(|e| e.to_string())? {
                    let types = crate::owl::match_instances_batch_as_of(
                        conn,
                        CLASS,
                        &[checkpoint.clone()],
                        snapshot,
                    )
                    .map_err(|e| e.to_string())?;
                    if types.len() != 1
                        || !types[0].matches
                        || types[0].has_malformed_type
                        || iri(one(
                            conn,
                            &checkpoint,
                            "foundation:whatsappRawRecoverySession",
                            snapshot,
                        )?)? != session
                        || iri(one(
                            conn,
                            &checkpoint,
                            "foundation:whatsappRawRecoveryScope",
                            snapshot,
                        )?)? != account_scope
                        || text(one(
                            conn,
                            &checkpoint,
                            "foundation:whatsappRawRecoveryChatKey",
                            snapshot,
                        )?)? != chat_key
                    {
                        return Err("RAW checkpoint identity conflict".into());
                    }
                    let previous = iri(one(
                        conn,
                        &checkpoint,
                        "foundation:whatsappRawRecoveryAnchor",
                        snapshot,
                    )?)?;
                    anchor(
                        conn,
                        &previous,
                        &session,
                        &account_scope,
                        &chat_key,
                        snapshot,
                    )?;
                    return Ok(String::new());
                } else {
                    item.assert_without_icon(conn, CLASS, "Recuperação histórica WhatsApp", ORIGIN)
                        .map_err(|e| e.to_string())?;
                    for (property, value) in [
                        (
                            "foundation:hasStatus",
                            Object::Iri("foundation:Pending".into()),
                        ),
                        (
                            "foundation:whatsappRawRecoverySession",
                            Object::Iri(session),
                        ),
                        (
                            "foundation:whatsappRawRecoveryScope",
                            Object::Iri(account_scope),
                        ),
                        ("foundation:whatsappRawRecoveryChatKey", literal(chat_key)),
                        (
                            "foundation:whatsappRawRecoveryState",
                            literal("pending".into()),
                        ),
                    ] {
                        item.add_property(conn, property, vec![value], ORIGIN)
                            .map_err(|e| e.to_string())?;
                    }
                }
                item.add_property(
                    conn,
                    "foundation:whatsappRawRecoveryAnchor",
                    vec![Object::Iri(event_iri)],
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
        })
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_is_stable_and_isolated_by_account_and_chat() {
        let first = checkpoint_iri("account-a", "chat-1");
        assert_eq!(first, checkpoint_iri("account-a", "chat-1"));
        assert_ne!(first, checkpoint_iri("account-b", "chat-1"));
        assert_ne!(first, checkpoint_iri("account-a", "chat-2"));
    }

    #[test]
    fn late_or_stale_delivery_cannot_change_current_recovery() {
        assert!(super::can_mark_inconclusive(
            Some("request-a"),
            "request-a",
            "anchor-a",
            "anchor-a"
        ));
        assert!(!super::can_mark_inconclusive(
            Some("request-b"),
            "request-a",
            "anchor-a",
            "anchor-a"
        ));
        assert!(!super::can_mark_inconclusive(
            Some("request-a"),
            "request-a",
            "anchor-b",
            "anchor-a"
        ));
        assert!(!super::can_mark_inconclusive(
            None,
            "request-a",
            "anchor-a",
            "anchor-a"
        ));
    }

    #[test]
    fn fresh_scheduler_only_starts_prepared_requests() {
        assert!(super::is_prepared_request(Some("prepared")));
        assert!(!super::is_prepared_request(None));
        assert!(!super::is_prepared_request(Some("sending_uncertain")));
        assert!(!super::is_prepared_request(Some("inconclusive")));
        assert!(!super::is_prepared_request(Some("page_observed")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requests_are_atomic_and_cannot_cross_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recovery.db");
        let mut conn = foundation_core::eavto::initialize_db(&path).unwrap();
        foundation_core::owl::seed_icon_library(&mut conn);
        if crate::core_ontology::status::resolve_active_status(&conn).is_err() {
            crate::owl::Individual::new("foundation:RawFixtureActiveStatus")
                .assert_without_icon(&mut conn, "foundation:Status", "Ativo", ORIGIN)
                .unwrap();
        }
        crate::core_ontology::ingestion::sync_schema(&mut conn).unwrap();
        crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
        let executor = DbExecutor::new(conn, path);
        let scope_a =
            crate::whatsapp_store::ensure_whatsapp_import_scope(&executor, "+5511000000001")
                .await
                .unwrap();
        let scope_b =
            crate::whatsapp_store::ensure_whatsapp_import_scope(&executor, "+5511000000002")
                .await
                .unwrap();
        let event_scope = scope_a.clone();
        let session = crate::core_ontology::whatsapp::SESSION_IRI.to_string();
        let event_session = session.clone();
        let chat = "fixture@s.whatsapp.net".to_string();
        let event_chat = chat.clone();
        executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    crate::core_ontology::whatsapp::ensure_session(conn)?;
                    for (id, class) in [
                        ("foundation:RawFixtureFile", "foundation:File"),
                        ("foundation:RawFixtureRecord", "foundation:RawDataRecord"),
                        ("foundation:RawFixtureEvent", "foundation:WhatsAppRawEvent"),
                    ] {
                        crate::owl::Individual::new(id)
                            .assert_without_icon(conn, class, "Fixture", ORIGIN)
                            .map_err(|e| e.to_string())?;
                    }
                    let record = crate::owl::Individual::new("foundation:RawFixtureRecord");
                    record
                        .add_property(
                            conn,
                            "foundation:rawFile",
                            vec![Object::Iri("foundation:RawFixtureFile".into())],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                    let event = crate::owl::Individual::new("foundation:RawFixtureEvent");
                    for (property, value) in [
                        (
                            "foundation:hasStatus",
                            Object::Iri("foundation:Pending".into()),
                        ),
                        (
                            "foundation:whatsappRawEventSession",
                            Object::Iri(event_session),
                        ),
                        ("foundation:whatsappRawEventScope", Object::Iri(event_scope)),
                        (
                            "foundation:whatsappRawEventSourceRecord",
                            Object::Iri("foundation:RawFixtureRecord".into()),
                        ),
                        ("foundation:whatsappRawEventPath", literal("/2/0".into())),
                        (
                            "foundation:whatsappRawEventLocatorVersion",
                            literal("1".into()),
                        ),
                        ("foundation:whatsappRawEventChatKey", literal(event_chat)),
                        (
                            "foundation:whatsappRawEventMessageId",
                            literal("fixture-id".into()),
                        ),
                        ("foundation:whatsappRawEventFromMe", Object::Boolean(false)),
                        (
                            "foundation:whatsappRawEventTimestampMs",
                            Object::Integer(1_700_000_000_000),
                        ),
                    ] {
                        event
                            .add_property(conn, property, vec![value], ORIGIN)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(String::new())
                })
            })
            .await
            .unwrap();
        assert!(upsert_anchor(
            &executor,
            session.clone(),
            scope_b.clone(),
            chat.clone(),
            "foundation:RawFixtureEvent".into()
        )
        .await
        .is_err());
        upsert_anchor(
            &executor,
            session.clone(),
            scope_a.clone(),
            chat.clone(),
            "foundation:RawFixtureEvent".into(),
        )
        .await
        .unwrap();
        upsert_anchor(
            &executor,
            session,
            scope_a.clone(),
            chat,
            "foundation:RawFixtureEvent".into(),
        )
        .await
        .unwrap();
        assert!(recovery_page(&executor, scope_b, None, None)
            .await
            .unwrap()
            .points
            .is_empty());
        let lookup_scope = scope_a.clone();
        executor
            .read(move |conn| {
                crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                    let key = checkpoint_iri(&lookup_scope, "fixture@s.whatsapp.net");
                    assert_eq!(
                        iri(one(
                            conn,
                            &key,
                            "foundation:whatsappRawRecoveryScope",
                            snapshot
                        )?)?,
                        lookup_scope
                    );
                    let session = iri(one(
                        conn,
                        &key,
                        "foundation:whatsappRawRecoverySession",
                        snapshot,
                    )?)?;
                    let chat = text(one(
                        conn,
                        &key,
                        "foundation:whatsappRawRecoveryChatKey",
                        snapshot,
                    )?)?;
                    let event = iri(one(
                        conn,
                        &key,
                        "foundation:whatsappRawRecoveryAnchor",
                        snapshot,
                    )?)?;
                    let state = text(one(
                        conn,
                        &key,
                        "foundation:whatsappRawRecoveryState",
                        snapshot,
                    )?)?;
                    assert_eq!(state, "pending");
                    anchor(conn, &event, &session, &lookup_scope, &chat, snapshot)?;
                    Ok(())
                })
            })
            .await
            .unwrap();
        let point = recovery_page(&executor, scope_a.clone(), None, None)
            .await
            .unwrap()
            .points
            .pop()
            .unwrap();
        let (a, b) = tokio::join!(
            prepare_request(
                &executor,
                scope_a.clone(),
                point.clone(),
                "request-a".into()
            ),
            prepare_request(&executor, scope_a.clone(), point, "request-b".into())
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let request = a.or(b).unwrap();
        let prepared_point = recovery_page(&executor, scope_a.clone(), None, None)
            .await
            .unwrap()
            .points
            .pop()
            .unwrap();
        assert_eq!(
            prepared_point.current_request.as_deref(),
            Some(request.as_str())
        );
        assert!(is_prepared_request(
            prepared_point.current_request_state.as_deref()
        ));
        let (a, b) = tokio::join!(
            start_attempt(
                &executor,
                scope_a.clone(),
                request.clone(),
                "attempt-a".into()
            ),
            start_attempt(
                &executor,
                scope_a.clone(),
                request.clone(),
                "attempt-b".into()
            )
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let attempted_point = recovery_page(&executor, scope_a.clone(), None, None)
            .await
            .unwrap()
            .points
            .pop()
            .unwrap();
        assert!(!is_prepared_request(
            attempted_point.current_request_state.as_deref()
        ));
        assert!(start_attempt_with_policy(
            &executor,
            scope_a.clone(),
            request.clone(),
            "prepared-must-not-retry".into(),
            true
        )
        .await
        .is_err());
        assert!(start_attempt(
            &executor,
            scope_a.clone(),
            request.clone(),
            "attempt-early".into()
        )
        .await
        .is_err());
        assert!(start_attempt(
            &executor,
            "foundation:wrong-scope".into(),
            request.clone(),
            "attempt-wrong-account".into()
        )
        .await
        .is_err());
        let old_scope = scope_a.clone();
        let request_copy = request.clone();
        executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let event = crate::owl::Individual::new("foundation:RawOlderFixtureEvent");
                    event
                        .assert_without_icon(
                            conn,
                            "foundation:WhatsAppRawEvent",
                            "Evento anterior",
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                    for (property, value) in [
                        (
                            "foundation:hasStatus",
                            Object::Iri("foundation:Pending".into()),
                        ),
                        (
                            "foundation:whatsappRawEventSession",
                            Object::Iri(crate::core_ontology::whatsapp::SESSION_IRI.into()),
                        ),
                        (
                            "foundation:whatsappRawEventScope",
                            Object::Iri(old_scope.clone()),
                        ),
                        (
                            "foundation:whatsappRawEventSourceRecord",
                            Object::Iri("foundation:RawFixtureRecord".into()),
                        ),
                        ("foundation:whatsappRawEventPath", literal("/2/1".into())),
                        (
                            "foundation:whatsappRawEventLocatorVersion",
                            literal("1".into()),
                        ),
                        ("foundation:whatsappRawEventKind", literal("message".into())),
                        (
                            "foundation:whatsappRawEventChatKey",
                            literal("fixture@s.whatsapp.net".into()),
                        ),
                        (
                            "foundation:whatsappRawEventMessageId",
                            literal("older-id".into()),
                        ),
                        ("foundation:whatsappRawEventFromMe", Object::Boolean(false)),
                        (
                            "foundation:whatsappRawEventTimestampMs",
                            Object::Integer(1_600_000_000_000),
                        ),
                    ] {
                        event
                            .add_property(conn, property, vec![value], ORIGIN)
                            .map_err(|e| e.to_string())?;
                    }
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    let target = checkpoint_iri(&old_scope, "fixture@s.whatsapp.net");
                    let attempt = iri(one(
                        conn,
                        &request_copy,
                        "foundation:whatsappRawRequestLastAttempt",
                        snapshot,
                    )?)?;
                    let original_anchor = iri(one(
                        conn,
                        &target,
                        "foundation:whatsappRawRecoveryAnchor",
                        snapshot,
                    )?)?;
                    let job = crate::owl::Individual::new("foundation:RawDeliveryFixtureJob");
                    job.assert_without_icon(
                        conn,
                        "foundation:WhatsAppInboundEnvelopeJob",
                        "Fixture",
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
                    let first = apply_raw_delivery(
                        conn,
                        &attempt,
                        &request_copy,
                        &target,
                        &old_scope,
                        "foundation:RawFixtureRecord",
                        "foundation:RawDeliveryFixtureJob",
                        None,
                        snapshot,
                    )?;
                    assert_eq!(first, (true, false));
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    let repeated = apply_raw_delivery(
                        conn,
                        &attempt,
                        &request_copy,
                        &target,
                        &old_scope,
                        "foundation:RawFixtureRecord",
                        "foundation:RawDeliveryFixtureJob",
                        None,
                        snapshot,
                    )?;
                    assert_eq!(repeated, (false, false));
                    assert_eq!(
                        iri(one(
                            conn,
                            &target,
                            "foundation:whatsappRawRecoveryAnchor",
                            snapshot
                        )?)?,
                        original_anchor
                    );
                    assert_eq!(
                        text(one(
                            conn,
                            &attempt,
                            "foundation:whatsappRawAttemptState",
                            snapshot
                        )?)?,
                        "page_observed"
                    );
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    let no_progress = apply_raw_delivery(
                        conn,
                        &attempt,
                        &request_copy,
                        &target,
                        &old_scope,
                        "foundation:RawFixtureRecord",
                        "foundation:RawDeliveryFixtureJob",
                        Some(vec![("/2/0".into(), "foundation:RawFixtureEvent".into())]),
                        snapshot,
                    )?;
                    assert_eq!(no_progress, (false, false));
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    assert_eq!(
                        text(one(
                            conn,
                            &target,
                            "foundation:whatsappRawRecoveryState",
                            snapshot
                        )?)?,
                        "inconclusive"
                    );
                    Ok(String::new())
                })
            })
            .await
            .unwrap();
        start_attempt(
            &executor,
            scope_a.clone(),
            request.clone(),
            "attempt-after-observed-no-progress".into(),
        )
        .await
        .unwrap();
        let old_scope = scope_a.clone();
        let request_copy = request.clone();
        executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    let target = checkpoint_iri(&old_scope, "fixture@s.whatsapp.net");
                    let attempt = iri(one(
                        conn,
                        &request_copy,
                        "foundation:whatsappRawRequestLastAttempt",
                        snapshot,
                    )?)?;
                    assert_eq!(
                        text(one(
                            conn,
                            &attempt,
                            "foundation:whatsappRawAttemptState",
                            snapshot
                        )?)?,
                        "sending_uncertain"
                    );
                    assert_eq!(
                        text(one(
                            conn,
                            &request_copy,
                            "foundation:whatsappRawRequestState",
                            snapshot
                        )?)?,
                        "sending_uncertain"
                    );
                    let complete = apply_raw_delivery(
                        conn,
                        &attempt,
                        &request_copy,
                        &target,
                        &old_scope,
                        "foundation:RawFixtureRecord",
                        "foundation:RawDeliveryFixtureJob",
                        Some(vec![(
                            "/2/1".into(),
                            "foundation:RawOlderFixtureEvent".into(),
                        )]),
                        snapshot,
                    )?;
                    assert_eq!(complete, (true, true));
                    // Restore the occupied fixture slot for the capacity assertions below.
                    crate::owl::Individual::new(&attempt)
                        .add_property(
                            conn,
                            "foundation:whatsappRawAttemptState",
                            vec![literal("sending_uncertain".into())],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                    let slot = crate::whatsapp_store::stable_iri(
                        "WhatsAppRawTransportSlot",
                        &format!("{}\0{}", crate::core_ontology::whatsapp::SESSION_IRI, 0),
                    );
                    crate::owl::Individual::new(&slot)
                        .add_property(
                            conn,
                            "foundation:whatsappRawTransportSlotAttempt",
                            vec![Object::Iri(attempt)],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(String::new())
                })
            })
            .await
            .unwrap();
        let older = recovery_page(&executor, scope_a.clone(), None, None)
            .await
            .unwrap()
            .points
            .pop()
            .unwrap();
        assert_eq!(older.message_id, "older-id");
        assert_eq!(older.state, "inconclusive");
        assert!(
            prepare_request(&executor, scope_a.clone(), older, "request-next".into())
                .await
                .is_ok()
        );
        let fixture_scope = scope_a.clone();
        executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    for index in 0..11 {
                        let id = format!("foundation:RawCapacityFixture{index}");
                        let event = crate::owl::Individual::new(&id);
                        event
                            .assert_without_icon(
                                conn,
                                "foundation:WhatsAppRawEvent",
                                "Evento teste",
                                ORIGIN,
                            )
                            .map_err(|e| e.to_string())?;
                        for (property, value) in [
                            (
                                "foundation:hasStatus",
                                Object::Iri("foundation:Pending".into()),
                            ),
                            (
                                "foundation:whatsappRawEventSession",
                                Object::Iri(crate::core_ontology::whatsapp::SESSION_IRI.into()),
                            ),
                            (
                                "foundation:whatsappRawEventScope",
                                Object::Iri(fixture_scope.clone()),
                            ),
                            (
                                "foundation:whatsappRawEventSourceRecord",
                                Object::Iri("foundation:RawFixtureRecord".into()),
                            ),
                            (
                                "foundation:whatsappRawEventPath",
                                literal(format!("/2/{index}")),
                            ),
                            (
                                "foundation:whatsappRawEventLocatorVersion",
                                literal("1".into()),
                            ),
                            (
                                "foundation:whatsappRawEventChatKey",
                                literal(format!("chat{index}@s.whatsapp.net")),
                            ),
                            (
                                "foundation:whatsappRawEventMessageId",
                                literal(format!("message-{index}")),
                            ),
                            ("foundation:whatsappRawEventFromMe", Object::Boolean(false)),
                            (
                                "foundation:whatsappRawEventTimestampMs",
                                Object::Integer(1_700_000_000_000),
                            ),
                        ] {
                            event
                                .add_property(conn, property, vec![value], ORIGIN)
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    Ok(String::new())
                })
            })
            .await
            .unwrap();
        let mut fifth_request = String::new();
        for index in 0..4 {
            let chat = format!("chat{index}@s.whatsapp.net");
            let event = format!("foundation:RawCapacityFixture{index}");
            upsert_anchor(
                &executor,
                crate::core_ontology::whatsapp::SESSION_IRI.into(),
                scope_a.clone(),
                chat.clone(),
                event,
            )
            .await
            .unwrap();
            let point = recovery_page(&executor, scope_a.clone(), None, None)
                .await
                .unwrap()
                .points
                .into_iter()
                .find(|point| point.chat_key == chat)
                .unwrap();
            let request = prepare_request(
                &executor,
                scope_a.clone(),
                point,
                format!("capacity-request-{index}"),
            )
            .await
            .unwrap();
            if index == 3 {
                fifth_request = request.clone();
            }
            let result = start_attempt(
                &executor,
                scope_a.clone(),
                request,
                format!("capacity-attempt-{index}"),
            )
            .await;
            if index < 3 {
                assert!(result.is_ok(), "slot {index} unavailable: {result:?}");
            } else {
                assert!(result.is_err(), "fifth network attempt was admitted");
            }
        }
        for index in 4..11 {
            let chat = format!("chat{index}@s.whatsapp.net");
            let event = format!("foundation:RawCapacityFixture{index}");
            upsert_anchor(
                &executor,
                crate::core_ontology::whatsapp::SESSION_IRI.into(),
                scope_a.clone(),
                chat.clone(),
                event,
            )
            .await
            .unwrap();
            let point = recovery_page(&executor, scope_a.clone(), None, None)
                .await
                .unwrap()
                .points
                .into_iter()
                .find(|point| point.chat_key == chat)
                .unwrap();
            let prepared = prepare_request(
                &executor,
                scope_a.clone(),
                point,
                format!("prepared-request-{index}"),
            )
            .await
            .unwrap();
            assert!(start_attempt_with_policy(
                &executor,
                scope_a.clone(),
                prepared,
                format!("prepared-attempt-{index}"),
                true
            )
            .await
            .is_err());
        }
        let mut backlog_cursor = None;
        let mut backlog_snapshot = None;
        let mut backlog_requests = std::collections::HashSet::new();
        loop {
            let (entries, snapshot, next, invalid) =
                list_backlog_page(&executor, scope_a.clone(), backlog_snapshot, backlog_cursor)
                    .await
                    .unwrap();
            assert_eq!(invalid, 0);
            assert!(entries.len() <= 2);
            for (request, _, _, _, _) in entries {
                assert!(backlog_requests.insert(request));
            }
            backlog_snapshot = Some(snapshot);
            backlog_cursor = next;
            if backlog_cursor.is_none() {
                break;
            }
        }
        // The original request is no longer current after the replay advances
        // its recovery anchor; only the three capacity-limited requests remain
        // eligible for retry. Prepared-only rows are deliberately excluded.
        assert_eq!(
            backlog_requests.len(),
            3,
            "stale and prepared rows must not hide or duplicate retry candidates"
        );
        let stale_request = fifth_request.clone();
        let (stale_target, original_anchor) = executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    let target = iri(one(
                        conn,
                        &stale_request,
                        "foundation:whatsappRawRequestTarget",
                        snapshot,
                    )?)?;
                    let original = iri(one(
                        conn,
                        &target,
                        "foundation:whatsappRawRecoveryAnchor",
                        snapshot,
                    )?)?;
                    crate::owl::Individual::new(&target)
                        .add_property(
                            conn,
                            "foundation:whatsappRawRecoveryAnchor",
                            vec![Object::Iri("foundation:RawOlderFixtureEvent".into())],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(format!("{target}\n{original}"))
                })
            })
            .await
            .map(|value| {
                let (target, anchor) = value.split_once('\n').unwrap();
                (target.to_string(), anchor.to_string())
            })
            .unwrap();
        let stale_error = start_attempt_with_policy(
            &executor,
            scope_a.clone(),
            fifth_request.clone(),
            "prepared-stale-anchor".into(),
            true,
        )
        .await
        .unwrap_err();
        assert!(stale_error.contains("anchor changed"));
        executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    crate::owl::Individual::new(&stale_target)
                        .add_property(
                            conn,
                            "foundation:whatsappRawRecoveryAnchor",
                            vec![Object::Iri(original_anchor)],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(String::new())
                })
            })
            .await
            .unwrap();
        let request_for_expiry = request.clone();
        let old_attempt = executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    let attempt = iri(one(
                        conn,
                        &request_for_expiry,
                        "foundation:whatsappRawRequestLastAttempt",
                        snapshot,
                    )?)?;
                    crate::owl::Individual::new(&attempt)
                        .add_property(
                            conn,
                            "foundation:whatsappRawAttemptResponseWaitUntil",
                            vec![Object::DateTime(
                                (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(),
                            )],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(attempt)
                })
            })
            .await
            .unwrap();
        start_attempt(
            &executor,
            scope_a.clone(),
            fifth_request.clone(),
            "capacity-retry-after-timeout".into(),
        )
        .await
        .unwrap();
        let old_attempt_for_release = old_attempt.clone();
        let late_request = request.clone();
        let late_scope = scope_a.clone();
        executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let snapshot =
                        crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                    let target = checkpoint_iri(&late_scope, "fixture@s.whatsapp.net");
                    apply_raw_delivery(
                        conn,
                        &old_attempt_for_release,
                        &late_request,
                        &target,
                        &late_scope,
                        "foundation:RawFixtureRecord",
                        "foundation:RawDeliveryFixtureJob",
                        None,
                        snapshot,
                    )?;
                    Ok(String::new())
                })
            })
            .await
            .unwrap();
        let new_attempt = executor
            .read(move |conn| {
                crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                    iri(one(
                        conn,
                        &fifth_request,
                        "foundation:whatsappRawRequestLastAttempt",
                        snapshot,
                    )?)
                })
            })
            .await
            .unwrap();
        let new_attempt_check = new_attempt.clone();
        let still_assigned = executor
            .read(move |conn| {
                crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                    for ordinal in 0..4i64 {
                        let slot = crate::whatsapp_store::stable_iri(
                            "WhatsAppRawTransportSlot",
                            &format!("{}\0{ordinal}", crate::core_ontology::whatsapp::SESSION_IRI),
                        );
                        if optional(
                            conn,
                            &slot,
                            "foundation:whatsappRawTransportSlotAttempt",
                            snapshot,
                        )?
                        .map(iri)
                        .transpose()?
                        .as_deref()
                            == Some(&new_attempt_check)
                        {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                })
            })
            .await
            .unwrap();
        assert!(
            still_assigned,
            "late response released a newer attempt's slot"
        );
        let backlog_scope = scope_a.clone();
        executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    for index in 0..3 {
                        let chat = format!("backlog{index}@s.whatsapp.net");
                        let event = crate::owl::Individual::new(format!(
                            "foundation:RawBacklogFixture{index}"
                        ));
                        event
                            .assert_without_icon(
                                conn,
                                "foundation:WhatsAppRawEvent",
                                "Evento anterior",
                                ORIGIN,
                            )
                            .map_err(|e| e.to_string())?;
                        for (property, value) in [
                            (
                                "foundation:hasStatus",
                                Object::Iri("foundation:Pending".into()),
                            ),
                            (
                                "foundation:whatsappRawEventSession",
                                Object::Iri(crate::core_ontology::whatsapp::SESSION_IRI.into()),
                            ),
                            (
                                "foundation:whatsappRawEventScope",
                                Object::Iri(backlog_scope.clone()),
                            ),
                            (
                                "foundation:whatsappRawEventSourceRecord",
                                Object::Iri("foundation:RawFixtureRecord".into()),
                            ),
                            (
                                "foundation:whatsappRawEventPath",
                                literal(format!("/3/{index}")),
                            ),
                            (
                                "foundation:whatsappRawEventLocatorVersion",
                                literal("1".into()),
                            ),
                            ("foundation:whatsappRawEventKind", literal("message".into())),
                            ("foundation:whatsappRawEventChatKey", literal(chat)),
                            (
                                "foundation:whatsappRawEventMessageId",
                                literal(format!("backlog-message-{index}")),
                            ),
                            ("foundation:whatsappRawEventFromMe", Object::Boolean(false)),
                            (
                                "foundation:whatsappRawEventTimestampMs",
                                Object::Integer(1_700_000_000_000),
                            ),
                        ] {
                            event
                                .add_property(conn, property, vec![value], ORIGIN)
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    Ok(String::new())
                })
            })
            .await
            .unwrap();
        let mut backlog_request_iris = Vec::new();
        for index in 0..3 {
            let chat = format!("backlog{index}@s.whatsapp.net");
            upsert_anchor(
                &executor,
                crate::core_ontology::whatsapp::SESSION_IRI.into(),
                scope_a.clone(),
                chat.clone(),
                format!("foundation:RawBacklogFixture{index}"),
            )
            .await
            .unwrap();
            let point = recovery_page(&executor, scope_a.clone(), None, None)
                .await
                .unwrap()
                .points
                .into_iter()
                .find(|point| point.chat_key == chat)
                .unwrap();
            let request = prepare_request(
                &executor,
                scope_a.clone(),
                point,
                format!("backlog-id-{index}"),
            )
            .await
            .unwrap();
            backlog_request_iris.push(request.clone());
            let request_for_write = request.clone();
            let target = checkpoint_iri(&scope_a, &chat);
            executor
                .write(move |conn| {
                    crate::owl::with_transaction(conn, |conn| {
                        crate::owl::Individual::new(&target)
                            .replace_property_literals(
                                conn,
                                "foundation:whatsappRawRecoveryState",
                                vec![literal("inconclusive".into())],
                                ORIGIN,
                            )
                            .map_err(|e| e.to_string())?;
                        crate::owl::Individual::new(&request_for_write)
                            .replace_property_literals(
                                conn,
                                "foundation:whatsappRawRequestState",
                                vec![literal("inconclusive".into())],
                                ORIGIN,
                            )
                            .map_err(|e| e.to_string())?;
                        Ok(String::new())
                    })
                })
                .await
                .unwrap();
        }
        let (mut cursor, mut snapshot, mut found) = (None, None, Vec::new());
        loop {
            let (entries, tx, next, invalid) =
                list_backlog_page(&executor, scope_a.clone(), snapshot, cursor)
                    .await
                    .unwrap();
            assert_eq!(invalid, 0);
            found.extend(entries.into_iter().map(|entry| entry.0));
            snapshot = Some(tx);
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        for request in backlog_request_iris {
            assert!(found.contains(&request));
        }
    }
}

pub async fn recovery_page(
    executor: &DbExecutor,
    account_scope: String,
    snapshot_tx: Option<i64>,
    cursor: Option<RecordListCursor>,
) -> Result<RawRecoveryPage, String> {
    if account_scope.is_empty() {
        return Err("Missing authenticated account scope".into());
    }
    executor
        .read(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, _| {
                let page = crate::owl::list_records_keyset_page(
                    conn,
                    crate::owl::RecordListQuery {
                        type_predicate: "rdf:type",
                        class_iri: CLASS,
                        parent_predicate: "foundation:whatsappRawRecoveryScope",
                        parent_iri: Some(&account_scope),
                        state_predicate: "foundation:hasStatus",
                        state_iri: None,
                        snapshot_tx,
                        after_tx: None,
                        limit: 16,
                    },
                    cursor.as_ref(),
                )
                .map_err(|e| e.to_string())?;
                let mut points = Vec::new();
                let mut invalid = 0usize;
                for row in page.items {
                    let point = (|| -> Result<RawRecoveryPoint, String> {
                        if iri(one(
                            conn,
                            &row.iri,
                            "foundation:whatsappRawRecoveryScope",
                            page.snapshot_tx,
                        )?)? != account_scope
                        {
                            return Err("Checkpoint scope mismatch".into());
                        }
                        let session = iri(one(
                            conn,
                            &row.iri,
                            "foundation:whatsappRawRecoverySession",
                            page.snapshot_tx,
                        )?)?;
                        let chat_key = text(one(
                            conn,
                            &row.iri,
                            "foundation:whatsappRawRecoveryChatKey",
                            page.snapshot_tx,
                        )?)?;
                        let event_iri = iri(one(
                            conn,
                            &row.iri,
                            "foundation:whatsappRawRecoveryAnchor",
                            page.snapshot_tx,
                        )?)?;
                        let state = text(one(
                            conn,
                            &row.iri,
                            "foundation:whatsappRawRecoveryState",
                            page.snapshot_tx,
                        )?)?;
                        if !matches!(
                            state.as_str(),
                            "pending" | "confirmed" | "exhausted" | "no_access" | "inconclusive"
                        ) {
                            return Err("Invalid RAW recovery state".into());
                        }
                        let (message_id, from_me, timestamp_ms) = anchor(
                            conn,
                            &event_iri,
                            &session,
                            &account_scope,
                            &chat_key,
                            page.snapshot_tx,
                        )?;
                        let current_request = optional(
                            conn,
                            &row.iri,
                            "foundation:whatsappRawRecoveryCurrentRequest",
                            page.snapshot_tx,
                        )?
                        .map(iri)
                        .transpose()?;
                        let current_request_state = if let Some(request) = &current_request {
                            if iri(one(
                                conn,
                                request,
                                "foundation:whatsappRawRequestTarget",
                                page.snapshot_tx,
                            )?)? != row.iri
                                || iri(one(
                                    conn,
                                    request,
                                    "foundation:whatsappRawRequestAnchor",
                                    page.snapshot_tx,
                                )?)? != event_iri
                            {
                                return Err("RAW current request changed".into());
                            }
                            Some(text(one(
                                conn,
                                request,
                                "foundation:whatsappRawRequestState",
                                page.snapshot_tx,
                            )?)?)
                        } else {
                            None
                        };
                        Ok(RawRecoveryPoint {
                            checkpoint_iri: row.iri,
                            chat_key,
                            event_iri,
                            message_id,
                            from_me,
                            timestamp_ms,
                            state,
                            current_request,
                            current_request_state,
                        })
                    })();
                    match point {
                        Ok(point) => points.push(point),
                        Err(_) => invalid += 1,
                    }
                }
                if invalid > 0 {
                    crate::diagnostics::log_backend(
                        "warn",
                        &format!("[whatsapp] raw_recovery_inconclusive={invalid}"),
                    );
                }
                Ok(RawRecoveryPage {
                    points,
                    snapshot_tx: page.snapshot_tx,
                    next_cursor: page.next_cursor,
                    inconclusive_count: invalid,
                })
            })
        })
        .await
}

async fn authenticated_scope(
    executor: &DbExecutor,
    client: &whatsapp_rust::Client,
) -> Result<String, String> {
    if !client.is_connected() {
        return Err("WhatsApp is not connected".into());
    }
    let phone = client
        .pn()
        .and_then(crate::commands::whatsapp::normalized_phone_from_pn_jid)
        .ok_or("Authenticated WhatsApp account unavailable")?;
    crate::whatsapp_store::ensure_whatsapp_import_scope(executor, &phone).await
}

pub(crate) async fn schedule_page(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    scope: String,
    snapshot_tx: Option<i64>,
    cursor: Option<RecordListCursor>,
) -> Result<RawSchedulePage, String> {
    if client.history_processing_paused() {
        return Err("history processing is paused".into());
    }
    if authenticated_scope(executor, client).await? != scope {
        return Err("WhatsApp account changed".into());
    }
    let page = recovery_page(executor, scope.clone(), snapshot_tx, cursor).await?;
    let mut sent = 0;
    let mut waiting_or_inconclusive = page.inconclusive_count;
    for point in page.points {
        if matches!(point.state.as_str(), "exhausted" | "no_access") {
            continue;
        }
        let jid = match whatsapp_rust::Jid::from_str(&point.chat_key) {
            Ok(jid) => jid,
            Err(_) => {
                waiting_or_inconclusive += 1;
                continue;
            }
        };
        let request = match point.current_request.clone() {
            Some(request) if is_prepared_request(point.current_request_state.as_deref()) => request,
            Some(_) => {
                waiting_or_inconclusive += 1;
                continue;
            }
            None => match prepare_request(
                executor,
                scope.clone(),
                point.clone(),
                client.generate_message_id().to_string(),
            )
            .await
            {
                Ok(request) => request,
                Err(_) => {
                    waiting_or_inconclusive += 1;
                    continue;
                }
            },
        };
        let attempt_id = client.generate_message_id().to_string();
        if start_attempt_with_policy(executor, scope.clone(), request, attempt_id.clone(), true)
            .await
            .is_err()
        {
            waiting_or_inconclusive += 1;
            continue;
        }
        if authenticated_scope(executor, client).await? != scope {
            return Err("WhatsApp account changed".into());
        }
        let attempt_id_typed = match whatsapp_rust::MessageId::new(&attempt_id) {
            Ok(id) => id,
            Err(_) => { waiting_or_inconclusive += 1; continue; }
        };
        match client
            .fetch_message_history_with_id(
                &jid,
                &point.message_id,
                point.from_me,
                point.timestamp_ms,
                100,
                &attempt_id_typed,
            )
            .await
        {
            Ok(()) => sent += 1,
            Err(_) => waiting_or_inconclusive += 1,
        }
    }
    Ok(RawSchedulePage {
        snapshot_tx: page.snapshot_tx,
        next_cursor: page.next_cursor,
        sent,
        waiting_or_inconclusive,
    })
}

type BacklogEntry = (String, String, String, bool, i64);
type BacklogPage = (Vec<BacklogEntry>, i64, Option<RecordListCursor>, usize);

async fn list_backlog_page(
    executor: &DbExecutor,
    lookup_scope: String,
    snapshot_tx: Option<i64>,
    cursor: Option<RecordListCursor>,
) -> Result<BacklogPage, String> {
    executor
        .read(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, _| {
                let page = crate::owl::list_records_keyset_page(
                    conn,
                    crate::owl::RecordListQuery {
                        type_predicate: "rdf:type",
                        class_iri: "foundation:WhatsAppRawHistoryRecoveryRequest",
                        parent_predicate: "foundation:whatsappRawRequestTarget",
                        parent_iri: None,
                        state_predicate: "foundation:hasStatus",
                        state_iri: None,
                        snapshot_tx,
                        after_tx: None,
                        limit: 100,
                    },
                    cursor.as_ref(),
                )
                .map_err(|e| e.to_string())?;
                let mut requests = Vec::new();
                let mut invalid = 0usize;
                let mut resume = page.next_cursor.clone();
                for row in page.items {
                    let entry =
                        (|| -> Result<Option<(String, String, String, bool, i64)>, String> {
                            let request_state = text(one(
                                conn,
                                &row.iri,
                                "foundation:whatsappRawRequestState",
                                page.snapshot_tx,
                            )?)?;
                            if !matches!(
                                request_state.as_str(),
                                "inconclusive" | "sending_uncertain"
                            ) {
                                return Ok(None);
                            }
                            let target = iri(one(
                                conn,
                                &row.iri,
                                "foundation:whatsappRawRequestTarget",
                                page.snapshot_tx,
                            )?)?;
                            if iri(one(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoveryScope",
                                page.snapshot_tx,
                            )?)? != lookup_scope
                            {
                                return Ok(None);
                            }
                            let target_state = text(one(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoveryState",
                                page.snapshot_tx,
                            )?)?;
                            let current_request = optional(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoveryCurrentRequest",
                                page.snapshot_tx,
                            )?
                            .map(iri)
                            .transpose()?;
                            if current_request.as_deref() != Some(row.iri.as_str()) {
                                return Ok(None);
                            }
                            let event = iri(one(
                                conn,
                                &row.iri,
                                "foundation:whatsappRawRequestAnchor",
                                page.snapshot_tx,
                            )?)?;
                            let target_anchor = iri(one(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoveryAnchor",
                                page.snapshot_tx,
                            )?)?;
                            if target_anchor != event
                                || (request_state == "inconclusive"
                                    && target_state != "inconclusive")
                            {
                                return Ok(None);
                            }
                            if let Some(last_attempt) = optional(
                                conn,
                                &row.iri,
                                "foundation:whatsappRawRequestLastAttempt",
                                page.snapshot_tx,
                            )?
                            .map(iri)
                            .transpose()?
                            {
                                if text(one(
                                    conn,
                                    &last_attempt,
                                    "foundation:whatsappRawAttemptState",
                                    page.snapshot_tx,
                                )?)? == "page_observed"
                                    && target_state != "inconclusive"
                                {
                                    return Ok(None);
                                }
                            }
                            let session = iri(one(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoverySession",
                                page.snapshot_tx,
                            )?)?;
                            let chat = text(one(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoveryChatKey",
                                page.snapshot_tx,
                            )?)?;
                            let (id, from_me, timestamp) = anchor(
                                conn,
                                &event,
                                &session,
                                &lookup_scope,
                                &chat,
                                page.snapshot_tx,
                            )?;
                            Ok(Some((row.iri.clone(), chat, id, from_me, timestamp)))
                        })();
                    match entry {
                        Ok(Some(entry)) => requests.push(entry),
                        Ok(None) => {}
                        Err(_) => invalid += 1,
                    }
                    if requests.len() == 2 {
                        resume = Some(RecordListCursor {
                            creation_tx: row.creation_tx,
                            subject: row.iri,
                        });
                        break;
                    }
                }
                Ok((requests, page.snapshot_tx, resume, invalid))
            })
        })
        .await
}

// @story foundation:UserStory_1794857495179
// @ac foundation:AcceptanceCriterion_1794898585962
pub(crate) async fn retry_backlog_page(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    scope: String,
    snapshot_tx: Option<i64>,
    cursor: Option<RecordListCursor>,
) -> Result<RawSchedulePage, String> {
    if client.history_processing_paused() {
        return Err("history processing is paused".into());
    }
    if authenticated_scope(executor, client).await? != scope {
        return Err("WhatsApp account changed".into());
    }
    let (requests, snapshot_tx, next_cursor, invalid) =
        list_backlog_page(executor, scope.clone(), snapshot_tx, cursor).await?;
    let mut sent = 0;
    let mut waiting_or_inconclusive = invalid;
    for (request, chat, message_id, from_me, timestamp) in requests {
        let jid = match whatsapp_rust::Jid::from_str(&chat) {
            Ok(jid) => jid,
            Err(_) => {
                waiting_or_inconclusive += 1;
                continue;
            }
        };
        let attempt_id = client.generate_message_id().to_string();
        if let Err(error) =
            start_attempt(executor, scope.clone(), request.clone(), attempt_id.clone()).await
        {
            let reason = match error.as_str() {
                "RAW page processing is still pending" => "page_processing_pending",
                "RAW attempt is not yet eligible" => "retry_backoff",
                "RAW request no longer current" | "RAW request anchor changed" => "request_stale",
                "RAW request scope changed" => "account_scope_changed",
                _ => "attempt_validation_failed",
            };
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] RAW history retry not started request={request} attempt={attempt_id} reason={reason} error={error}"),
            );
            waiting_or_inconclusive += 1;
            continue;
        }
        if authenticated_scope(executor, client).await? != scope {
            return Err("WhatsApp account changed".into());
        }
        let attempt_id_typed = match whatsapp_rust::MessageId::new(&attempt_id) {
            Ok(id) => id,
            Err(_) => { waiting_or_inconclusive += 1; continue; }
        };
        match client
            .fetch_message_history_with_id(&jid, &message_id, from_me, timestamp, 100, &attempt_id_typed)
            .await
        {
            Ok(()) => sent += 1,
            Err(_) => waiting_or_inconclusive += 1,
        }
    }
    Ok(RawSchedulePage {
        snapshot_tx,
        next_cursor,
        sent,
        waiting_or_inconclusive,
    })
}

pub async fn prepare_request(
    executor: &DbExecutor,
    scope: String,
    point: RawRecoveryPoint,
    request_id: String,
) -> Result<String, String> {
    if scope.is_empty() || request_id.is_empty() {
        return Err("Missing request identity".into());
    }
    executor
        .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                if iri(one(
                    conn,
                    &point.checkpoint_iri,
                    "foundation:whatsappRawRecoveryScope",
                    snapshot,
                )?)? != scope
                    || iri(one(
                        conn,
                        &point.checkpoint_iri,
                        "foundation:whatsappRawRecoveryAnchor",
                        snapshot,
                    )?)? != point.event_iri
                    || text(one(
                        conn,
                        &point.checkpoint_iri,
                        "foundation:whatsappRawRecoveryChatKey",
                        snapshot,
                    )?)? != point.chat_key
                {
                    return Err("RAW checkpoint changed".into());
                }
                let session = iri(one(
                    conn,
                    &point.checkpoint_iri,
                    "foundation:whatsappRawRecoverySession",
                    snapshot,
                )?)?;
                if anchor(
                    conn,
                    &point.event_iri,
                    &session,
                    &scope,
                    &point.chat_key,
                    snapshot,
                )? != (point.message_id, point.from_me, point.timestamp_ms)
                {
                    return Err("RAW anchor changed".into());
                }
                if optional(
                    conn,
                    &point.checkpoint_iri,
                    "foundation:whatsappRawRecoveryCurrentRequest",
                    snapshot,
                )?
                .is_some()
                {
                    return Err("RAW checkpoint already has an unresolved request".into());
                }
                let ids = vec![
                    "foundation:whatsappRawRequestId".into(),
                    "foundation:whatsappRawAttemptId".into(),
                ];
                if crate::owl::any_historical_lexical_value_as_of(conn, &ids, &request_id, snapshot)
                    .map_err(|e| e.to_string())?
                {
                    return Err("RAW history request id reused".into());
                }
                let request = crate::whatsapp_store::stable_iri(
                    "WhatsAppRawHistoryRecoveryRequest",
                    &request_id,
                );
                let item = crate::owl::Individual::new(&request);
                item.assert_without_icon(
                    conn,
                    "foundation:WhatsAppRawHistoryRecoveryRequest",
                    "Solicitação de histórico bruto",
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
                for (property, value) in [
                    (
                        "foundation:hasStatus",
                        Object::Iri("foundation:Pending".into()),
                    ),
                    (
                        "foundation:whatsappRawRequestTarget",
                        Object::Iri(point.checkpoint_iri.clone()),
                    ),
                    (
                        "foundation:whatsappRawRequestAnchor",
                        Object::Iri(point.event_iri),
                    ),
                    ("foundation:whatsappRawRequestId", literal(request_id)),
                    (
                        "foundation:whatsappRawRequestState",
                        literal("prepared".into()),
                    ),
                ] {
                    item.add_property(conn, property, vec![value], ORIGIN)
                        .map_err(|e| e.to_string())?;
                }
                crate::owl::Individual::new(&point.checkpoint_iri)
                    .add_property(
                        conn,
                        "foundation:whatsappRawRecoveryCurrentRequest",
                        vec![Object::Iri(request.clone())],
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
                Ok(request)
            })
        })
        .await
}

pub async fn response_is_candidate(
    executor: &DbExecutor,
    scope: String,
    request_id: String,
    chat: String,
) -> Result<bool, String> {
    if scope.is_empty() || request_id.is_empty() || chat.is_empty() {
        return Ok(false);
    }
    executor
        .read(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                let ids = vec![
                    "foundation:whatsappRawRequestId".into(),
                    "foundation:whatsappRawAttemptId".into(),
                ];
                let matches =
                    crate::owl::historical_lexical_matches_as_of(conn, &ids, &request_id, snapshot)
                        .map_err(|e| e.to_string())?;
                if matches.has_more || matches.matches.len() != 1 {
                    return Ok(false);
                }
                let (predicate, subject) = &matches.matches[0];
                let request = if predicate == "foundation:whatsappRawAttemptId" {
                    let state = text(one(
                        conn,
                        subject,
                        "foundation:whatsappRawAttemptState",
                        snapshot,
                    )?)?;
                    if !matches!(state.as_str(), "sending_uncertain" | "page_observed") {
                        return Ok(false);
                    }
                    iri(one(
                        conn,
                        subject,
                        "foundation:whatsappRawAttemptRequest",
                        snapshot,
                    )?)?
                } else {
                    return Ok(false);
                };
                let target = iri(one(
                    conn,
                    &request,
                    "foundation:whatsappRawRequestTarget",
                    snapshot,
                )?)?;
                let state = text(one(
                    conn,
                    &request,
                    "foundation:whatsappRawRequestState",
                    snapshot,
                )?)?;
                if !matches!(
                    state.as_str(),
                    "sending_uncertain" | "page_observed" | "inconclusive"
                ) {
                    return Ok(false);
                }
                Ok(iri(one(
                    conn,
                    &target,
                    "foundation:whatsappRawRecoveryScope",
                    snapshot,
                )?)? == scope
                    && text(one(
                        conn,
                        &target,
                        "foundation:whatsappRawRecoveryChatKey",
                        snapshot,
                    )?)? == chat)
            })
        })
        .await
}

pub async fn start_attempt(
    executor: &DbExecutor,
    scope: String,
    request: String,
    attempt_id: String,
) -> Result<(), String> {
    start_attempt_with_policy(executor, scope, request, attempt_id, false).await
}

async fn start_attempt_with_policy(
    executor: &DbExecutor,
    scope: String,
    request: String,
    attempt_id: String,
    prepared_only: bool,
) -> Result<(), String> {
    if scope.is_empty() || request.is_empty() || attempt_id.is_empty() {
        return Err("Missing RAW attempt identity".into());
    }
    executor
        .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                let target = iri(one(
                    conn,
                    &request,
                    "foundation:whatsappRawRequestTarget",
                    snapshot,
                )?)?;
                if iri(one(
                    conn,
                    &target,
                    "foundation:whatsappRawRecoveryScope",
                    snapshot,
                )?)? != scope
                {
                    return Err("RAW request scope changed".into());
                }
                let request_state = text(one(
                    conn,
                    &request,
                    "foundation:whatsappRawRequestState",
                    snapshot,
                )?)?;
                if prepared_only && request_state != "prepared" {
                    return Err("RAW request is not prepared".into());
                }
                if !matches!(
                    request_state.as_str(),
                    "prepared" | "sending_uncertain" | "inconclusive"
                ) {
                    return Err("RAW request cannot be sent".into());
                }
                let target_state = text(one(
                    conn,
                    &target,
                    "foundation:whatsappRawRecoveryState",
                    snapshot,
                )?)?;
                if request_state != "inconclusive"
                    && iri(one(
                        conn,
                        &target,
                        "foundation:whatsappRawRecoveryCurrentRequest",
                        snapshot,
                    )?)? != request
                {
                    return Err("RAW request no longer current".into());
                }
                if request_state != "inconclusive"
                    && iri(one(
                        conn,
                        &target,
                        "foundation:whatsappRawRecoveryAnchor",
                        snapshot,
                    )?)? != iri(one(
                        conn,
                        &request,
                        "foundation:whatsappRawRequestAnchor",
                        snapshot,
                    )?)?
                {
                    return Err("RAW request anchor changed".into());
                }
                let now = chrono::Utc::now();
                let mut ordinal = 1i64;
                if let Some(last) = optional(
                    conn,
                    &request,
                    "foundation:whatsappRawRequestLastAttempt",
                    snapshot,
                )? {
                    let last = iri(last)?;
                    if iri(one(
                        conn,
                        &last,
                        "foundation:whatsappRawAttemptRequest",
                        snapshot,
                    )?)? != request
                    {
                        return Err("RAW attempt target is ambiguous".into());
                    }
                    let old_ordinal = match one(
                        conn,
                        &last,
                        "foundation:whatsappRawAttemptOrdinal",
                        snapshot,
                    )? {
                        Object::Integer(value) if value > 0 => value,
                        Object::Literal {
                            value,
                            datatype: Some(datatype),
                            ..
                        } if datatype == "xsd:integer" => value
                            .parse::<i64>()
                            .ok()
                            .filter(|value| *value > 0)
                            .ok_or("Invalid RAW attempt ordinal")?,
                        _ => return Err("Invalid RAW attempt ordinal".into()),
                    };
                    ordinal = old_ordinal
                        .checked_add(1)
                        .ok_or("RAW attempt ordinal overflow")?;
                    let last_state = text(one(
                        conn,
                        &last,
                        "foundation:whatsappRawAttemptState",
                        snapshot,
                    )?)?;
                    // A correlated page can be durably observed without advancing this
                    // conversation's oldest-message anchor. Retry only if the target is
                    // explicitly inconclusive and still points to this request/anchor.
                    if last_state == "page_observed" {
                        if target_state != "inconclusive"
                            || iri(one(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoveryCurrentRequest",
                                snapshot,
                            )?)? != request
                            || iri(one(
                                conn,
                                &target,
                                "foundation:whatsappRawRecoveryAnchor",
                                snapshot,
                            )?)? != iri(one(
                                conn,
                                &request,
                                "foundation:whatsappRawRequestAnchor",
                                snapshot,
                            )?)?
                        {
                            return Err("RAW page processing is still pending".into());
                        }
                    }
                    if last_state == "sending_uncertain" {
                        let until = one(
                            conn,
                            &last,
                            "foundation:whatsappRawAttemptNotBefore",
                            snapshot,
                        )?;
                        let time = match until {
                            Object::DateTime(value) => value,
                            Object::Literal {
                                value,
                                datatype: Some(datatype),
                                ..
                            } if datatype == "xsd:dateTime" => value,
                            _ => return Err("Invalid RAW retry time".into()),
                        };
                        if chrono::DateTime::parse_from_rfc3339(&time)
                            .map_err(|_| "Invalid RAW retry time")?
                            .with_timezone(&chrono::Utc)
                            > now
                        {
                            return Err("RAW attempt is not yet eligible".into());
                        }
                    } else if !matches!(last_state.as_str(), "expired" | "page_observed") {
                        return Err("Unknown RAW attempt state".into());
                    }
                }
                let ids = vec![
                    "foundation:whatsappRawRequestId".into(),
                    "foundation:whatsappRawAttemptId".into(),
                ];
                if crate::owl::any_historical_lexical_value_as_of(conn, &ids, &attempt_id, snapshot)
                    .map_err(|e| e.to_string())?
                {
                    return Err("RAW history attempt id reused".into());
                }
                let session = iri(one(
                    conn,
                    &target,
                    "foundation:whatsappRawRecoverySession",
                    snapshot,
                )?)?;
                let chat = text(one(
                    conn,
                    &target,
                    "foundation:whatsappRawRecoveryChatKey",
                    snapshot,
                )?)?;
                let slot = transport_slot(conn, &session, &scope, &chat, snapshot, now)?;
                let attempt = crate::whatsapp_store::stable_iri(
                    "WhatsAppRawHistoryRecoveryAttempt",
                    &attempt_id,
                );
                let item = crate::owl::Individual::new(&attempt);
                item.assert_without_icon(
                    conn,
                    "foundation:WhatsAppRawHistoryRecoveryAttempt",
                    "Tentativa de histórico bruto",
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
                let retry_at = (now + chrono::Duration::seconds(60)).to_rfc3339();
                for (property, value) in [
                    (
                        "foundation:hasStatus",
                        Object::Iri("foundation:Pending".into()),
                    ),
                    (
                        "foundation:whatsappRawAttemptRequest",
                        Object::Iri(request.clone()),
                    ),
                    ("foundation:whatsappRawAttemptId", literal(attempt_id)),
                    (
                        "foundation:whatsappRawAttemptState",
                        literal("sending_uncertain".into()),
                    ),
                    (
                        "foundation:whatsappRawAttemptOrdinal",
                        Object::Integer(ordinal),
                    ),
                    (
                        "foundation:whatsappRawAttemptNotBefore",
                        Object::DateTime(retry_at.clone()),
                    ),
                    (
                        "foundation:whatsappRawAttemptResponseWaitUntil",
                        Object::DateTime(retry_at),
                    ),
                ] {
                    item.add_property(conn, property, vec![value], ORIGIN)
                        .map_err(|e| e.to_string())?;
                }
                crate::owl::Individual::new(&request)
                    .add_property(
                        conn,
                        "foundation:whatsappRawRequestLastAttempt",
                        vec![Object::Iri(attempt.clone())],
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
                crate::owl::Individual::new(&slot)
                    .add_property(
                        conn,
                        "foundation:whatsappRawTransportSlotAttempt",
                        vec![Object::Iri(attempt)],
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
                if request_state != "inconclusive" {
                    crate::owl::Individual::new(&request)
                        .add_property(
                            conn,
                            "foundation:whatsappRawRequestState",
                            vec![literal("sending_uncertain".into())],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                }
                Ok(String::new())
            })
        })
        .await
        .map(|_| ())
}

#[cfg(any())]
pub(crate) async fn record_correlated_delivery(
    executor: &DbExecutor,
    scope: String,
    notification_job: String,
    proof: crate::whatsapp_store::HistoryRawProof,
) -> Result<bool, String> {
    record_correlated_raw(executor, scope, notification_job, proof, true).await
}

#[cfg(any())]
pub(crate) async fn record_correlated_arrival(
    executor: &DbExecutor,
    scope: String,
    notification_job: String,
    proof: crate::whatsapp_store::HistoryRawProof,
) -> Result<bool, String> {
    record_correlated_raw(executor, scope, notification_job, proof, false).await
}

#[cfg(any())]
async fn record_correlated_raw(
    executor: &DbExecutor,
    scope: String,
    notification_job: String,
    proof: crate::whatsapp_store::HistoryRawProof,
    advance: bool,
) -> Result<bool, String> {
    let evidence = if advance {
        crate::whatsapp_store::verified_history_notification_request(
            executor,
            notification_job.clone(),
            &proof,
        )
        .await?
    } else {
        crate::whatsapp_store::verified_history_receipt(executor, notification_job.clone(), &proof)
            .await?
    };
    let Some(request_id) = evidence.request_id.clone() else {
        crate::diagnostics::log_backend(
            "info",
            "[whatsapp] RAW correlation class=missing_request_id",
        );
        return Ok(false);
    };
    let result = executor
        .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
                evidence.verify_snapshot(conn)?;
                crate::whatsapp_store::verify_history_raw_provenance(conn, &proof, snapshot)?;
                let manifest = if advance {
                    Some(crate::whatsapp_store::verify_raw_history_page_manifest(
                        conn,
                        &proof.record,
                        snapshot,
                    )?)
                } else {
                    None
                };
                let ids = vec![
                    "foundation:whatsappRawRequestId".into(),
                    "foundation:whatsappRawAttemptId".into(),
                ];
                let matches =
                    crate::owl::historical_lexical_matches_as_of(conn, &ids, &request_id, snapshot)
                        .map_err(|e| e.to_string())?;
                if matches.matches.is_empty() && !matches.has_more {
                    return Ok("unmatched".into());
                }
                if matches.has_more
                    || matches.matches.len() != 1
                    || matches.matches[0].0 != "foundation:whatsappRawAttemptId"
                {
                    return Err("RAW response attempt is ambiguous".into());
                }
                let attempt = matches.matches[0].1.clone();
                if text(one(
                    conn,
                    &attempt,
                    "foundation:whatsappRawAttemptId",
                    snapshot,
                )?)? != request_id
                {
                    return Err("RAW response attempt changed".into());
                }
                let request = iri(one(
                    conn,
                    &attempt,
                    "foundation:whatsappRawAttemptRequest",
                    snapshot,
                )?)?;
                let target = iri(one(
                    conn,
                    &request,
                    "foundation:whatsappRawRequestTarget",
                    snapshot,
                )?)?;
                if iri(one(
                    conn,
                    &target,
                    "foundation:whatsappRawRecoveryScope",
                    snapshot,
                )?)? != scope
                    || iri(one(
                        conn,
                        &notification_job,
                        "foundation:whatsappInboundJobScope",
                        snapshot,
                    )?)? != scope
                {
                    return Err("RAW response belongs to a different account".into());
                }
                let (arrived, advanced) = apply_raw_delivery(
                    conn,
                    &attempt,
                    &request,
                    &target,
                    &scope,
                    &proof.record,
                    &notification_job,
                    manifest,
                    snapshot,
                )?;
                Ok(if advanced {
                    "advance"
                } else if arrived {
                    "arrival"
                } else {
                    "unchanged"
                }
                .into())
            })
        })
        .await;
    if let Ok(stage) = &result {
        if stage == "arrival" || stage == "advance" {
            crate::diagnostics::log_backend(
                "info",
                &format!("[whatsapp] RAW correlation stage={stage} class=matched"),
            );
        }
        if stage == "unmatched" {
            crate::diagnostics::log_backend(
                "info",
                "[whatsapp] RAW correlation class=unmatched_request_id",
            );
        }
    }
    result.map(|stage| stage == "arrival" || stage == "advance")
}
