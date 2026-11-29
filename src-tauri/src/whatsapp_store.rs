use crate::owl::{DbExecutor, Object, Triple};
use async_trait::async_trait;
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use std::time::Instant;
use uuid::Uuid;
use whatsapp_rust::download::Downloadable;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::wacore::store::error::Result as WaResult;
use whatsapp_rust::wacore::store::traits::{
    self, AppStateSyncKey, AppSyncStore, DeviceStore, LidPnMappingEntry, MsgSecretEntry,
    MsgSecretStore, PendingInboundKey, PendingInboundRow, ProtocolStore, SignalStore, TcTokenEntry,
};
use whatsapp_rust::waproto::buffa::Message as _;

const ORIGIN: &str = "whatsapp_local_store";
const PREDICATE: &str = "foundation:whatsappStoragePayload";
const STORE_CLASS: &str = "foundation:WhatsAppStorageRecord";

#[derive(Debug, Clone)]
pub struct IncomingWhatsAppConversation {
    pub key: String,
    pub name: Option<String>,
    pub history_end_type: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct WhatsAppProfileTarget {
    pub iri: String,
    pub source_identity: String,
    pub display_name: String,
    pub needs_image: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsAppHistoryRecoveryPoint {
    pub conversation_key: String,
    pub conversation_name: String,
    pub latest_message_timestamp: i64,
    pub oldest_message_id: String,
    pub oldest_message_from_me: bool,
    pub oldest_message_timestamp_ms: i64,
    pub checkpoint_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhatsAppRecoveryCheckpointState { BootstrapPending, Pending, Confirmed }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsAppRecoveryCheckpoint {
    pub message_id: String,
    pub timestamp_ms: i64,
    pub from_me: bool,
    pub state: WhatsAppRecoveryCheckpointState,
}

const RECOVERY_CHECKPOINT_PROPERTIES: [&str; 4] = [
    "foundation:whatsappRecoveryAnchorMessageId",
    "foundation:whatsappRecoveryAnchorTimestampMs",
    "foundation:whatsappRecoveryAnchorFromMe",
    "foundation:whatsappRecoveryCheckpointState",
];

fn read_recovery_checkpoint(conn: &crate::owl::Connection, conversation_iri: &str) -> Result<Option<WhatsAppRecoveryCheckpoint>, String> {
    let mut values = Vec::with_capacity(4);
    for predicate in RECOVERY_CHECKPOINT_PROPERTIES {
        let triples = crate::owl::query_by_entity_predicate(conn, conversation_iri, predicate)
            .map_err(|e| e.to_string())?.triples;
        if triples.len() > 1 { return Err("Checkpoint contains multiple values".into()); }
        values.push(triples.into_iter().next().map(|t| t.object));
    }
    if values.iter().all(Option::is_none) { return Ok(None); }
    let [Some(Object::Literal { value: id, datatype: Some(id_type), .. }), Some(Object::Integer(timestamp_ms)), Some(Object::Boolean(from_me)), Some(Object::Literal { value: state, datatype: Some(state_type), .. })] = values.as_slice() else {
        return Err("Checkpoint is incomplete or has invalid types".into());
    };
    if id_type != "xsd:string" || state_type != "xsd:string" || id.is_empty() || *timestamp_ms <= 0 {
        return Err("Checkpoint has invalid values".into());
    }
    let state = match state.as_str() { "bootstrap_pending" => WhatsAppRecoveryCheckpointState::BootstrapPending, "pending" => WhatsAppRecoveryCheckpointState::Pending, "confirmed" => WhatsAppRecoveryCheckpointState::Confirmed, _ => return Err("Checkpoint has invalid state".into()) };
    Ok(Some(WhatsAppRecoveryCheckpoint { message_id: id.clone(), timestamp_ms: *timestamp_ms, from_me: *from_me, state }))
}

pub async fn update_recovery_checkpoint(executor: &DbExecutor, conversation_key: String, expected: WhatsAppRecoveryCheckpoint, next: WhatsAppRecoveryCheckpoint) -> Result<(), String> {
    if next.message_id.is_empty() || next.timestamp_ms <= 0 {
        return Err("Checkpoint has invalid values".into());
    }
    if next.state == WhatsAppRecoveryCheckpointState::Pending && (expected.message_id != next.message_id || expected.timestamp_ms != next.timestamp_ms || expected.from_me != next.from_me || expected.state != WhatsAppRecoveryCheckpointState::Confirmed) {
        return Err("Pending checkpoint must preserve the requested anchor".into());
    }
    if next.state == WhatsAppRecoveryCheckpointState::BootstrapPending || (next.state == WhatsAppRecoveryCheckpointState::Confirmed && (expected.state != WhatsAppRecoveryCheckpointState::Pending || next.timestamp_ms > expected.timestamp_ms || (next.timestamp_ms == expected.timestamp_ms && next.message_id == expected.message_id))) {
        return Err("Confirmed checkpoint must advance from a pending anchor".into());
    }
    executor.write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
        crate::owl::with_transaction(conn, |conn| {
            let iri = stable_iri("WhatsAppConversation", &conversation_key);
            if read_recovery_checkpoint(conn, &iri)? != Some(expected) { return Err("Checkpoint changed or is not verified".into()); }
            let individual = crate::owl::Individual::new(iri);
            let values = [
                Object::Literal { value: next.message_id.clone(), datatype: Some("xsd:string".into()), language: None },
                Object::Integer(next.timestamp_ms), Object::Boolean(next.from_me),
                Object::Literal { value: match next.state { WhatsAppRecoveryCheckpointState::BootstrapPending => "bootstrap_pending", WhatsAppRecoveryCheckpointState::Pending => "pending", WhatsAppRecoveryCheckpointState::Confirmed => "confirmed" }.into(), datatype: Some("xsd:string".into()), language: None },
            ];
            for (property, value) in RECOVERY_CHECKPOINT_PROPERTIES.into_iter().zip(values) {
                individual.add_property(conn, property, vec![value], ORIGIN).map_err(|e| e.to_string())?;
            }
            Ok(String::new())
        })
    }).await.map(|_| ())
}

pub async fn begin_bootstrap_checkpoint(executor: &DbExecutor, conversation_key: String, checkpoint: WhatsAppRecoveryCheckpoint) -> Result<bool, String> {
    if checkpoint.state != WhatsAppRecoveryCheckpointState::BootstrapPending || checkpoint.message_id.is_empty() || checkpoint.timestamp_ms <= 0 { return Err("Invalid bootstrap anchor".into()); }
    let created = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let created_for_write = created.clone();
    executor.write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
        crate::owl::with_transaction(conn, |conn| {
            let iri = stable_iri("WhatsAppConversation", &conversation_key);
            if read_recovery_checkpoint(conn, &iri)?.is_some() { return Ok(String::new()); }
            let individual = crate::owl::Individual::new(iri);
            let values = [Object::Literal { value: checkpoint.message_id.clone(), datatype: Some("xsd:string".into()), language: None }, Object::Integer(checkpoint.timestamp_ms), Object::Boolean(checkpoint.from_me), Object::Literal { value: "bootstrap_pending".into(), datatype: Some("xsd:string".into()), language: None }];
            for (property, value) in RECOVERY_CHECKPOINT_PROPERTIES.into_iter().zip(values) { individual.add_property(conn, property, vec![value], ORIGIN).map_err(|e| e.to_string())?; }
            created_for_write.store(true, std::sync::atomic::Ordering::Release);
            Ok(String::new())
        })
    }).await?;
    Ok(created.load(std::sync::atomic::Ordering::Acquire))
}

pub async fn confirm_bootstrap_checkpoint(executor: &DbExecutor, conversation_key: String, expected: WhatsAppRecoveryCheckpoint) -> Result<(), String> {
    if expected.state != WhatsAppRecoveryCheckpointState::BootstrapPending { return Err("Invalid bootstrap state".into()); }
    executor.write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
        crate::owl::with_transaction(conn, |conn| {
            let iri = stable_iri("WhatsAppConversation", &conversation_key);
            if read_recovery_checkpoint(conn, &iri)? != Some(expected) { return Err("Bootstrap checkpoint changed".into()); }
            crate::owl::Individual::new(iri).add_property(conn, RECOVERY_CHECKPOINT_PROPERTIES[3], vec![Object::Literal { value: "confirmed".into(), datatype: Some("xsd:string".into()), language: None }], ORIGIN).map_err(|e| e.to_string())?;
            Ok(String::new())
        })
    }).await.map(|_| ())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WhatsAppHistoryCoverageSummary {
    pub discovered: usize,
    pub exhausted: usize,
    pub no_access: usize,
    pub pending_with_anchor: usize,
    pub pending_without_anchor: usize,
    pub bootstrap_inconclusive: usize,
}

impl WhatsAppHistoryCoverageSummary {
    pub fn is_complete(self) -> bool {
        self.discovered > 0
            && self.exhausted == self.discovered
            && self.no_access == 0
            && self.pending_with_anchor == 0
            && self.pending_without_anchor == 0
    }

    pub fn is_terminal_with_gaps(self) -> bool {
        self.pending_with_anchor == 0 && self.pending_without_anchor == 0 && self.no_access > 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsAppReimportPoint {
    pub conversation_key: String,
    pub target_message_iri: String,
    pub content_pending: bool,
    pub media_pending: bool,
    pub anchor_message_id: Option<String>,
    pub anchor_from_me: Option<bool>,
    pub anchor_timestamp_ms: Option<i64>,
}

pub async fn load_whatsapp_message_for_media_retry(
    executor: &DbExecutor,
    message_iri: String,
) -> Result<Option<IncomingWhatsAppMessage>, String> {
    let stored = executor
        .read(move |conn| {
            let raw_payload_iri = crate::owl::get_iri_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageRawPayload",
            )
            .map_err(|error| error.to_string())?;
            let Some(raw_payload_iri) = raw_payload_iri else {
                return Ok(None);
            };
            let raw_path =
                crate::owl::get_literal_property(conn, &raw_payload_iri, "foundation:filePath")
                    .map_err(|error| error.to_string())?;
            let Some(raw_path) = raw_path else {
                return Ok(None);
            };
            let conversation_iri = crate::owl::get_iri_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageConversation",
            )
            .map_err(|error| error.to_string())?;
            let Some(conversation_iri) = conversation_iri else {
                return Ok(None);
            };
            let conversation_key = crate::owl::get_literal_property(
                conn,
                &conversation_iri,
                "foundation:whatsappConversationKey",
            )
            .map_err(|error| error.to_string())?;
            let message_key = crate::owl::get_literal_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageKey",
            )
            .map_err(|error| error.to_string())?;
            let Some(conversation_key) = conversation_key else {
                return Ok(None);
            };
            let Some(message_key) = message_key else {
                return Ok(None);
            };
            let sender_identity = message_key
                .split('|')
                .nth(1)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let Some(sender_identity) = sender_identity else {
                return Ok(None);
            };
            let Some((_, sender_is_self)) = parse_history_message_key(&message_key) else {
                return Ok(None);
            };
            let sender_iri = crate::owl::get_iri_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageSender",
            )
            .map_err(|error| error.to_string())?;
            let sender_name = match sender_iri {
                Some(sender_iri) => {
                    crate::owl::get_literal_property(conn, &sender_iri, "rdfs:label")
                        .map_err(|error| error.to_string())?
                }
                None => None,
            };
            let timestamp = crate::owl::get_literal_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageTimestamp",
            )
            .map_err(|error| error.to_string())?;
            let Some(timestamp_seconds) = timestamp
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.timestamp())
            else {
                return Ok(None);
            };
            let is_group = conversation_key.ends_with("@g.us");
            Ok(Some((
                crate::paths::resolve_path(&raw_path),
                IncomingWhatsAppMessage {
                    conversation_name: crate::owl::get_literal_property(
                        conn,
                        &conversation_iri,
                        "rdfs:label",
                    )
                    .map_err(|error| error.to_string())?,
                    conversation_key: conversation_key.clone(),
                    message_key: message_key.clone(),
                    sender: sender_identity.clone(),
                    sender_identity: sender_identity.clone(),
                    sender_name,
                    sender_is_self,
                    recipient_identity: if is_group || sender_is_self {
                        conversation_key.clone()
                    } else {
                        "self".into()
                    },
                    recipient_name: None,
                    recipient_is_self: !is_group && !sender_is_self,
                    recipient_is_conversation: is_group,
                    content: crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageContent",
                    )
                    .map_err(|error| error.to_string())?
                    .unwrap_or_default(),
                    payload_type: crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessagePayloadType",
                    )
                    .map_err(|error| error.to_string())?
                    .unwrap_or_else(|| "legacy_unknown".into()),
                    extraction_status: crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageExtractionStatus",
                    )
                    .map_err(|error| error.to_string())?
                    .unwrap_or_else(|| "pending_extraction".into()),
                    raw_payload: None,
                    timestamp_seconds,
                    media_type: crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageMediaType",
                    )
                    .map_err(|error| error.to_string())?,
                    media: None,
                    origin: if crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageOrigin",
                    )
                    .map_err(|error| error.to_string())?
                    .as_deref()
                        == Some("history")
                    {
                        "history"
                    } else {
                        "live"
                    },
                },
            )))
        })
        .await?;
    let Some((raw_path, mut message)) = stored else {
        return Ok(None);
    };
    let raw_payload = match tokio::fs::read(raw_path).await {
        Ok(raw_payload) => raw_payload,
        Err(_) => return Ok(None),
    };
    message.raw_payload = Some(raw_payload);
    Ok(Some(message))
}

pub async fn load_whatsapp_status_for_media_retry(
    executor: &DbExecutor,
    status_iri: String,
) -> Result<Option<IncomingWhatsAppStatus>, String> {
    let stored = executor
        .read(move |conn| {
            let raw_iri = crate::owl::get_iri_property(
                conn,
                &status_iri,
                "foundation:whatsappStatusRawPayload",
            )
            .map_err(|error| error.to_string())?;
            let Some(raw_iri) = raw_iri else {
                return Ok(None);
            };
            let raw_path = crate::owl::get_literal_property(conn, &raw_iri, "foundation:filePath")
                .map_err(|error| error.to_string())?;
            let Some(raw_path) = raw_path else {
                return Ok(None);
            };
            let Some(status_key) =
                crate::owl::get_literal_property(conn, &status_iri, "foundation:whatsappStatusKey")
                    .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            let author_identity = status_key
                .split('|')
                .nth(1)
                .filter(|value| !value.is_empty())
                .unwrap_or("unidentified")
                .to_string();
            let author_iri =
                crate::owl::get_iri_property(conn, &status_iri, "foundation:whatsappStatusAuthor")
                    .map_err(|error| error.to_string())?;
            let author_name = match author_iri {
                Some(iri) => crate::owl::get_literal_property(conn, &iri, "rdfs:label")
                    .map_err(|error| error.to_string())?,
                None => None,
            };
            let published_at = crate::owl::get_literal_property(
                conn,
                &status_iri,
                "foundation:whatsappStatusPublishedAt",
            )
            .map_err(|error| error.to_string())?;
            let timestamp_seconds = published_at
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.timestamp())
                .unwrap_or_default();
            Ok(Some((
                crate::paths::resolve_path(&raw_path),
                IncomingWhatsAppStatus {
                    status_key,
                    author_identity: author_identity.clone(),
                    author_name,
                    author_is_self: author_identity == "self",
                    content: crate::owl::get_literal_property(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusContent",
                    )
                    .map_err(|error| error.to_string())?
                    .unwrap_or_default(),
                    payload_type: crate::owl::get_literal_property(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusPayloadType",
                    )
                    .map_err(|error| error.to_string())?
                    .unwrap_or_default(),
                    raw_payload: None,
                    timestamp_seconds,
                    media_type: crate::owl::get_literal_property(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusMediaType",
                    )
                    .map_err(|error| error.to_string())?,
                    media: None,
                },
            )))
        })
        .await?;
    let Some((raw_path, mut status)) = stored else {
        return Ok(None);
    };
    let Ok(raw_payload) = tokio::fs::read(raw_path).await else {
        return Ok(None);
    };
    status.raw_payload = Some(raw_payload);
    Ok(Some(status))
}

pub async fn whatsapp_reimport_points(
    executor: &DbExecutor,
    excluded_targets: std::collections::HashSet<String>,
    preferred_target: Option<String>,
) -> Result<Vec<WhatsAppReimportPoint>, String> {
    executor
        .read(move |conn| {
            let conversation_keys =
                crate::owl::query_by_predicate(conn, "foundation:whatsappConversationKey")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple.object.as_literal().map(|key| (triple.subject, key))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let message_keys =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageKey")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple.object.as_literal().map(|key| (triple.subject, key))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let message_timestamps =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageTimestamp")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        let value = triple.object.as_literal()?;
                        let timestamp = chrono::DateTime::parse_from_rfc3339(&value)
                            .ok()?
                            .timestamp_millis();
                        Some((triple.subject, timestamp))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let extraction_states =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageExtractionStatus")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_literal()
                            .map(|status| (triple.subject, status))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let media_states =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageMediaStatus")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_literal()
                            .map(|status| (triple.subject, status))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let media_retry_after =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageMediaRetryAfter")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_literal()
                            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                            .map(|date| (triple.subject, date.timestamp_millis()))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let now_ms = chrono::Utc::now().timestamp_millis();
            let mut by_conversation =
                std::collections::HashMap::<String, Vec<(String, i64, String, bool, bool)>>::new();
            let conversations =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageConversation")
                    .map_err(|error| error.to_string())?
                    .triples;
            for relation in conversations {
                let Some(conversation_iri) = relation.object.as_iri() else {
                    continue;
                };
                let Some(conversation_key) = conversation_keys.get(conversation_iri) else {
                    continue;
                };
                if excluded_targets.contains(&relation.subject) {
                    continue;
                }
                let Some(message_key) = message_keys.get(&relation.subject) else {
                    continue;
                };
                let Some((message_id, from_me)) = parse_history_message_key(message_key) else {
                    continue;
                };
                let timestamp_ms = message_timestamps
                    .get(&relation.subject)
                    .copied()
                    .unwrap_or_default();
                let extraction_pending = extraction_states
                    .get(&relation.subject)
                    .is_some_and(|status| status == "reimport_pending");
                let media_status = media_states.get(&relation.subject).map(String::as_str);
                let media_retry = matches!(
                    media_status,
                    Some("pending_download" | "retry_pending_page_fetch")
                ) || (media_status
                    .is_some_and(|status| status.starts_with("retry_pending"))
                    && media_retry_after
                        .get(&relation.subject)
                        .is_none_or(|retry_after| *retry_after <= now_ms));
                by_conversation
                    .entry(conversation_key.clone())
                    .or_default()
                    .push((
                        relation.subject,
                        timestamp_ms,
                        message_id,
                        from_me,
                        extraction_pending || media_retry,
                    ));
            }

            let mut points = Vec::new();
            for (conversation_key, mut messages) in by_conversation {
                messages.sort_by_key(|(_, timestamp, _, _, _)| *timestamp);
                let incomplete = if let Some(preferred_target) = preferred_target.as_deref() {
                    messages
                        .iter()
                        .enumerate()
                        .find(|(_, (iri, _, _, _, pending))| {
                            iri == preferred_target && *pending && !excluded_targets.contains(iri)
                        })
                } else {
                    messages
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, (iri, _, _, _, pending))| {
                            *pending && !excluded_targets.contains(iri)
                        })
                };
                let Some((target_index, target)) = incomplete else {
                    continue;
                };
                let Some(anchor) = messages.iter().skip(target_index + 1).next() else {
                    points.push(WhatsAppReimportPoint {
                        conversation_key,
                        target_message_iri: target.0.clone(),
                        content_pending: extraction_states
                            .get(&target.0)
                            .is_some_and(|status| status == "reimport_pending"),
                        media_pending: media_states.get(&target.0).is_some_and(|status| {
                            status == "pending_download"
                                || status == "retry_pending_page_fetch"
                                || (status.starts_with("retry_pending")
                                    && media_retry_after
                                        .get(&target.0)
                                        .is_none_or(|retry_after| *retry_after <= now_ms))
                        }),
                        anchor_message_id: None,
                        anchor_from_me: None,
                        anchor_timestamp_ms: None,
                    });
                    continue;
                };
                points.push(WhatsAppReimportPoint {
                    conversation_key,
                    target_message_iri: target.0.clone(),
                    content_pending: extraction_states
                        .get(&target.0)
                        .is_some_and(|status| status == "reimport_pending"),
                    media_pending: media_states.get(&target.0).is_some_and(|status| {
                        status == "pending_download"
                            || status == "retry_pending_page_fetch"
                            || (status.starts_with("retry_pending")
                                && media_retry_after
                                    .get(&target.0)
                                    .is_none_or(|retry_after| *retry_after <= now_ms))
                    }),
                    anchor_message_id: Some(anchor.2.clone()),
                    anchor_from_me: Some(anchor.3),
                    anchor_timestamp_ms: Some(anchor.1),
                });
            }
            points.sort_by(|a, b| a.conversation_key.cmp(&b.conversation_key));
            Ok(points)
        })
        .await
}

pub async fn whatsapp_next_media_retry_delay(
    executor: &DbExecutor,
) -> Result<Option<std::time::Duration>, String> {
    executor
        .read(|conn| {
            let status_rows =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageMediaStatus")
                    .map_err(|error| error.to_string())?
                    .triples;
            let mut statuses = std::collections::HashSet::new();
            let mut immediate = false;
            for triple in status_rows {
                let Some(status) = triple.object.as_literal() else {
                    continue;
                };
                if status == "pending_download" || status == "retry_pending_page_fetch" {
                    immediate = true;
                    statuses.insert(triple.subject);
                } else if status.starts_with("retry_pending") {
                    statuses.insert(triple.subject);
                }
            }
            let status_media =
                crate::owl::query_by_predicate(conn, "foundation:whatsappStatusMediaStatus")
                    .map_err(|error| error.to_string())?
                    .triples;
            for triple in status_media {
                if let Some(state) = triple.object.as_literal() {
                    if matches!(state.as_str(), "pending" | "retry_pending_page_fetch") {
                        immediate = true;
                        statuses.insert(triple.subject);
                    } else if state.starts_with("retry_pending") {
                        statuses.insert(triple.subject);
                    }
                }
            }
            if immediate {
                return Ok(Some(std::time::Duration::ZERO));
            }
            if statuses.is_empty() {
                return Ok(None);
            }
            let retry_after =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageMediaRetryAfter")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter(|triple| statuses.contains(&triple.subject))
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_literal()
                            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                            .map(|date| date.timestamp_millis())
                    })
                    .chain(
                        crate::owl::query_by_predicate(
                            conn,
                            "foundation:whatsappStatusMediaRetryAfter",
                        )
                        .map_err(|error| error.to_string())?
                        .triples
                        .into_iter()
                        .filter(|triple| statuses.contains(&triple.subject))
                        .filter_map(|triple| {
                            triple
                                .object
                                .as_literal()
                                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                                .map(|date| date.timestamp_millis())
                        }),
                    )
                    .min();
            let Some(retry_after) = retry_after else {
                return Ok(Some(std::time::Duration::ZERO));
            };
            let remaining_ms = retry_after.saturating_sub(chrono::Utc::now().timestamp_millis());
            Ok(Some(std::time::Duration::from_millis(
                remaining_ms.max(0) as u64
            )))
        })
        .await
}

pub async fn pending_whatsapp_status_media_retries(
    executor: &DbExecutor,
) -> Result<Vec<String>, String> {
    executor
        .read(|conn| {
            let states =
                crate::owl::query_by_predicate(conn, "foundation:whatsappStatusMediaStatus")
                    .map_err(|error| error.to_string())?
                    .triples;
            let retry_after =
                crate::owl::query_by_predicate(conn, "foundation:whatsappStatusMediaRetryAfter")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_literal()
                            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                            .map(|date| (triple.subject, date.timestamp_millis()))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let now = chrono::Utc::now().timestamp_millis();
            Ok(states
                .into_iter()
                .filter_map(|triple| {
                    let state = triple.object.as_literal()?;
                    ((state == "pending" || state == "retry_pending_page_fetch")
                        || (state.starts_with("retry_pending")
                            && retry_after
                                .get(&triple.subject)
                                .is_none_or(|after| *after <= now)))
                    .then_some(triple.subject)
                })
                .collect())
        })
        .await
}

pub async fn claim_whatsapp_status_media_download(
    executor: &DbExecutor,
    status_iri: String,
) -> Result<bool, String> {
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let state = crate::owl::get_literal_property(
                    conn,
                    &status_iri,
                    "foundation:whatsappStatusMediaStatus",
                )
                .map_err(|error| error.to_string())?;
                let retry_after = crate::owl::get_literal_property(
                    conn,
                    &status_iri,
                    "foundation:whatsappStatusMediaRetryAfter",
                )
                .map_err(|error| error.to_string())?
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|date| date.timestamp_millis());
                let due = retry_after.is_none_or(|at| at <= chrono::Utc::now().timestamp_millis());
                if !matches!(
                    state.as_deref(),
                    Some("pending" | "retry_pending_page_fetch")
                ) && !state
                    .as_deref()
                    .is_some_and(|value| value.starts_with("retry_pending") && due)
                {
                    return Ok("false".to_string());
                }
                let entity = crate::owl::Individual::new(&status_iri);
                entity
                    .add_property(
                        conn,
                        "foundation:whatsappStatusMediaStatus",
                        vec![Object::Literal {
                            value: "media_attempting".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_status_media",
                    )
                    .map_err(|error| error.to_string())?;
                let attempts = crate::owl::get_literal_property(
                    conn,
                    &status_iri,
                    "foundation:whatsappStatusMediaRetryAttempts",
                )
                .map_err(|error| error.to_string())?
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or_default()
                .saturating_add(1);
                entity
                    .add_property(
                        conn,
                        "foundation:whatsappStatusMediaRetryAttempts",
                        vec![Object::Literal {
                            value: attempts.to_string(),
                            datatype: Some("xsd:integer".into()),
                            language: None,
                        }],
                        "whatsapp_status_media",
                    )
                    .map_err(|error| error.to_string())?;
                Ok("true".into())
            })
        })
        .await
        .map(|value| value == "true")
}

pub async fn set_whatsapp_status_media_status(
    executor: &DbExecutor,
    status_iri: String,
    state: &'static str,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let entity = crate::owl::Individual::new(&status_iri);
                entity
                    .add_property(
                        conn,
                        "foundation:whatsappStatusMediaStatus",
                        vec![Object::Literal {
                            value: state.into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_status_media",
                    )
                    .map_err(|error| error.to_string())?;
                if state.starts_with("retry_pending") {
                    let attempts = crate::owl::get_literal_property(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusMediaRetryAttempts",
                    )
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or_default();
                    let retry_after = chrono::Utc::now() + media_retry_backoff(attempts);
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappStatusMediaRetryAfter",
                            vec![Object::DateTime(retry_after.to_rfc3339())],
                            "whatsapp_status_media",
                        )
                        .map_err(|error| error.to_string())?;
                }
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

pub async fn whatsapp_history_recovery_points(
    executor: &DbExecutor,
) -> Result<Vec<WhatsAppHistoryRecoveryPoint>, String> {
    executor
        .read(|conn| {
            let conversation_keys =
                crate::owl::query_by_predicate(conn, "foundation:whatsappConversationKey")
                    .map_err(|error| error.to_string())?
                    .triples;
            let conversation_key_by_iri = conversation_keys
                .into_iter()
                .filter_map(|triple| triple.object.as_literal().map(|key| (triple.subject, key)))
                .collect::<std::collections::HashMap<_, _>>();
            let conversation_name_by_iri = crate::owl::query_by_predicate(conn, "rdfs:label")
                .map_err(|error| error.to_string())?
                .triples
                .into_iter()
                .filter_map(|triple| {
                    triple
                        .object
                        .as_literal()
                        .map(|name| (triple.subject, name.trim().to_string()))
                })
                .filter(|(_, name)| !name.is_empty())
                .collect::<std::collections::HashMap<_, _>>();
            let message_conversations =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageConversation")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_iri()
                            .map(|conversation_iri| (triple.subject, conversation_iri.to_string()))
                    })
                    .collect::<Vec<_>>();
            let message_timestamps =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageTimestamp")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        let timestamp_ms = triple
                            .object
                            .as_literal()
                            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                            .map(|value| value.timestamp_millis())?;
                        Some((triple.subject, timestamp_ms))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let message_keys =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageKey")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple.object.as_literal().map(|key| (triple.subject, key))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let coverage_states =
                crate::owl::query_by_predicate(conn, "foundation:whatsappHistoryCoverageState")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_literal()
                            .map(|state| (triple.subject, state))
                    })
                    .collect::<std::collections::HashMap<_, _>>();

            let mut points = Vec::new();
            let mut by_conversation =
                std::collections::HashMap::<String, (i64, Option<(i64, String, bool)>)>::new();
            for (message_iri, conversation_iri) in message_conversations {
                let (Some(timestamp_ms), Some(message_key)) = (
                    message_timestamps.get(&message_iri).copied(),
                    message_keys.get(&message_iri),
                ) else {
                    continue;
                };
                let Some((message_id, from_me)) = parse_history_message_key(message_key) else {
                    continue;
                };
                let current = by_conversation
                    .entry(conversation_iri)
                    .or_insert((i64::MIN, None));
                current.0 = current.0.max(timestamp_ms / 1000);
                if current
                    .1
                    .as_ref()
                    .is_none_or(|(oldest_timestamp, _, _)| timestamp_ms < *oldest_timestamp)
                {
                    current.1 = Some((timestamp_ms, message_id, from_me));
                }
            }
            for (conversation_iri, (latest_message_timestamp, oldest)) in by_conversation {
                let checkpoint = match read_recovery_checkpoint(conn, &conversation_iri) {
                    Ok(Some(checkpoint)) if checkpoint.state != WhatsAppRecoveryCheckpointState::BootstrapPending => checkpoint,
                    Ok(_) => continue,
                    Err(error) => return Err(format!("Invalid recovery checkpoint: {error}")),
                };
                if checkpoint.state == WhatsAppRecoveryCheckpointState::Confirmed && coverage_states
                    .get(&conversation_iri)
                    .is_some_and(|state| matches!(state.as_str(), "exhausted" | "no_access"))
                {
                    continue;
                }
                let Some(conversation_key) = conversation_key_by_iri.get(&conversation_iri) else {
                    continue;
                };
                let _ = oldest;
                points.push(WhatsAppHistoryRecoveryPoint {
                    conversation_key: conversation_key.clone(),
                    conversation_name: whatsapp_recovery_conversation_name(
                        conversation_key,
                        conversation_name_by_iri
                            .get(&conversation_iri)
                            .map(String::as_str),
                    ),
                    latest_message_timestamp,
                    oldest_message_id: checkpoint.message_id,
                    oldest_message_from_me: checkpoint.from_me,
                    oldest_message_timestamp_ms: checkpoint.timestamp_ms,
                    checkpoint_pending: checkpoint.state == WhatsAppRecoveryCheckpointState::Pending,
                });
            }
            points.sort_by(|left, right| {
                right
                    .latest_message_timestamp
                    .cmp(&left.latest_message_timestamp)
                    .then_with(|| left.conversation_key.cmp(&right.conversation_key))
            });
            Ok(points)
        })
        .await
}

pub async fn whatsapp_history_coverage_summary(
    executor: &DbExecutor,
) -> Result<WhatsAppHistoryCoverageSummary, String> {
    executor
        .read(|conn| {
            let conversations =
                crate::owl::Class::get_instances(conn, "foundation:WhatsAppConversation")
                    .map_err(|error| error.to_string())?;
            let state_by_conversation =
                crate::owl::query_by_predicate(conn, "foundation:whatsappHistoryCoverageState")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_literal()
                            .map(|state| (triple.subject, state))
                    })
                    .collect::<std::collections::HashMap<_, _>>();
            let conversations_with_messages =
                crate::owl::query_by_predicate(conn, "foundation:whatsappMessageConversation")
                    .map_err(|error| error.to_string())?
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        triple
                            .object
                            .as_iri()
                            .map(|conversation| conversation.to_string())
                    })
                    .collect::<std::collections::HashSet<_>>();

            let mut summary = WhatsAppHistoryCoverageSummary {
                discovered: conversations.len(),
                ..WhatsAppHistoryCoverageSummary::default()
            };
            for conversation in conversations {
                let checkpoint = read_recovery_checkpoint(conn, &conversation).map_err(|error| format!("Invalid recovery checkpoint: {error}"))?;
                if matches!(checkpoint, Some(WhatsAppRecoveryCheckpoint { state: WhatsAppRecoveryCheckpointState::BootstrapPending, .. })) { summary.bootstrap_inconclusive += 1; }
                if !matches!(checkpoint, Some(WhatsAppRecoveryCheckpoint { state: WhatsAppRecoveryCheckpointState::Confirmed, .. })) {
                    summary.pending_without_anchor += 1;
                    continue;
                }
                match state_by_conversation.get(&conversation).map(String::as_str) {
                    Some("exhausted") => summary.exhausted += 1,
                    Some("no_access") => summary.no_access += 1,
                    _ if conversations_with_messages.contains(&conversation) => {
                        summary.pending_with_anchor += 1;
                    }
                    _ => summary.pending_without_anchor += 1,
                }
            }
            Ok(summary)
        })
        .await
}

pub async fn whatsapp_history_message_count(executor: &DbExecutor) -> Result<usize, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let read_started = Instant::now();
    let result = executor
        .read(move |conn| {
            let closure_started = Instant::now();
            let executor_wait_us = read_started.elapsed().as_micros();
            let query_started = Instant::now();
            let count_result = crate::owl::Individual::count_by_class_and_properties(
                conn,
                "foundation:WhatsAppMessage",
                &[("foundation:whatsappMessageOrigin", "history")],
            );
            let query_us = query_started.elapsed().as_micros();
            let count = match count_result {
                Ok(count) => count,
                Err(error) => {
                    crate::diagnostics::log_backend(
                        "warn",
                        &format!(
                            "[WHATSAPP_HUB] history_message_count request_id={} executor_wait_us={} count_by_class_and_properties_us={} closure_us={} outcome=error",
                            request_id_for_read,
                            executor_wait_us,
                            query_us,
                            closure_started.elapsed().as_micros()
                        ),
                    );
                    return Err(error.to_string());
                }
            };
            let closure_us = closure_started.elapsed().as_micros();
            crate::diagnostics::log_backend(
                "info",
                &format!(
                    "[WHATSAPP_HUB] history_message_count request_id={} executor_wait_us={} count_by_class_and_properties_us={} closure_us={} result_rows={}",
                    request_id_for_read,
                    executor_wait_us,
                    query_us,
                    closure_us,
                    count
                ),
            );
            Ok(count)
        })
        .await;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] history_message_count request_id={} total_command_us={} outcome={}",
            request_id,
            command_started.elapsed().as_micros(),
            if result.is_ok() { "ok" } else { "error" }
        ),
    );
    result
}

pub(crate) fn parse_history_message_key(message_key: &str) -> Option<(String, bool)> {
    let (message_id, remainder) = message_key.split_once('|')?;
    let from_me = remainder.rsplit('|').next()?;
    if message_id.is_empty() || !matches!(from_me, "true" | "false") {
        return None;
    }
    Some((message_id.to_string(), from_me == "true"))
}

fn whatsapp_recovery_conversation_name(conversation_key: &str, label: Option<&str>) -> String {
    if let Some(label) = label.map(str::trim).filter(|label| {
        !label.is_empty()
            && !label.contains("foundation:")
            && !(label.contains('@') && !label.chars().any(char::is_whitespace))
    }) {
        return label.to_string();
    }

    if conversation_key.ends_with("@g.us") {
        "Grupo do WhatsApp".into()
    } else {
        "Conversa do WhatsApp".into()
    }
}

pub(crate) fn migrate_legacy_message_payload_states(
    conn: &mut crate::owl::Connection,
) -> Result<(), String> {
    let contents = crate::owl::query_by_predicate(conn, "foundation:whatsappMessageContent")
        .map_err(|error| error.to_string())?
        .triples;
    let extraction_states =
        crate::owl::query_by_predicate(conn, "foundation:whatsappMessageExtractionStatus")
            .map_err(|error| error.to_string())?
            .triples
            .into_iter()
            .filter_map(|triple| {
                triple
                    .object
                    .as_literal()
                    .map(|status| (triple.subject, status))
            })
            .collect::<std::collections::HashMap<_, _>>();
    let payload_types =
        crate::owl::query_by_predicate(conn, "foundation:whatsappMessagePayloadType")
            .map_err(|error| error.to_string())?
            .triples
            .into_iter()
            .filter_map(|triple| {
                triple
                    .object
                    .as_literal()
                    .map(|kind| (triple.subject, kind))
            })
            .collect::<std::collections::HashMap<_, _>>();

    for triple in contents {
        let Some(content) = triple.object.as_literal() else {
            continue;
        };
        if !content.starts_with("[Conteúdo WhatsApp") {
            continue;
        }
        let message = crate::owl::Individual::new(&triple.subject);
        if !payload_types.contains_key(&triple.subject) {
            message
                .add_property(
                    conn,
                    "foundation:whatsappMessagePayloadType",
                    vec![Object::Literal {
                        value: "legacy_unknown".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        if extraction_states.get(&triple.subject).map(String::as_str) != Some("reimport_pending") {
            message
                .add_property(
                    conn,
                    "foundation:whatsappMessageExtractionStatus",
                    vec![Object::Literal {
                        value: "reimport_pending".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        crate::owl::retract_raw_triples(conn, &[triple], ORIGIN)
            .map_err(|error| error.to_string())?;
        let sender_label = crate::owl::get_literal_property(conn, &message.iri, "rdfs:label")
            .map_err(|error| error.to_string())?
            .and_then(|label| {
                label
                    .split_once(':')
                    .map(|(sender, _)| sender.trim().to_string())
            })
            .filter(|sender| !sender.is_empty());
        let label = sender_label
            .map(|sender| format!("Mensagem de {sender}"))
            .unwrap_or_else(|| "Mensagem do WhatsApp".to_string());
        message
            .add_property(
                conn,
                "rdfs:label",
                vec![Object::Literal {
                    value: label,
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub(crate) fn migrate_interrupted_media_attempts(
    conn: &mut crate::owl::Connection,
) -> Result<usize, String> {
    let mut interrupted =
        crate::owl::query_by_predicate(conn, "foundation:whatsappMessageMediaStatus")
            .map_err(|error| error.to_string())?
            .triples
            .into_iter()
            .filter(|triple| triple.object.as_literal().as_deref() == Some("media_attempting"))
            .map(|triple| {
                (
                    triple.subject,
                    "foundation:whatsappMessageMediaStatus",
                    "foundation:whatsappMessageMediaRetryAttempts",
                    "foundation:whatsappMessageMediaRetryAfter",
                )
            })
            .collect::<Vec<_>>();
    interrupted.extend(
        crate::owl::query_by_predicate(conn, "foundation:whatsappStatusMediaStatus")
            .map_err(|error| error.to_string())?
            .triples
            .into_iter()
            .filter(|triple| triple.object.as_literal().as_deref() == Some("media_attempting"))
            .map(|triple| {
                (
                    triple.subject,
                    "foundation:whatsappStatusMediaStatus",
                    "foundation:whatsappStatusMediaRetryAttempts",
                    "foundation:whatsappStatusMediaRetryAfter",
                )
            }),
    );
    for (subject, status_property, attempts_property, retry_property) in &interrupted {
        let entity = crate::owl::Individual::new(subject);
        entity
            .add_property(
                conn,
                status_property,
                vec![Object::Literal {
                    value: "retry_pending_interrupted".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        let attempts = crate::owl::get_literal_property(conn, subject, attempts_property)
            .map_err(|error| error.to_string())?
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or_default()
            .saturating_add(1);
        entity
            .add_property(
                conn,
                attempts_property,
                vec![Object::Literal {
                    value: attempts.to_string(),
                    datatype: Some("xsd:integer".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        let retry_after = chrono::Utc::now() + media_retry_backoff(attempts);
        entity
            .add_property(
                conn,
                retry_property,
                vec![Object::DateTime(retry_after.to_rfc3339())],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(interrupted.len())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct LegacyStatusMigrationCheckpoint {
    snapshot_tx: i64,
    after: Option<(i64, String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct LegacyStatusMigrationPage {
    pub converted: usize,
    pub complete: bool,
    pub blocked_by: Option<String>,
}

/// Converts one bounded snapshot page of messages attached to the legacy
/// `status@broadcast` conversation. The caller must run this only after the
/// provider's initial history synchronization has completed.
pub(crate) fn migrate_legacy_status_page(
    conn: &mut crate::owl::Connection,
    page_size: usize,
) -> Result<LegacyStatusMigrationPage, String> {
    if page_size == 0 {
        return Err("Legacy Status migration page size must be positive".into());
    }
    let legacy_conversation =
        crate::owl::query_by_predicate(conn, "foundation:whatsappConversationKey")
            .map_err(|error| error.to_string())?
            .triples
            .into_iter()
            .find(|triple| triple.object.as_literal().as_deref() == Some("status@broadcast"))
            .map(|triple| triple.subject);
    let Some(legacy_conversation) = legacy_conversation else {
        return Ok(LegacyStatusMigrationPage {
            converted: 0,
            complete: true,
            blocked_by: None,
        });
    };

    let checkpoint = crate::owl::get_literal_property(
        conn,
        &legacy_conversation,
        "foundation:whatsappStatusMigrationCheckpoint",
    )
    .map_err(|error| error.to_string())?
    .and_then(|value| serde_json::from_str::<LegacyStatusMigrationCheckpoint>(&value).ok());
    let checkpoint = checkpoint.unwrap_or(LegacyStatusMigrationCheckpoint {
        snapshot_tx: crate::owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?,
        after: None,
    });
    let rows = crate::owl::get_all_backlinks_page(
        conn,
        &legacy_conversation,
        checkpoint.snapshot_tx,
        checkpoint.after.clone(),
        page_size.saturating_add(1),
    )?;
    let has_more = rows.len() > page_size;
    let page = rows.into_iter().take(page_size).collect::<Vec<_>>();
    let mut converted = 0usize;
    for backlink in &page {
        if backlink.predicate == "foundation:whatsappMessageConversation" {
            if crate::owl::Individual::get(conn, &backlink.subject)
                .map_err(|error| error.to_string())?
                .is_some()
            {
                migrate_legacy_status_message(conn, &backlink.subject)?;
                converted += 1;
            }
        } else if backlink.predicate == "foundation:ingestionSourceConversation" {
            crate::owl::Individual::clear_property(
                conn,
                &backlink.subject,
                "foundation:ingestionSourceConversation",
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
            crate::owl::Individual::clear_property(
                conn,
                &backlink.subject,
                "foundation:ingestionConversationKey",
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
            crate::owl::Individual::clear_property(
                conn,
                &backlink.subject,
                "foundation:ingestionConversationLabel",
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
            ensure_status_literal(
                conn,
                &backlink.subject,
                "foundation:ingestionSourceType",
                "publication_feed",
            )?;
            ensure_status_literal(
                conn,
                &backlink.subject,
                "foundation:ingestionSourceKey",
                "whatsapp:status@broadcast",
            )?;
            ensure_status_literal(
                conn,
                &backlink.subject,
                "foundation:ingestionSourceLabel",
                "Status do WhatsApp",
            )?;
        } else {
            return Ok(LegacyStatusMigrationPage {
                converted,
                complete: false,
                blocked_by: Some(format!("{} via {}", backlink.subject, backlink.predicate)),
            });
        }
    }

    if has_more {
        let last = page.last().expect("non-empty page when has_more");
        let next_checkpoint = LegacyStatusMigrationCheckpoint {
            snapshot_tx: checkpoint.snapshot_tx,
            after: Some((last.last_tx, last.subject.clone(), last.predicate.clone())),
        };
        ensure_status_literal(
            conn,
            &legacy_conversation,
            "foundation:whatsappStatusMigrationCheckpoint",
            &serde_json::to_string(&next_checkpoint).map_err(|error| error.to_string())?,
        )?;
        return Ok(LegacyStatusMigrationPage {
            converted,
            complete: false,
            blocked_by: None,
        });
    }

    // The snapshot can miss references written while a long migration runs. A
    // fresh check is required before removing the legacy wrapper.
    let current_tx = crate::owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?;
    let remaining =
        crate::owl::get_all_backlinks_page(conn, &legacy_conversation, current_tx, None, 2)?;
    if !remaining.is_empty() {
        return Ok(LegacyStatusMigrationPage {
            converted,
            complete: false,
            blocked_by: Some(format!(
                "{} via {}",
                remaining[0].subject, remaining[0].predicate
            )),
        });
    }
    crate::owl::Individual::retract(conn, &legacy_conversation, ORIGIN)
        .map_err(|error| error.to_string())?;
    Ok(LegacyStatusMigrationPage {
        converted,
        complete: true,
        blocked_by: None,
    })
}

fn migrate_legacy_status_message(
    conn: &mut crate::owl::Connection,
    message_iri: &str,
) -> Result<(), String> {
    let message = crate::owl::Individual::get(conn, message_iri)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Legacy Status message disappeared: {message_iri}"))?;
    if !message
        .types
        .iter()
        .any(|class| class.iri == "foundation:WhatsAppMessage")
    {
        return Err(format!(
            "Legacy Status backlink is not a WhatsApp message: {message_iri}"
        ));
    }
    let message_key =
        crate::owl::get_literal_property(conn, message_iri, "foundation:whatsappMessageKey")
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("Legacy Status message has no stable key: {message_iri}"))?;
    let mut parts = message_key.split('|');
    let message_id = parts
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("Legacy Status message key is malformed: {message_iri}"))?;
    let author_identity = parts
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("Legacy Status message key has no author: {message_iri}"))?;
    let status_key = format!("{message_id}|{author_identity}");
    let status_iri = stable_iri("WhatsAppStatus", &status_key);
    let source_properties = crate::owl::get_all_current_triples(conn, message_iri)
        .map_err(|error| error.to_string())?;
    let label = source_properties
        .iter()
        .find(|triple| triple.predicate == "rdfs:label")
        .and_then(|triple| triple.object.as_literal())
        .unwrap_or_else(|| "Status do WhatsApp".into());
    if crate::owl::Individual::get(conn, &status_iri)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        crate::owl::Individual::new(&status_iri)
            .assert_without_icon(conn, "foundation:WhatsAppStatus", &label, ORIGIN)
            .map_err(|error| error.to_string())?;
        let active_status = crate::core_ontology::status::resolve_active_status(conn)?;
        crate::owl::Individual::new(&status_iri)
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri(active_status)],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    ensure_status_literal(
        conn,
        &status_iri,
        "foundation:whatsappStatusKey",
        &status_key,
    )?;
    for (old_property, new_property) in [
        ("rdfs:label", "rdfs:label"),
        (
            "foundation:whatsappMessageSender",
            "foundation:whatsappStatusAuthor",
        ),
        (
            "foundation:whatsappMessageContent",
            "foundation:whatsappStatusContent",
        ),
        (
            "foundation:whatsappMessageTimestamp",
            "foundation:whatsappStatusPublishedAt",
        ),
        (
            "foundation:whatsappMessagePayloadType",
            "foundation:whatsappStatusPayloadType",
        ),
        (
            "foundation:whatsappMessageMediaType",
            "foundation:whatsappStatusMediaType",
        ),
        (
            "foundation:whatsappMessageMediaStatus",
            "foundation:whatsappStatusMediaStatus",
        ),
        (
            "foundation:whatsappMessageRawPayload",
            "foundation:whatsappStatusRawPayload",
        ),
        (
            "foundation:whatsappMessageAttachment",
            "foundation:whatsappStatusAttachment",
        ),
    ] {
        let values = crate::owl::query_by_entity_predicate(conn, message_iri, old_property)
            .map_err(|error| error.to_string())?
            .triples;
        if !values.is_empty() {
            ensure_status_values(
                conn,
                &status_iri,
                new_property,
                values.into_iter().map(|triple| triple.object).collect(),
            )?;
        }
    }
    let snapshot_tx = crate::owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?;
    let backlinks = crate::owl::get_all_backlinks_page(conn, message_iri, snapshot_tx, None, 1001)?;
    if backlinks.len() > 1000 {
        return Err(format!(
            "Legacy Status message has more than 1000 incoming links: {message_iri}"
        ));
    }
    for backlink in backlinks {
        if backlink.subject == message_iri {
            continue;
        }
        crate::owl::Individual::add_iri_value(
            conn,
            &backlink.subject,
            &backlink.predicate,
            &status_iri,
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
        crate::owl::retract_raw_triples(
            conn,
            &[Triple::new(
                &backlink.subject,
                &backlink.predicate,
                Object::Iri(message_iri.to_string()),
            )],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    }
    if !crate::owl::get_all_backlinks_page(
        conn,
        message_iri,
        crate::owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?,
        None,
        1,
    )?
    .is_empty()
    {
        return Err(format!(
            "Legacy Status message still has inbound links: {message_iri}"
        ));
    }
    crate::owl::Individual::retract(conn, message_iri, ORIGIN).map_err(|error| error.to_string())
}

fn ensure_status_values(
    conn: &mut crate::owl::Connection,
    subject: &str,
    property: &str,
    values: Vec<Object>,
) -> Result<(), String> {
    let current = crate::owl::query_by_entity_predicate(conn, subject, property)
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .map(|triple| triple.object)
        .collect::<Vec<_>>();
    if current == values {
        return Ok(());
    }
    crate::owl::Individual::new(subject)
        .add_property(conn, property, values, ORIGIN)
        .map_err(|error| error.to_string())
}

#[derive(Debug, Clone)]
pub struct IncomingWhatsAppMessage {
    pub conversation_key: String,
    pub conversation_name: Option<String>,
    pub message_key: String,
    pub sender: String,
    pub sender_identity: String,
    pub sender_name: Option<String>,
    pub sender_is_self: bool,
    pub recipient_identity: String,
    pub recipient_name: Option<String>,
    pub recipient_is_self: bool,
    pub recipient_is_conversation: bool,
    pub content: String,
    pub payload_type: String,
    pub extraction_status: String,
    pub raw_payload: Option<Vec<u8>>,
    pub timestamp_seconds: i64,
    pub media_type: Option<String>,
    pub media: Option<IncomingWhatsAppMedia>,
    pub origin: &'static str,
}

#[derive(Debug, Clone)]
pub struct IncomingWhatsAppStatus {
    pub status_key: String,
    pub author_identity: String,
    pub author_name: Option<String>,
    pub author_is_self: bool,
    pub content: String,
    pub payload_type: String,
    pub raw_payload: Option<Vec<u8>>,
    pub timestamp_seconds: i64,
    pub media_type: Option<String>,
    pub media: Option<IncomingWhatsAppMedia>,
}

#[derive(Debug, Clone)]
pub enum IncomingWhatsAppMedia {
    Image(whatsapp_rust::waproto::whatsapp::message::ImageMessage),
    Video(whatsapp_rust::waproto::whatsapp::message::VideoMessage),
    Audio(whatsapp_rust::waproto::whatsapp::message::AudioMessage),
    Document(whatsapp_rust::waproto::whatsapp::message::DocumentMessage),
    Sticker(whatsapp_rust::waproto::whatsapp::message::StickerMessage),
}

impl IncomingWhatsAppMedia {
    pub async fn download(&self, client: &whatsapp_rust::Client) -> Result<Vec<u8>, String> {
        client
            .download(self.downloadable())
            .await
            .map_err(|error| error.to_string())
    }

    pub fn downloadable(&self) -> &dyn Downloadable {
        match self {
            Self::Image(media) => media,
            Self::Video(media) => media,
            Self::Audio(media) => media,
            Self::Document(media) => media,
            Self::Sticker(media) => media,
        }
    }

    pub fn mime_type(&self) -> &str {
        match self {
            Self::Image(media) => media.mimetype.as_deref().unwrap_or("image/jpeg"),
            Self::Video(media) => media.mimetype.as_deref().unwrap_or("video/mp4"),
            Self::Audio(media) => media.mimetype.as_deref().unwrap_or("audio/ogg"),
            Self::Document(media) => media
                .mimetype
                .as_deref()
                .unwrap_or("application/octet-stream"),
            Self::Sticker(media) => media.mimetype.as_deref().unwrap_or("image/webp"),
        }
    }

    pub fn file_name(&self) -> Option<&str> {
        match self {
            Self::Document(media) => media.file_name.as_deref(),
            _ => None,
        }
    }
}

#[derive(Serialize, serde::Deserialize)]
struct StoredValue<T> {
    namespace: String,
    key: String,
    value: T,
}

#[derive(Clone)]
pub struct OntologyWhatsAppBackend {
    executor: DbExecutor,
}

impl OntologyWhatsAppBackend {
    pub fn new(executor: DbExecutor) -> Self {
        Self { executor }
    }

    pub async fn has_paired_device(&self) -> WaResult<bool> {
        self.get::<whatsapp_rust::wacore::store::Device>("device", "active".to_string())
            .await
            .map(|device| device.is_some_and(|device| device.pn.is_some() || device.lid.is_some()))
    }

    pub async fn clear_protocol_state(&self) -> WaResult<()> {
        let prefix = "foundation:WhatsAppStorage_".to_string();
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let payloads = foundation_core::eavto::query::get_by_predicate(conn, PREDICATE)
                        .map_err(|error| error.to_string())?;
                    let subjects = payloads
                        .triples
                        .into_iter()
                        .filter(|triple| triple.subject.starts_with(&prefix))
                        .map(|triple| triple.subject)
                        .collect::<std::collections::BTreeSet<_>>();
                    let mut triples = Vec::new();
                    for subject in subjects {
                        let entity = foundation_core::eavto::query::get_by_entity(conn, &subject)
                            .map_err(|error| error.to_string())?;
                        triples.extend(entity.triples);
                    }
                    if !triples.is_empty() {
                        foundation_core::eavto::store::retract_triples(conn, &triples, ORIGIN)
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(String::new())
                })?;
                Ok(String::new())
            })
            .await
            .map_err(database_error)?;
        Ok(())
    }

    fn subject(namespace: &str, key: &str) -> String {
        let mut digest = Sha256::new();
        digest.update(namespace.as_bytes());
        digest.update([0]);
        digest.update(key.as_bytes());
        let encoded = digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!("foundation:WhatsAppStorage_{encoded}")
    }

    async fn get<T: DeserializeOwned>(
        &self,
        namespace: &'static str,
        key: String,
    ) -> WaResult<Option<T>> {
        let subject = Self::subject(namespace, &key);
        let raw = self
            .executor
            .read(move |conn| {
                let result = foundation_core::eavto::query::get_by_entity_predicate(
                    conn, &subject, PREDICATE,
                )
                .map_err(|error| error.to_string())?;
                Ok(result
                    .triples
                    .into_iter()
                    .find_map(|triple| triple.object.as_literal()))
            })
            .await
            .map_err(database_error)?;
        raw.map(|value| {
            serde_json::from_str::<StoredValue<T>>(&value)
                .map(|stored| stored.value)
                .map_err(serialization_error)
        })
        .transpose()
    }

    async fn put<T: Serialize>(
        &self,
        namespace: &'static str,
        key: String,
        value: T,
    ) -> WaResult<()> {
        self.put_batch(namespace, vec![(key, value)]).await
    }

    async fn put_batch<T: Serialize>(
        &self,
        namespace: &'static str,
        values: Vec<(String, T)>,
    ) -> WaResult<()> {
        let encoded = values
            .into_iter()
            .map(|(key, value)| {
                let stored = StoredValue {
                    namespace: namespace.to_string(),
                    key: key.clone(),
                    value,
                };
                serde_json::to_string(&stored)
                    .map(|json| (Self::subject(namespace, &key), json))
                    .map_err(serialization_error)
            })
            .collect::<WaResult<Vec<_>>>()?;
        if encoded.is_empty() {
            return Ok(());
        }
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let mut triples = Vec::with_capacity(encoded.len() * 2);
                    for (subject, _) in &encoded {
                        let types = foundation_core::eavto::query::get_by_entity_predicate(
                            conn, subject, "rdf:type",
                        )
                        .map_err(|error| error.to_string())?;
                        if !types
                            .triples
                            .iter()
                            .any(|triple| triple.object.as_iri() == Some(STORE_CLASS))
                        {
                            triples.push(Triple::new(
                                subject,
                                "rdf:type",
                                Object::Iri(STORE_CLASS.into()),
                            ));
                        }
                    }
                    triples.extend(encoded.iter().map(|(subject, json)| {
                        Triple::new(
                            subject,
                            PREDICATE,
                            Object::Literal {
                                value: json.clone(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        )
                    }));
                    foundation_core::eavto::store::assert_triples(conn, &triples, ORIGIN)
                        .map_err(|error| error.to_string())?;
                    Ok(String::new())
                })?;
                Ok(String::new())
            })
            .await
            .map_err(database_error)?;
        Ok(())
    }

    async fn remove(&self, namespace: &'static str, key: String) -> WaResult<bool> {
        let subject = Self::subject(namespace, &key);
        let encoded = self
            .executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let result = foundation_core::eavto::query::get_by_entity_predicate(
                        conn, &subject, PREDICATE,
                    )
                    .map_err(|error| error.to_string())?;
                    if result.triples.is_empty() {
                        return Ok("false".to_string());
                    }
                    foundation_core::eavto::store::retract_triples(conn, &result.triples, ORIGIN)
                        .map_err(|error| error.to_string())?;
                    Ok("true".to_string())
                })
            })
            .await
            .map_err(database_error)?;
        Ok(encoded == "true")
    }

    async fn remove_keys(&self, namespace: &'static str, keys: Vec<String>) -> WaResult<()> {
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let mut triples = Vec::new();
                    for key in &keys {
                        let subject = Self::subject(namespace, key);
                        let result = foundation_core::eavto::query::get_by_entity_predicate(
                            conn, &subject, PREDICATE,
                        )
                        .map_err(|error| error.to_string())?;
                        triples.extend(result.triples);
                    }
                    if !triples.is_empty() {
                        foundation_core::eavto::store::retract_triples(conn, &triples, ORIGIN)
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(String::new())
                })
            })
            .await
            .map_err(database_error)?;
        Ok(())
    }

    async fn remove_namespace(&self, namespace: &'static str) -> WaResult<()> {
        let prefix = format!("foundation:WhatsAppStorage_");
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let result = foundation_core::eavto::query::get_by_predicate(conn, PREDICATE)
                        .map_err(|error| error.to_string())?;
                    let triples = result
                        .triples
                        .into_iter()
                        .filter(|triple| {
                            let Some(raw) = triple.object.as_literal() else {
                                return false;
                            };
                            let Ok(stored) =
                                serde_json::from_str::<StoredValue<serde_json::Value>>(&raw)
                            else {
                                return false;
                            };
                            triple.subject.starts_with(&prefix) && stored.namespace == namespace
                        })
                        .collect::<Vec<_>>();
                    if !triples.is_empty() {
                        foundation_core::eavto::store::retract_triples(conn, &triples, ORIGIN)
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(String::new())
                })
            })
            .await
            .map_err(database_error)?;
        Ok(())
    }

    async fn take<T: DeserializeOwned>(
        &self,
        namespace: &'static str,
        key: String,
    ) -> WaResult<Option<T>> {
        let subject = Self::subject(namespace, &key);
        let raw = self
            .executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let result = foundation_core::eavto::query::get_by_entity_predicate(
                        conn, &subject, PREDICATE,
                    )
                    .map_err(|error| error.to_string())?;
                    let Some(value) = result
                        .triples
                        .iter()
                        .find_map(|triple| triple.object.as_literal())
                    else {
                        return Ok(String::new());
                    };
                    foundation_core::eavto::store::retract_triples(conn, &result.triples, ORIGIN)
                        .map_err(|error| error.to_string())?;
                    Ok(value)
                })
            })
            .await
            .map_err(database_error)?;
        if raw.is_empty() {
            Ok(None)
        } else {
            serde_json::from_str::<StoredValue<T>>(&raw)
                .map(|stored| Some(stored.value))
                .map_err(serialization_error)
        }
    }

    async fn entries<T: DeserializeOwned>(
        &self,
        namespace: &'static str,
    ) -> WaResult<Vec<(String, T)>> {
        let prefix = format!("foundation:WhatsAppStorage_");
        let rows = self
            .executor
            .read(move |conn| {
                let result = foundation_core::eavto::query::get_by_predicate(conn, PREDICATE)
                    .map_err(|error| error.to_string())?;
                Ok(result
                    .triples
                    .into_iter()
                    .filter_map(|triple| {
                        let subject = triple.subject.strip_prefix(&prefix)?;
                        let raw = triple.object.as_literal()?.to_string();
                        let _ = subject;
                        Some(raw)
                    })
                    .collect::<Vec<_>>())
            })
            .await
            .map_err(database_error)?;
        rows.into_iter()
            .filter_map(|raw| serde_json::from_str::<StoredValue<T>>(&raw).ok())
            .filter(|stored| stored.namespace == namespace)
            .map(|stored| (stored.key, stored.value))
            .collect::<Vec<_>>()
            .pipe(Ok)
    }

    fn current<T: DeserializeOwned>(
        conn: &crate::owl::Connection,
        namespace: &str,
        key: &str,
    ) -> Result<Option<T>, String> {
        let subject = Self::subject(namespace, key);
        let result =
            foundation_core::eavto::query::get_by_entity_predicate(conn, &subject, PREDICATE)
                .map_err(|error| error.to_string())?;
        result
            .triples
            .into_iter()
            .find_map(|triple| triple.object.as_literal())
            .map(|raw| {
                serde_json::from_str::<StoredValue<T>>(&raw)
                    .map(|stored| stored.value)
                    .map_err(|error| error.to_string())
            })
            .transpose()
    }

    fn write_batch<T: Serialize>(
        conn: &mut crate::owl::Connection,
        namespace: &str,
        rows: &[(String, T)],
    ) -> Result<(), String> {
        let payloads = rows
            .iter()
            .map(|(key, value)| {
                let stored = StoredValue {
                    namespace: namespace.to_string(),
                    key: key.clone(),
                    value,
                };
                serde_json::to_string(&stored)
                    .map(|json| (Self::subject(namespace, key), json))
                    .map_err(|error| error.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut triples = Vec::with_capacity(payloads.len() * 2);
        for (subject, _) in &payloads {
            let types =
                foundation_core::eavto::query::get_by_entity_predicate(conn, subject, "rdf:type")
                    .map_err(|error| error.to_string())?;
            if !types
                .triples
                .iter()
                .any(|triple| triple.object.as_iri() == Some(STORE_CLASS))
            {
                triples.push(Triple::new(
                    subject,
                    "rdf:type",
                    Object::Iri(STORE_CLASS.into()),
                ));
            }
        }
        triples.extend(payloads.iter().map(|(subject, json)| {
            Triple::new(
                subject,
                PREDICATE,
                Object::Literal {
                    value: json.clone(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        }));
        if triples.is_empty() {
            return Ok(());
        }
        foundation_core::eavto::store::assert_triples(conn, &triples, ORIGIN)
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

fn database_error(error: String) -> whatsapp_rust::wacore::store::error::StoreError {
    whatsapp_rust::wacore::store::error::StoreError::Database(Box::new(std::io::Error::other(
        error,
    )))
}

fn serialization_error(
    error: impl std::error::Error + Send + Sync + 'static,
) -> whatsapp_rust::wacore::store::error::StoreError {
    whatsapp_rust::wacore::store::error::StoreError::Serialization(Box::new(error))
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

#[async_trait]
impl SignalStore for OntologyWhatsAppBackend {
    async fn put_identity(&self, address: &str, key: [u8; 32]) -> WaResult<()> {
        self.put("identity", address.to_string(), key).await
    }
    async fn put_identities_batch(&self, rows: &[(std::sync::Arc<str>, [u8; 32])]) -> WaResult<()> {
        self.put_batch(
            "identity",
            rows.iter()
                .map(|(key, value)| (key.to_string(), *value))
                .collect(),
        )
        .await
    }
    async fn load_identity(&self, address: &str) -> WaResult<Option<[u8; 32]>> {
        self.get("identity", address.to_string()).await
    }
    async fn delete_identity(&self, address: &str) -> WaResult<()> {
        self.remove("identity", address.to_string())
            .await
            .map(|_| ())
    }
    async fn get_session(&self, address: &str) -> WaResult<Option<bytes::Bytes>> {
        self.get::<Vec<u8>>("session", address.to_string())
            .await
            .map(|value| value.map(bytes::Bytes::from))
    }
    async fn put_session(&self, address: &str, session: &[u8]) -> WaResult<()> {
        self.put("session", address.to_string(), session.to_vec())
            .await
    }
    async fn put_sessions_batch(
        &self,
        rows: &[(std::sync::Arc<str>, bytes::Bytes)],
    ) -> WaResult<()> {
        self.put_batch(
            "session",
            rows.iter()
                .map(|(key, value)| (key.to_string(), value.to_vec()))
                .collect(),
        )
        .await
    }
    async fn delete_session(&self, address: &str) -> WaResult<()> {
        self.remove("session", address.to_string())
            .await
            .map(|_| ())
    }
    async fn has_session(&self, address: &str) -> WaResult<bool> {
        self.get_session(address).await.map(|value| value.is_some())
    }
    async fn has_signal_state_for_user(&self, user: &str) -> WaResult<bool> {
        let needle = format!("{user}@");
        let sessions = self.entries::<Vec<u8>>("session").await?;
        if sessions
            .iter()
            .any(|(key, _)| key.starts_with(&needle) || key.contains(&format!("{user}:")))
        {
            return Ok(true);
        }
        let identities = self.entries::<[u8; 32]>("identity").await?;
        Ok(identities
            .iter()
            .any(|(key, _)| key.starts_with(&needle) || key.contains(&format!("{user}:"))))
    }
    async fn store_prekey(&self, id: u32, record: &[u8], uploaded: bool) -> WaResult<()> {
        self.put("prekey", id.to_string(), (record.to_vec(), uploaded))
            .await
    }
    async fn store_prekeys_batch(
        &self,
        rows: &[(u32, bytes::Bytes)],
        uploaded: bool,
    ) -> WaResult<()> {
        self.put_batch(
            "prekey",
            rows.iter()
                .map(|(id, record)| (id.to_string(), (record.to_vec(), uploaded)))
                .collect(),
        )
        .await
    }
    async fn load_prekey(&self, id: u32) -> WaResult<Option<bytes::Bytes>> {
        self.get::<(Vec<u8>, bool)>("prekey", id.to_string())
            .await
            .map(|value| value.map(|(record, _)| bytes::Bytes::from(record)))
    }
    async fn load_prekeys_batch(&self, ids: &[u32]) -> WaResult<Vec<(u32, bytes::Bytes)>> {
        let found = self.entries::<(Vec<u8>, bool)>("prekey").await?;
        Ok(found
            .into_iter()
            .filter_map(|(key, (record, _))| {
                key.parse::<u32>()
                    .ok()
                    .filter(|id| ids.contains(id))
                    .map(|id| (id, bytes::Bytes::from(record)))
            })
            .collect())
    }
    async fn mark_prekeys_uploaded(&self, ids: &[u32]) -> WaResult<()> {
        let ids = ids.to_vec();
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let mut rows = Vec::new();
                    for id in &ids {
                        if let Some((record, _)) =
                            Self::current::<(Vec<u8>, bool)>(conn, "prekey", &id.to_string())?
                        {
                            rows.push((id.to_string(), (record, true)));
                        }
                    }
                    Self::write_batch(conn, "prekey", &rows)?;
                    Ok(String::new())
                })
            })
            .await
            .map_err(database_error)?;
        Ok(())
    }
    async fn remove_prekey(&self, id: u32) -> WaResult<()> {
        self.remove("prekey", id.to_string()).await.map(|_| ())
    }
    async fn get_max_prekey_id(&self) -> WaResult<u32> {
        Ok(self
            .entries::<(Vec<u8>, bool)>("prekey")
            .await?
            .iter()
            .filter_map(|(key, _)| key.parse::<u32>().ok())
            .max()
            .unwrap_or(0))
    }
    async fn store_signed_prekey(&self, id: u32, record: &[u8]) -> WaResult<()> {
        self.put("signed_prekey", id.to_string(), record.to_vec())
            .await
    }
    async fn load_signed_prekey(&self, id: u32) -> WaResult<Option<Vec<u8>>> {
        self.get("signed_prekey", id.to_string()).await
    }
    async fn load_all_signed_prekeys(&self) -> WaResult<Vec<(u32, Vec<u8>)>> {
        Ok(self
            .entries::<Vec<u8>>("signed_prekey")
            .await?
            .into_iter()
            .filter_map(|(key, value)| key.parse::<u32>().ok().map(|id| (id, value)))
            .collect())
    }
    async fn remove_signed_prekey(&self, id: u32) -> WaResult<()> {
        self.remove("signed_prekey", id.to_string())
            .await
            .map(|_| ())
    }
    async fn put_sender_key(&self, address: &str, record: &[u8]) -> WaResult<()> {
        self.put("sender_key", address.to_string(), record.to_vec())
            .await
    }
    async fn put_sender_keys_batch(
        &self,
        rows: &[(std::sync::Arc<str>, bytes::Bytes)],
    ) -> WaResult<()> {
        self.put_batch(
            "sender_key",
            rows.iter()
                .map(|(key, record)| (key.to_string(), record.to_vec()))
                .collect(),
        )
        .await
    }
    async fn get_sender_key(&self, address: &str) -> WaResult<Option<Vec<u8>>> {
        self.get("sender_key", address.to_string()).await
    }
    async fn delete_sender_key(&self, address: &str) -> WaResult<()> {
        self.remove("sender_key", address.to_string())
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl AppSyncStore for OntologyWhatsAppBackend {
    async fn get_sync_key(&self, key_id: &[u8]) -> WaResult<Option<AppStateSyncKey>> {
        self.get("sync_key", hex_key(key_id)).await
    }
    async fn set_sync_key(&self, key_id: &[u8], key: AppStateSyncKey) -> WaResult<()> {
        self.put("sync_key", hex_key(key_id), key).await
    }
    async fn get_version(
        &self,
        name: &str,
    ) -> WaResult<whatsapp_rust::wacore::appstate::hash::HashState> {
        Ok(self
            .get("app_state_version", name.to_string())
            .await?
            .unwrap_or_else(|| whatsapp_rust::wacore::appstate::hash::HashState {
                version: 0,
                hash: [0; 128],
                index_value_map: Default::default(),
                mac_mismatch_fatal: false,
            }))
    }
    async fn set_version(
        &self,
        name: &str,
        state: whatsapp_rust::wacore::appstate::hash::HashState,
    ) -> WaResult<()> {
        self.put("app_state_version", name.to_string(), state).await
    }
    async fn put_mutation_macs(
        &self,
        name: &str,
        version: u64,
        mutations: &[whatsapp_rust::wacore::appstate::processor::AppStateMutationMAC],
    ) -> WaResult<()> {
        let rows = mutations
            .iter()
            .map(|mac| {
                (
                    format!("{name}|{version}|{}", hex_key(&mac.index_mac)),
                    mac.value_mac.clone(),
                )
            })
            .collect();
        self.put_batch("mutation_mac", rows).await
    }
    async fn get_mutation_mac(&self, name: &str, index_mac: &[u8]) -> WaResult<Option<Vec<u8>>> {
        let entries = self.entries::<Vec<u8>>("mutation_mac").await?;
        Ok(entries
            .into_iter()
            .find(|(key, _)| {
                key.starts_with(&format!("{name}|"))
                    && key.ends_with(&format!("|{}", hex_key(index_mac)))
            })
            .map(|(_, value)| value))
    }
    async fn get_mutation_macs(
        &self,
        name: &str,
        index_macs: &[[u8; 32]],
    ) -> WaResult<std::collections::HashMap<[u8; 32], Vec<u8>>> {
        let wanted = index_macs
            .iter()
            .map(|mac| (hex_key(mac), *mac))
            .collect::<std::collections::HashMap<_, _>>();
        let rows = self.entries::<Vec<u8>>("mutation_mac").await?;
        Ok(rows
            .into_iter()
            .filter_map(|(key, value)| {
                if !key.starts_with(&format!("{name}|")) {
                    return None;
                }
                let suffix = key.rsplit('|').next()?;
                wanted.get(suffix).copied().map(|index| (index, value))
            })
            .collect())
    }
    async fn delete_mutation_macs(&self, name: &str, index_macs: &[Vec<u8>]) -> WaResult<()> {
        let prefix = format!("{name}|");
        let indexes = index_macs
            .iter()
            .map(|mac| hex_key(mac))
            .collect::<std::collections::HashSet<_>>();
        let keys = self
            .entries::<Vec<u8>>("mutation_mac")
            .await?
            .into_iter()
            .filter(|(key, _)| {
                key.starts_with(&prefix)
                    && indexes.contains(key.rsplit('|').next().unwrap_or_default())
            })
            .map(|(key, _)| key)
            .collect();
        self.remove_keys("mutation_mac", keys).await
    }
    async fn clear_mutation_macs(&self, name: &str) -> WaResult<()> {
        let prefix = format!("{name}|");
        let keys = self
            .entries::<Vec<u8>>("mutation_mac")
            .await?
            .into_iter()
            .filter(|(key, _)| key.starts_with(&prefix))
            .map(|(key, _)| key)
            .collect();
        self.remove_keys("mutation_mac", keys).await
    }
    async fn get_latest_sync_key_id(&self) -> WaResult<Option<Vec<u8>>> {
        let keys = self.entries::<AppStateSyncKey>("sync_key").await?;
        Ok(keys
            .into_iter()
            .max_by_key(|(_, key)| key.timestamp)
            .and_then(|(id, _)| parse_hex(&id)))
    }
}

fn hex_key(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).ok()?;
            u8::from_str_radix(text, 16).ok()
        })
        .collect()
}

pub async fn persist_received_messages(
    executor: &DbExecutor,
    messages: Vec<IncomingWhatsAppMessage>,
) -> Result<usize, String> {
    persist_whatsapp_batch(executor, Vec::new(), messages).await
}

pub async fn persist_whatsapp_batch(
    executor: &DbExecutor,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
) -> Result<usize, String> {
    persist_whatsapp_batch_with_boundary(executor, conversations, messages, || Ok(())).await
}

async fn persist_whatsapp_batch_with_boundary<F>(
    executor: &DbExecutor,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
    after_chunk_commit: F,
) -> Result<usize, String>
where
    F: FnMut() -> Result<(), String>,
{
    persist_whatsapp_batch_with_failure(
        executor,
        conversations,
        messages,
        after_chunk_commit,
        #[cfg(test)]
        None,
        #[cfg(test)]
        None,
    )
    .await
}

async fn persist_whatsapp_batch_with_failure<F>(
    executor: &DbExecutor,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
    mut after_chunk_commit: F,
    #[cfg(test)] fail_message_key: Option<&str>,
    #[cfg(test)] attachments_override: Option<&std::path::Path>,
) -> Result<usize, String>
where
    F: FnMut() -> Result<(), String>,
{
    if messages.is_empty() && conversations.is_empty() {
        return Ok(0);
    }
    let phone_index = if messages.is_empty() {
        std::collections::HashMap::new()
    } else {
        executor.read(|conn| build_person_phone_index(conn)).await?
    };
    let mut raw_payload_files = std::collections::HashMap::new();
    for message in &messages {
        if message.extraction_status == "control" {
            continue;
        }
        let Some(bytes) = message.raw_payload.as_deref() else {
            continue;
        };
        let identity = format!("{}|{}", message.conversation_key, message.message_key);
        let digest = crate::files::sha256_hex(bytes);
        let file_name = format!("whatsapp_message_{digest}.pb");
        let attachments = {
            #[cfg(test)]
            if let Some(directory) = attachments_override {
                directory.to_path_buf()
            } else {
                crate::paths::attachments_dir()
            }
            #[cfg(not(test))]
            crate::paths::attachments_dir()
        };
        let absolute_path = attachments.join(&file_name);
        tokio::fs::create_dir_all(&attachments)
            .await
            .map_err(|error| format!("Could not create WhatsApp payload directory: {error}"))?;
        if tokio::fs::metadata(&absolute_path).await.is_err() {
            let temporary_path = absolute_path.with_extension("pb.tmp");
            tokio::fs::write(&temporary_path, bytes)
                .await
                .map_err(|error| format!("Could not stage WhatsApp protobuf payload: {error}"))?;
            tokio::fs::rename(&temporary_path, &absolute_path)
                .await
                .map_err(|error| format!("Could not persist WhatsApp protobuf payload: {error}"))?;
        }
        let size = tokio::fs::metadata(&absolute_path)
            .await
            .map_err(|error| format!("Could not inspect WhatsApp protobuf payload: {error}"))?
            .len() as i64;
        raw_payload_files.insert(
            identity,
            StagedWhatsAppPayload {
                iri: stable_iri("File", &digest),
                file_name,
                stored_path: crate::paths::to_portable_path(&absolute_path),
                hash: digest,
                size,
            },
        );
    }

    let messages_for_check = messages.clone();
    let phone_index_for_check = phone_index.clone();
    let payloads_for_check = raw_payload_files.clone();
    let messages = executor
        .read(move |conn| {
            messages_for_check
                .into_iter()
                .filter_map(|message| {
                    match whatsapp_message_snapshot_is_persisted(
                        conn,
                        &message,
                        &phone_index_for_check,
                        &payloads_for_check,
                    ) {
                        Ok(true) => None,
                        Ok(false) => Some(Ok(message)),
                        Err(error) => Some(Err(error)),
                    }
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .await?;

    let mut persisted = 0usize;
    for conversation_chunk in conversations.chunks(100) {
        persisted += persist_whatsapp_batch_chunk(
            executor,
            conversation_chunk.to_vec(),
            Vec::new(),
            std::collections::HashMap::new(),
            std::collections::HashMap::new(),
        )
        .await?;
        after_chunk_commit()?;
    }
    for message_page in messages.chunks(100) {
        let mut writes = tokio::task::JoinSet::new();
        for message in message_page {
            let message = message.clone();
            #[cfg(test)]
            let fail_this_message = fail_message_key == Some(message.message_key.as_str());
            let identity = format!("{}|{}", message.conversation_key, message.message_key);
            let payloads = raw_payload_files
                .get(&identity)
                .cloned()
                .map(|payload| [(identity, payload)].into_iter().collect())
                .unwrap_or_default();
            let executor = executor.clone();
            let phone_index = phone_index.clone();
            writes.spawn(async move {
                #[cfg(test)]
                if fail_this_message {
                    return Err("simulated message write failure".to_owned());
                }
                persist_whatsapp_batch_chunk(
                    &executor,
                    Vec::new(),
                    vec![message],
                    payloads,
                    phone_index,
                )
                .await
            });
        }

        let mut first_error = None;
        while let Some(result) = writes.join_next().await {
            match result {
                Ok(Ok(count)) => {
                    persisted += count;
                    if let Err(error) = after_chunk_commit() {
                        first_error.get_or_insert(error);
                    }
                }
                Ok(Err(error)) => {
                    first_error.get_or_insert(error);
                }
                Err(error) => {
                    first_error.get_or_insert_with(|| {
                        format!("WhatsApp message persistence task failed: {error}")
                    });
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
    }
    Ok(persisted)
}

fn whatsapp_message_snapshot_is_persisted(
    conn: &crate::owl::Connection,
    message: &IncomingWhatsAppMessage,
    phone_index: &std::collections::HashMap<String, Option<String>>,
    raw_payload_files: &std::collections::HashMap<String, StagedWhatsAppPayload>,
) -> Result<bool, String> {
    if message.extraction_status == "control" {
        return Ok(false);
    }
    let identity = format!("{}|{}", message.conversation_key, message.message_key);
    let message_iri = stable_iri("WhatsAppMessage", &identity);
    if crate::owl::Individual::get(conn, &message_iri)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        return Ok(false);
    }

    let expected_sender = expected_whatsapp_person_iri(
        conn,
        &message.sender_identity,
        message.sender_is_self,
        phone_index,
    )?;
    let expected_recipient = if message.recipient_is_conversation {
        stable_iri("WhatsAppConversation", &message.recipient_identity)
    } else if message.recipient_is_self {
        "foundation:ThisUser".to_string()
    } else {
        expected_whatsapp_person_iri(conn, &message.recipient_identity, false, phone_index)?
    };
    let timestamp = chrono::DateTime::from_timestamp(message.timestamp_seconds, 0)
        .unwrap_or_default()
        .to_rfc3339();
    let string_facts = [
        (
            "foundation:whatsappMessageKey",
            message.message_key.as_str(),
        ),
        (
            "foundation:whatsappMessagePayloadType",
            message.payload_type.as_str(),
        ),
        (
            "foundation:whatsappMessageExtractionStatus",
            message.extraction_status.as_str(),
        ),
        ("foundation:whatsappMessageOrigin", message.origin),
    ];
    for (predicate, expected) in string_facts {
        if crate::owl::get_literal_property(conn, &message_iri, predicate)
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(expected)
        {
            return Ok(false);
        }
    }
    if crate::owl::get_iri_property(conn, &message_iri, "foundation:hasStatus")
        .map_err(|error| error.to_string())?
        .is_none()
    {
        return Ok(false);
    }
    if crate::owl::get_literal_property(conn, &message_iri, "foundation:whatsappMessageTimestamp")
        .map_err(|error| error.to_string())?
        .as_deref()
        != Some(timestamp.as_str())
        || crate::owl::get_iri_property(
            conn,
            &message_iri,
            "foundation:whatsappMessageConversation",
        )
        .map_err(|error| error.to_string())?
        .as_deref()
            != Some(stable_iri("WhatsAppConversation", &message.conversation_key).as_str())
        || crate::owl::get_iri_property(conn, &message_iri, "foundation:whatsappMessageSender")
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(expected_sender.as_str())
        || crate::owl::get_iri_property(conn, &message_iri, "foundation:whatsappMessageRecipient")
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(expected_recipient.as_str())
    {
        return Ok(false);
    }

    let edited_at =
        crate::owl::get_literal_property(conn, &message_iri, "foundation:whatsappMessageEditedAt")
            .map_err(|error| error.to_string())?
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok());
    let source_is_older_than_edit = edited_at.is_some_and(|edited_at| {
        edited_at.timestamp_millis() >= message.timestamp_seconds.saturating_mul(1000)
    });
    if !source_is_older_than_edit
        && crate::owl::get_literal_property(conn, &message_iri, "foundation:whatsappMessageContent")
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(message.content.as_str())
    {
        return Ok(false);
    }
    if crate::owl::get_literal_property(conn, &message_iri, "foundation:whatsappMessageMediaType")
        .map_err(|error| error.to_string())?
        .as_deref()
        != message.media_type.as_deref()
    {
        return Ok(false);
    }
    if message.media.is_some()
        && crate::owl::get_iri_property(conn, &message_iri, "foundation:whatsappMessageAttachment")
            .map_err(|error| error.to_string())?
            .is_none()
        && crate::owl::get_literal_property(
            conn,
            &message_iri,
            "foundation:whatsappMessageMediaStatus",
        )
        .map_err(|error| error.to_string())?
        .is_none()
    {
        return Ok(false);
    }
    if let Some(payload) = raw_payload_files.get(&identity) {
        if crate::owl::get_iri_property(conn, &message_iri, "foundation:whatsappMessageRawPayload")
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some(payload.iri.as_str())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn expected_whatsapp_person_iri(
    conn: &crate::owl::Connection,
    identity: &str,
    is_self: bool,
    phone_index: &std::collections::HashMap<String, Option<String>>,
) -> Result<String, String> {
    if is_self || identity == "self" {
        return Ok("foundation:ThisUser".to_string());
    }
    let canonical = canonical_whatsapp_participant_key(conn, identity)?;
    for candidate in [
        stable_iri("WhatsAppPerson", &canonical),
        stable_iri("WhatsAppPerson", identity),
    ] {
        if crate::owl::Individual::get(conn, &candidate)
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Ok(candidate);
        }
    }
    if let Some(phone) = whatsapp_phone_digits(&canonical) {
        if let Some(Some(person_iri)) = phone_index.get(&phone) {
            return Ok(person_iri.clone());
        }
    }
    Ok(stable_iri("WhatsAppPerson", &canonical))
}

async fn persist_whatsapp_batch_chunk(
    executor: &DbExecutor,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
    raw_payload_files: std::collections::HashMap<String, StagedWhatsAppPayload>,
    phone_index: std::collections::HashMap<String, Option<String>>,
) -> Result<usize, String> {
    let queued_at = std::time::Instant::now();
    let chunk_message_count = messages.len();
    let oldest_chunk_message_at = messages
        .iter()
        .filter(|message| message.extraction_status != "control")
        .filter_map(|message| chrono::DateTime::from_timestamp(message.timestamp_seconds, 0))
        .min()
        .map(|timestamp| timestamp.to_rfc3339());
    let timing = std::sync::Arc::new(std::sync::Mutex::new(None));
    let timing_for_write = timing.clone();
    let written = executor
        .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            let write_started = std::time::Instant::now();
            let queue_wait = write_started.duration_since(queued_at);
            let mut conversation_ensure_time = std::time::Duration::ZERO;
            let result = crate::owl::with_transaction(conn, |conn| {
                if let Some(timestamp) = oldest_chunk_message_at.as_deref() {
                    crate::core_ontology::whatsapp::ensure_oldest_imported_message_at(
                        conn, timestamp,
                    )?;
                }
                let status = crate::core_ontology::status::resolve_active_status(conn)?;
                let existing_message_by_source_id =
                    existing_whatsapp_messages_for_batch(conn, &messages)?;
                let mut persisted = 0usize;
                let mut ensured_conversations = std::collections::HashSet::new();
                let mut named_conversations = std::collections::HashSet::new();
                for conversation in conversations {
                    if ensured_conversations.insert(conversation.key.clone()) {
                        let started = std::time::Instant::now();
                        ensure_conversation(
                            conn,
                            &conversation.key,
                            conversation.name.as_deref(),
                            &status,
                        )?;
                        conversation_ensure_time += started.elapsed();
                        if conversation
                            .name
                            .as_deref()
                            .is_some_and(|name| !name.trim().is_empty())
                        {
                            named_conversations.insert(conversation.key.clone());
                        }
                    }
                    if let Some(end_type) = conversation.history_end_type {
                        persist_conversation_history_end_type(conn, &conversation.key, end_type)?;
                    }
                }
                let mut sender_cache: std::collections::HashMap<String, (String, String)> =
                    std::collections::HashMap::new();
                for message in messages {
                    if message.extraction_status == "control" {
                        apply_whatsapp_control_message(conn, &message, &status, &phone_index)?;
                        continue;
                    }
                    let conversation_iri =
                        stable_iri("WhatsAppConversation", &message.conversation_key);
                    let needs_conversation_name = message
                        .conversation_name
                        .as_deref()
                        .is_some_and(|name| !name.trim().is_empty())
                        && named_conversations.insert(message.conversation_key.clone());
                    if ensured_conversations.insert(message.conversation_key.clone())
                        || needs_conversation_name
                    {
                        let started = std::time::Instant::now();
                        ensure_conversation(
                            conn,
                            &message.conversation_key,
                            message.conversation_name.as_deref(),
                            &status,
                        )?;
                        conversation_ensure_time += started.elapsed();
                    }

                    let sender_cache_key =
                        format!("{}|{}", message.sender_is_self, message.sender_identity);
                    let (sender_person_iri, sender_name) =
                        if let Some(person) = sender_cache.get(&sender_cache_key) {
                            person.clone()
                        } else {
                            let person = ensure_sender_person(
                                conn,
                                &message.sender_identity,
                                message.sender_name.as_deref(),
                                message.sender_is_self,
                                &phone_index,
                            )?;
                            sender_cache.insert(sender_cache_key, person.clone());
                            person
                        };

                    let recipient_iri = if message.recipient_is_conversation {
                        let iri = stable_iri("WhatsAppConversation", &message.recipient_identity);
                        if ensured_conversations.insert(message.recipient_identity.clone()) {
                            let started = std::time::Instant::now();
                            ensure_conversation(
                                conn,
                                &message.recipient_identity,
                                message.recipient_name.as_deref(),
                                &status,
                            )?;
                            conversation_ensure_time += started.elapsed();
                        }
                        iri
                    } else if message.recipient_is_self {
                        "foundation:ThisUser".to_string()
                    } else {
                        let recipient_cache_key = format!("false|{}", message.recipient_identity);
                        if let Some(person) = sender_cache.get(&recipient_cache_key) {
                            person.0.clone()
                        } else {
                            let person = ensure_sender_person(
                                conn,
                                &message.recipient_identity,
                                message.recipient_name.as_deref(),
                                false,
                                &phone_index,
                            )?;
                            sender_cache.insert(recipient_cache_key, person.clone());
                            person.0
                        }
                    };

                    let identity = format!("{}|{}", message.conversation_key, message.message_key);
                    let stable_message_iri = stable_iri("WhatsAppMessage", &identity);
                    let source_identity = parse_history_message_key(&message.message_key).map(
                        |(message_id, from_me)| (conversation_iri.clone(), message_id, from_me),
                    );
                    let message_iri = if crate::owl::Individual::get(conn, &stable_message_iri)
                        .map_err(|error| error.to_string())?
                        .is_some()
                    {
                        stable_message_iri
                    } else {
                        source_identity
                            .as_ref()
                            .and_then(|source_identity| {
                                existing_message_by_source_id.get(source_identity).and_then(
                                    |candidates| {
                                        candidates
                                            .iter()
                                            .find(|(_, sender_iri)| {
                                                sender_iri == &sender_person_iri
                                            })
                                            .map(|(message_iri, _)| message_iri.clone())
                                    },
                                )
                            })
                            .unwrap_or(stable_message_iri)
                    };
                    let message_exists = crate::owl::Individual::get(conn, &message_iri)
                        .map_err(|error| error.to_string())?
                        .is_some();
                    let source_message_is_older_than_edit = if message_exists {
                        crate::owl::get_literal_property(
                            conn,
                            &message_iri,
                            "foundation:whatsappMessageEditedAt",
                        )
                        .map_err(|error| error.to_string())?
                        .and_then(|edited_at| chrono::DateTime::parse_from_rfc3339(&edited_at).ok())
                        .is_some_and(|edited_at| {
                            edited_at.timestamp_millis()
                                >= message.timestamp_seconds.saturating_mul(1000)
                        })
                    } else {
                        false
                    };
                    if !message_exists {
                        let entity = crate::owl::Individual::new(&message_iri);
                        entity
                            .assert_without_icon(
                                conn,
                                "foundation:WhatsAppMessage",
                                &whatsapp_message_label(&sender_name, &message.content),
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:hasStatus",
                                vec![Object::Iri(status.clone())],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappMessageKey",
                                vec![Object::Literal {
                                    value: message.message_key.clone(),
                                    datatype: Some("xsd:string".into()),
                                    language: None,
                                }],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappMessageContent",
                                vec![Object::Literal {
                                    value: message.content.clone(),
                                    datatype: Some("xsd:string".into()),
                                    language: None,
                                }],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappMessageSender",
                                vec![Object::Iri(sender_person_iri.clone())],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappMessageRecipient",
                                vec![Object::Iri(recipient_iri.clone())],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappMessageTimestamp",
                                vec![Object::Literal {
                                    value: chrono::DateTime::from_timestamp(
                                        message.timestamp_seconds,
                                        0,
                                    )
                                    .unwrap_or_default()
                                    .to_rfc3339(),
                                    datatype: Some("xsd:dateTime".into()),
                                    language: None,
                                }],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappMessageConversation",
                                vec![Object::Iri(conversation_iri.clone())],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappMessageOrigin",
                                vec![Object::Literal {
                                    value: message.origin.to_string(),
                                    datatype: Some("xsd:string".into()),
                                    language: None,
                                }],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                        if let Some(media_type) = message.media_type.as_ref() {
                            entity
                                .add_property(
                                    conn,
                                    "foundation:whatsappMessageMediaType",
                                    vec![Object::Literal {
                                        value: media_type.clone(),
                                        datatype: Some("xsd:string".into()),
                                        language: None,
                                    }],
                                    ORIGIN,
                                )
                                .map_err(|error| error.to_string())?;
                        }
                        if message.media.is_some() {
                            entity
                                .add_property(
                                    conn,
                                    "foundation:whatsappMessageMediaStatus",
                                    vec![Object::Literal {
                                        value: "pending_download".into(),
                                        datatype: Some("xsd:string".into()),
                                        language: None,
                                    }],
                                    ORIGIN,
                                )
                                .map_err(|error| error.to_string())?;
                        }
                        // ELT boundary: this transaction stores source data only.
                        // AI ingestion is scheduled after the durable write.
                        persisted += 1;
                    }
                    let entity = crate::owl::Individual::new(&message_iri);
                    if !source_message_is_older_than_edit {
                        ensure_message_content(conn, &message_iri, &message.content)?;
                    }
                    ensure_message_literal(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessagePayloadType",
                        &message.payload_type,
                    )?;
                    ensure_message_literal(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageKey",
                        &message.message_key,
                    )?;
                    ensure_message_literal(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageExtractionStatus",
                        &message.extraction_status,
                    )?;
                    if let Some(media_type) = message.media_type.as_deref() {
                        ensure_message_literal(
                            conn,
                            &message_iri,
                            "foundation:whatsappMessageMediaType",
                            media_type,
                        )?;
                    }
                    // Re-imports and history pages are upserts: the same source
                    // message keeps its stable individual IRI while refreshed
                    // identity, routing, timestamp, origin, and content facts
                    // replace older values through the immutable ontology API.
                    ensure_message_reference(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageSender",
                        &sender_person_iri,
                    )?;
                    ensure_message_reference(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageRecipient",
                        &recipient_iri,
                    )?;
                    ensure_message_reference(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageConversation",
                        &conversation_iri,
                    )?;
                    ensure_message_datetime(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageTimestamp",
                        &chrono::DateTime::from_timestamp(message.timestamp_seconds, 0)
                            .unwrap_or_default()
                            .to_rfc3339(),
                    )?;
                    ensure_conversation_last_activity(
                        conn,
                        &conversation_iri,
                        &chrono::DateTime::from_timestamp(message.timestamp_seconds, 0)
                            .unwrap_or_default()
                            .to_rfc3339(),
                    )?;
                    ensure_message_literal(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageOrigin",
                        message.origin,
                    )?;
                    let latest_label =
                        crate::owl::get_literal_property(conn, &message_iri, "rdfs:label")
                            .map_err(|error| error.to_string())?;
                    let label = whatsapp_message_label(&sender_name, &message.content);
                    if !source_message_is_older_than_edit
                        && latest_label.as_deref() != Some(label.as_str())
                    {
                        entity
                            .add_property(
                                conn,
                                "rdfs:label",
                                vec![Object::Literal {
                                    value: label,
                                    datatype: Some("xsd:string".into()),
                                    language: None,
                                }],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                    }
                    if let Some(payload) = raw_payload_files.get(&identity) {
                        crate::files::assert_file_individual(
                            conn,
                            &crate::files::FileMetadata {
                                iri: &payload.iri,
                                class_iri: "foundation:File",
                                icon: "data_object",
                                file_name: &payload.file_name,
                                stored_path: &payload.stored_path,
                                size: payload.size,
                                hash: &payload.hash,
                                mime_type: "application/x-protobuf",
                                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                                origin: ORIGIN,
                            },
                        )?;
                        if crate::owl::get_iri_property(
                            conn,
                            &message_iri,
                            "foundation:whatsappMessageRawPayload",
                        )
                        .map_err(|error| error.to_string())?
                        .as_deref()
                            != Some(payload.iri.as_str())
                        {
                            entity
                                .add_property(
                                    conn,
                                    "foundation:whatsappMessageRawPayload",
                                    vec![Object::Iri(payload.iri.clone())],
                                    ORIGIN,
                                )
                                .map_err(|error| error.to_string())?;
                        }
                    }

                    if message.media.is_some()
                        && crate::owl::get_iri_property(
                            conn,
                            &message_iri,
                            "foundation:whatsappMessageAttachment",
                        )
                        .map_err(|error| error.to_string())?
                        .is_none()
                        && crate::owl::get_literal_property(
                            conn,
                            &message_iri,
                            "foundation:whatsappMessageMediaStatus",
                        )
                        .map_err(|error| error.to_string())?
                        .is_none()
                    {
                        ensure_message_literal(
                            conn,
                            &message_iri,
                            "foundation:whatsappMessageMediaStatus",
                            "pending_download",
                        )?;
                    }

                    if message.extraction_status != "control" {
                        enqueue_whatsapp_source_item(
                            conn,
                            &message_iri,
                            &message.conversation_key,
                            message_exists,
                        )?;
                    }
                }
                crate::core_ontology::whatsapp::increment_imported_message_count(conn, persisted)?;
                Ok(persisted.to_string())
            });
            let execution = write_started.elapsed();
            if let Ok(mut timing) = timing_for_write.lock() {
                *timing = Some((queue_wait, execution, conversation_ensure_time));
            }
            result
        })
        .await?;
    let measured = timing.lock().ok().and_then(|timing| *timing);
    if let Some((queue_wait, execution, conversation_ensure_time)) = measured {
        if queue_wait >= std::time::Duration::from_millis(250)
            || execution >= std::time::Duration::from_millis(250)
        {
            crate::commands::log_backend(
                "warn",
                &format!(
                    "[whatsapp] persist chunk messages={chunk_message_count} queue_wait_ms={} transaction_ms={} ensure_conversation_ms={}",
                    queue_wait.as_millis(),
                    execution.as_millis(),
                    conversation_ensure_time.as_millis(),
                ),
            );
        }
    }
    written
        .parse()
        .map_err(|error| format!("Invalid persisted WhatsApp count: {error}"))
}

pub async fn persist_whatsapp_statuses(
    executor: &DbExecutor,
    statuses: Vec<IncomingWhatsAppStatus>,
) -> Result<usize, String> {
    if statuses.is_empty() {
        return Ok(0);
    }
    let mut raw_payloads = std::collections::HashMap::new();
    for status in &statuses {
        let Some(bytes) = status.raw_payload.as_deref() else {
            continue;
        };
        let digest = crate::files::sha256_hex(bytes);
        let file_name = format!("whatsapp_status_{digest}.pb");
        let path = crate::paths::attachments_dir().join(&file_name);
        tokio::fs::create_dir_all(crate::paths::attachments_dir())
            .await
            .map_err(|error| {
                format!("Could not create WhatsApp status payload directory: {error}")
            })?;
        if tokio::fs::metadata(&path).await.is_err() {
            let temporary = path.with_extension("pb.tmp");
            tokio::fs::write(&temporary, bytes)
                .await
                .map_err(|error| format!("Could not stage WhatsApp status payload: {error}"))?;
            tokio::fs::rename(&temporary, &path)
                .await
                .map_err(|error| format!("Could not persist WhatsApp status payload: {error}"))?;
        }
        let size = tokio::fs::metadata(&path)
            .await
            .map_err(|error| format!("Could not inspect WhatsApp status payload: {error}"))?
            .len() as i64;
        raw_payloads.insert(
            status.status_key.clone(),
            StagedWhatsAppPayload {
                iri: stable_iri("File", &digest),
                file_name,
                stored_path: crate::paths::to_portable_path(&path),
                hash: digest,
                size,
            },
        );
    }
    let encoded = executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                crate::core_ontology::whatsapp::ensure_session(conn)?;
                let status_value = crate::core_ontology::status::resolve_active_status(conn)?;
                let phone_index = build_person_phone_index(conn)?;
                let mut author_cache: std::collections::HashMap<String, (String, String)> =
                    std::collections::HashMap::new();
                let mut persisted = 0usize;
                for publication in statuses {
                    if publication.status_key.trim().is_empty() {
                        continue;
                    }
                    let status_iri = stable_iri("WhatsAppStatus", &publication.status_key);
                    let author_cache_key = format!(
                        "{}|{}",
                        publication.author_is_self, publication.author_identity
                    );
                    let (author_iri, author_name) =
                        if let Some(person) = author_cache.get(&author_cache_key) {
                            person.clone()
                        } else {
                            let person = ensure_sender_person(
                                conn,
                                &publication.author_identity,
                                publication.author_name.as_deref(),
                                publication.author_is_self,
                                &phone_index,
                            )?;
                            author_cache.insert(author_cache_key, person.clone());
                            person
                        };
                    let timestamp =
                        chrono::DateTime::from_timestamp(publication.timestamp_seconds, 0)
                            .unwrap_or_else(chrono::Utc::now)
                            .to_rfc3339();
                    let date_label =
                        chrono::DateTime::from_timestamp(publication.timestamp_seconds, 0)
                            .map(|date| date.format("%Y-%m-%d %H:%M").to_string())
                            .unwrap_or_else(|| "data desconhecida".to_string());
                    let label = format!("Status de {author_name} · {date_label}");
                    let exists = crate::owl::Individual::get(conn, &status_iri)
                        .map_err(|error| error.to_string())?
                        .is_some();
                    let entity = crate::owl::Individual::new(&status_iri);
                    if !exists {
                        entity
                            .assert_without_icon(conn, "foundation:WhatsAppStatus", &label, ORIGIN)
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                "foundation:hasStatus",
                                vec![Object::Iri(status_value.clone())],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                    }
                    ensure_message_reference(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusSession",
                        crate::core_ontology::whatsapp::SESSION_IRI,
                    )?;
                    ensure_status_literal(conn, &status_iri, "rdfs:label", &label)?;
                    ensure_status_literal(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusKey",
                        &publication.status_key,
                    )?;
                    ensure_status_literal(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusContent",
                        &publication.content,
                    )?;
                    ensure_status_literal(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusPayloadType",
                        &publication.payload_type,
                    )?;
                    if let Some(media_type) = publication.media_type.as_deref() {
                        ensure_status_literal(
                            conn,
                            &status_iri,
                            "foundation:whatsappStatusMediaType",
                            media_type,
                        )?;
                    }
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappStatusPublishedAt",
                            vec![Object::DateTime(timestamp)],
                            ORIGIN,
                        )
                        .map_err(|error| error.to_string())?;
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappStatusAuthor",
                            vec![Object::Iri(author_iri)],
                            ORIGIN,
                        )
                        .map_err(|error| error.to_string())?;
                    ensure_status_literal(
                        conn,
                        &status_iri,
                        "foundation:whatsappStatusMediaStatus",
                        if publication.media.is_some() {
                            "pending"
                        } else {
                            "none"
                        },
                    )?;
                    if let Some(payload) = raw_payloads.get(&publication.status_key) {
                        crate::files::assert_file_individual(
                            conn,
                            &crate::files::FileMetadata {
                                iri: &payload.iri,
                                class_iri: "foundation:File",
                                icon: "data_object",
                                file_name: &payload.file_name,
                                stored_path: &payload.stored_path,
                                size: payload.size,
                                hash: &payload.hash,
                                mime_type: "application/x-protobuf",
                                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                                origin: ORIGIN,
                            },
                        )?;
                        entity
                            .add_property(
                                conn,
                                "foundation:whatsappStatusRawPayload",
                                vec![Object::Iri(payload.iri.clone())],
                                ORIGIN,
                            )
                            .map_err(|error| error.to_string())?;
                    }
                    persisted += 1;
                }
                Ok(persisted.to_string())
            })
        })
        .await?;
    encoded
        .parse()
        .map_err(|error| format!("Invalid persisted WhatsApp status count: {error}"))
}

fn ensure_status_literal(
    conn: &mut crate::owl::Connection,
    subject: &str,
    property: &str,
    value: &str,
) -> Result<(), String> {
    if crate::owl::get_literal_property(conn, subject, property)
        .map_err(|error| error.to_string())?
        .as_deref()
        == Some(value)
    {
        return Ok(());
    }
    crate::owl::Individual::new(subject)
        .add_property(
            conn,
            property,
            vec![Object::Literal {
                value: value.to_string(),
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            ORIGIN,
        )
        .map_err(|error| error.to_string())
}

fn apply_whatsapp_control_message(
    conn: &mut crate::owl::Connection,
    message: &IncomingWhatsAppMessage,
    active_status: &str,
    phone_index: &std::collections::HashMap<String, Option<String>>,
) -> Result<(), String> {
    let Some(raw) = message.raw_payload.as_deref() else {
        return Ok(());
    };
    let raw = whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(raw)
        .map_err(|error| format!("Could not decode WhatsApp protocol event: {error}"))?;
    let Some(protocol) = raw.protocol_message.as_option() else {
        return Ok(());
    };
    use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type;
    match protocol.r#type {
        Some(Type::MESSAGE_EDIT) => apply_whatsapp_message_edit(conn, protocol),
        Some(Type::GROUP_MEMBER_LABEL_CHANGE) => {
            let Some(group_key) = protocol
                .key
                .as_option()
                .and_then(|key| key.remote_jid.as_deref())
                .filter(|key| key.ends_with("@g.us"))
            else {
                return Ok(());
            };
            let Some(member_key) = protocol
                .key
                .as_option()
                .and_then(|key| key.participant.as_deref())
            else {
                return Ok(());
            };
            let label = protocol
                .member_label
                .as_option()
                .and_then(|label| label.label.as_deref())
                .map(str::trim)
                .filter(|label| !label.is_empty());
            let group_iri = stable_iri("WhatsAppConversation", group_key);
            let existing_group =
                crate::owl::Individual::get(conn, &group_iri).map_err(|error| error.to_string())?;
            if existing_group.is_none() && label.is_none() {
                return Ok(());
            }
            if existing_group.is_none() {
                ensure_conversation(conn, group_key, None, active_status)?;
            }
            let (person_iri, _) = ensure_sender_person(conn, member_key, None, false, phone_index)?;
            let membership_iri = stable_iri(
                "WhatsAppGroupMembership",
                &format!("{group_iri}|{person_iri}"),
            );
            let membership = crate::owl::Individual::new(&membership_iri);
            let existing_membership = crate::owl::Individual::get(conn, &membership_iri)
                .map_err(|error| error.to_string())?
                .is_some();
            if !existing_membership && label.is_none() {
                return Ok(());
            }
            if !existing_membership {
                membership
                    .assert_without_icon(
                        conn,
                        "foundation:WhatsAppGroupMembership",
                        label.unwrap(),
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                membership
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri(active_status.to_string())],
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
            }
            let label_timestamp = protocol
                .member_label
                .as_option()
                .and_then(|label| label.label_timestamp)
                .and_then(whatsapp_seconds_to_millis);
            if let (Some(incoming_ms), Some(existing)) = (
                label_timestamp,
                crate::owl::get_literal_property(
                    conn,
                    &membership_iri,
                    "foundation:whatsappGroupMembershipLabelUpdatedAt",
                )
                .map_err(|error| error.to_string())?,
            ) {
                if chrono::DateTime::parse_from_rfc3339(&existing)
                    .ok()
                    .is_some_and(|existing| existing.timestamp_millis() >= incoming_ms)
                {
                    return Ok(());
                }
            }
            ensure_message_reference(
                conn,
                &membership_iri,
                "foundation:whatsappGroupMembershipGroup",
                &group_iri,
            )?;
            ensure_message_reference(
                conn,
                &membership_iri,
                "foundation:whatsappGroupMembershipPerson",
                &person_iri,
            )?;
            apply_membership_display_label(conn, &membership_iri, &person_iri, label)?;
            if let Some(timestamp_ms) = label_timestamp {
                let timestamp = chrono::DateTime::from_timestamp_millis(timestamp_ms)
                    .ok_or_else(|| "WhatsApp group label timestamp is out of range".to_string())?;
                ensure_message_datetime(
                    conn,
                    &membership_iri,
                    "foundation:whatsappGroupMembershipLabelUpdatedAt",
                    &timestamp.to_rfc3339(),
                )?;
            }
            let old_label = crate::owl::get_literal_property(conn, &membership_iri, "rdfs:label")
                .map_err(|error| error.to_string())?;
            let desired_label = if let Some(label) = label {
                label.to_string()
            } else {
                crate::owl::get_literal_property(conn, &person_iri, "foundation:name")
                    .map_err(|error| error.to_string())?
                    .unwrap_or_else(|| "Contato".to_string())
            };
            if old_label.as_deref() != Some(desired_label.as_str()) {
                membership
                    .add_property(
                        conn,
                        "rdfs:label",
                        vec![Object::Literal {
                            value: desired_label,
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        }
        // REVOKE is deliberately ignored: WhatsApp's control notice does not
        // erase the original user-authored content from the local transcript.
        _ => Ok(()),
    }
}

fn apply_membership_display_label(
    conn: &mut crate::owl::Connection,
    membership_iri: &str,
    person_iri: &str,
    label: Option<&str>,
) -> Result<(), String> {
    if let Some(label) = label {
        ensure_message_literal(
            conn,
            membership_iri,
            "foundation:whatsappGroupMembershipDisplayName",
            label,
        )?;
    } else {
        crate::owl::Individual::clear_property(
            conn,
            membership_iri,
            "foundation:whatsappGroupMembershipDisplayName",
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    }
    let fallback = crate::owl::get_literal_property(conn, person_iri, "foundation:name")
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| "Contato".to_string());
    let desired = label.unwrap_or(&fallback);
    if crate::owl::get_literal_property(conn, membership_iri, "rdfs:label")
        .map_err(|error| error.to_string())?
        .as_deref()
        != Some(desired)
    {
        crate::owl::Individual::new(membership_iri)
            .add_property(
                conn,
                "rdfs:label",
                vec![Object::Literal {
                    value: desired.to_string(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn apply_whatsapp_message_edit(
    conn: &mut crate::owl::Connection,
    protocol: &whatsapp_rust::waproto::whatsapp::message::ProtocolMessage,
) -> Result<(), String> {
    let Some(target) = protocol.key.as_option() else {
        return Ok(());
    };
    let (Some(conversation_key), Some(message_id), Some(edit_timestamp_ms)) = (
        target.remote_jid.as_deref(),
        target.id.as_deref(),
        protocol.timestamp_ms,
    ) else {
        return Ok(());
    };
    if message_id.is_empty() || edit_timestamp_ms <= 0 {
        return Ok(());
    }
    let from_me = target.from_me.unwrap_or(false);
    let mut sender_keys = if from_me {
        vec!["self".to_string()]
    } else {
        Vec::new()
    };
    if let Some(participant) = target.participant.as_deref() {
        sender_keys.push(participant.to_string());
    } else if !from_me && !conversation_key.ends_with("@g.us") {
        sender_keys.push(conversation_key.to_string());
    }
    if sender_keys.is_empty() {
        return Ok(());
    }
    for sender_key in sender_keys.clone() {
        let canonical = canonical_whatsapp_participant_key(conn, &sender_key)?;
        sender_keys.push(canonical);
    }
    sender_keys.sort();
    sender_keys.dedup();
    let conversation_iri = stable_iri("WhatsAppConversation", conversation_key);
    let Some(message_iri) = find_unique_message_edit_target(
        conn,
        &sender_keys,
        message_id,
        from_me,
        &conversation_iri,
    )?
    else {
        // The edit can arrive before its original during history replay. It is
        // intentionally not synthesized as a new message; a subsequent replay
        // will apply it after the original has been persisted.
        return Ok(());
    };
    let edit_at = chrono::DateTime::from_timestamp_millis(edit_timestamp_ms)
        .ok_or_else(|| "WhatsApp edit timestamp is out of range".to_string())?;
    if let Some(existing) =
        crate::owl::get_literal_property(conn, &message_iri, "foundation:whatsappMessageEditedAt")
            .map_err(|error| error.to_string())?
    {
        if chrono::DateTime::parse_from_rfc3339(&existing)
            .ok()
            .is_some_and(|existing| existing.timestamp_millis() >= edit_timestamp_ms)
        {
            return Ok(());
        }
    }
    let Some(edited_message) = protocol.edited_message.as_option() else {
        return Ok(());
    };
    let edited_message = edited_message.get_base_message();
    let content = edited_message
        .text_content()
        .or_else(|| edited_message.get_caption())
        .unwrap_or_default();
    if content.trim().is_empty() {
        return Ok(());
    }
    ensure_message_content(conn, &message_iri, content)?;
    ensure_message_datetime(
        conn,
        &message_iri,
        "foundation:whatsappMessageEditedAt",
        &edit_at.to_rfc3339(),
    )?;
    let sender_iri =
        crate::owl::get_iri_property(conn, &message_iri, "foundation:whatsappMessageSender")
            .map_err(|error| error.to_string())?;
    let sender_name = sender_iri
        .as_deref()
        .map(|iri| crate::owl::get_literal_property(conn, iri, "foundation:name"))
        .transpose()
        .map_err(|error| error.to_string())?
        .flatten()
        .unwrap_or_else(|| "Contato".to_string());
    let label = whatsapp_message_label(&sender_name, content);
    if crate::owl::get_literal_property(conn, &message_iri, "rdfs:label")
        .map_err(|error| error.to_string())?
        .as_deref()
        != Some(label.as_str())
    {
        crate::owl::Individual::new(&message_iri)
            .add_property(
                conn,
                "rdfs:label",
                vec![Object::Literal {
                    value: label,
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn whatsapp_seconds_to_millis(timestamp_seconds: i64) -> Option<i64> {
    (timestamp_seconds > 0)
        .then(|| timestamp_seconds.checked_mul(1000))
        .flatten()
}

fn find_unique_message_edit_target(
    conn: &crate::owl::Connection,
    sender_keys: &[String],
    message_id: &str,
    from_me: bool,
    conversation_iri: &str,
) -> Result<Option<String>, String> {
    let mut candidates_found = std::collections::HashSet::new();
    for sender_key in sender_keys {
        let source_key = format!("{message_id}|{sender_key}|{from_me}");
        for triple in crate::owl::query_by_predicate_literal_value(
            conn,
            "foundation:whatsappMessageKey",
            &source_key,
        )
        .map_err(|error| error.to_string())?
        .triples
        {
            if crate::owl::get_iri_property(
                conn,
                &triple.subject,
                "foundation:whatsappMessageConversation",
            )
            .map_err(|error| error.to_string())?
            .as_deref()
                == Some(conversation_iri)
            {
                candidates_found.insert(triple.subject);
            }
        }
    }
    Ok((candidates_found.len() == 1)
        .then(|| candidates_found.into_iter().next())
        .flatten())
}

#[derive(Clone)]
struct StagedWhatsAppPayload {
    iri: String,
    file_name: String,
    stored_path: String,
    hash: String,
    size: i64,
}

fn ensure_message_literal(
    conn: &mut crate::owl::Connection,
    subject: &str,
    property: &str,
    value: &str,
) -> Result<(), String> {
    if crate::owl::get_literal_property(conn, subject, property)
        .map_err(|error| error.to_string())?
        .as_deref()
        == Some(value)
    {
        return Ok(());
    }
    crate::owl::Individual::new(subject)
        .add_property(
            conn,
            property,
            vec![Object::Literal {
                value: value.to_string(),
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            ORIGIN,
        )
        .map_err(|error| error.to_string())
}

fn enqueue_whatsapp_source_item(
    conn: &mut crate::owl::Connection,
    message_iri: &str,
    conversation_key: &str,
    source_previously_persisted: bool,
) -> Result<bool, String> {
    let conversation_iri = stable_iri("WhatsAppConversation", conversation_key);
    let conversation_label =
        crate::owl::get_literal_property(conn, &conversation_iri, "rdfs:label")
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| "Conversa do WhatsApp".to_string());
    let stable_key = if source_previously_persisted {
        let existing_items = crate::owl::query_by_predicate_object(
            conn,
            "foundation:ingestionSourceEntity",
            message_iri,
        )
        .map_err(|error| error.to_string())?;
        let mut existing_stable_key = None;
        for item in existing_items.triples {
            if let Some(key) = crate::owl::get_literal_property(
                conn,
                &item.subject,
                "foundation:ingestionStableKey",
            )
            .map_err(|error| error.to_string())?
            {
                existing_stable_key = Some(key);
                break;
            }
        }
        existing_stable_key.unwrap_or_else(|| message_iri.to_string())
    } else {
        message_iri.to_string()
    };
    crate::core_ontology::ingestion::enqueue_source_item_with_context(
        conn,
        "whatsapp",
        conversation_key,
        message_iri,
        &stable_key,
        Some((&conversation_iri, &conversation_label)),
    )
}

fn ensure_message_reference(
    conn: &mut crate::owl::Connection,
    subject: &str,
    property: &str,
    value: &str,
) -> Result<(), String> {
    if crate::owl::get_iri_property(conn, subject, property)
        .map_err(|error| error.to_string())?
        .as_deref()
        == Some(value)
    {
        return Ok(());
    }
    crate::owl::Individual::new(subject)
        .add_property(conn, property, vec![Object::Iri(value.to_string())], ORIGIN)
        .map_err(|error| error.to_string())
}

fn ensure_message_datetime(
    conn: &mut crate::owl::Connection,
    subject: &str,
    property: &str,
    value: &str,
) -> Result<(), String> {
    if crate::owl::get_literal_property(conn, subject, property)
        .map_err(|error| error.to_string())?
        .as_deref()
        == Some(value)
    {
        return Ok(());
    }
    crate::owl::Individual::new(subject)
        .add_property(
            conn,
            property,
            vec![Object::Literal {
                value: value.to_string(),
                datatype: Some("xsd:dateTime".into()),
                language: None,
            }],
            ORIGIN,
        )
        .map_err(|error| error.to_string())
}

fn ensure_conversation_last_activity(
    conn: &mut crate::owl::Connection,
    conversation_iri: &str,
    candidate: &str,
) -> Result<(), String> {
    let candidate_time = chrono::DateTime::parse_from_rfc3339(candidate)
        .map_err(|error| format!("Invalid WhatsApp message timestamp: {error}"))?;
    let current = crate::owl::get_literal_property(
        conn,
        conversation_iri,
        "foundation:whatsappConversationLastActivity",
    )
    .map_err(|error| error.to_string())?;
    let should_update = current
        .as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .is_none_or(|current_time| candidate_time > current_time);
    if should_update {
        ensure_message_datetime(
            conn,
            conversation_iri,
            "foundation:whatsappConversationLastActivity",
            candidate,
        )?;
    }
    Ok(())
}

fn ensure_message_content(
    conn: &mut crate::owl::Connection,
    subject: &str,
    content: &str,
) -> Result<(), String> {
    let existing =
        crate::owl::query_by_entity_predicate(conn, subject, "foundation:whatsappMessageContent")
            .map_err(|error| error.to_string())?
            .triples;
    let obsolete = existing
        .into_iter()
        .filter(|triple| {
            triple.object.as_literal().is_some_and(|value| {
                value.starts_with("[Conteúdo WhatsApp")
                    && (content.trim().is_empty() || value != content)
            })
        })
        .collect::<Vec<_>>();
    if !obsolete.is_empty() {
        crate::owl::retract_raw_triples(conn, &obsolete, ORIGIN)
            .map_err(|error| error.to_string())?;
    }
    if content.trim().is_empty() {
        return Ok(());
    }
    ensure_message_literal(conn, subject, "foundation:whatsappMessageContent", content)
}

fn ensure_sender_person(
    conn: &mut crate::owl::Connection,
    sender_key: &str,
    supplied_name: Option<&str>,
    is_self: bool,
    phone_index: &std::collections::HashMap<String, Option<String>>,
) -> Result<(String, String), String> {
    if is_self || sender_key == "self" {
        let name = crate::owl::get_literal_property(conn, "foundation:ThisUser", "foundation:name")
            .map_err(|error| error.to_string())?
            .or_else(|| {
                crate::owl::get_literal_property(conn, "foundation:ThisUser", "rdfs:label")
                    .ok()
                    .flatten()
            })
            .unwrap_or_else(|| "Você".to_string());
        return Ok(("foundation:ThisUser".to_string(), name));
    }

    let source_key = sender_key.trim();
    if source_key.is_empty() {
        return Err("WhatsApp message has no sender identity".to_string());
    }
    let participant_key = canonical_whatsapp_participant_key(conn, source_key)?;
    let candidates = [
        stable_iri("WhatsAppPerson", &participant_key),
        stable_iri("WhatsAppPerson", source_key),
    ];
    let mut matched_person = None;
    for candidate in candidates {
        if crate::owl::Individual::get(conn, &candidate)
            .map_err(|error| error.to_string())?
            .is_some()
        {
            matched_person = Some(candidate);
            break;
        }
    }
    if matched_person.is_none() {
        if let Some(phone) = whatsapp_phone_digits(&participant_key) {
            matched_person = phone_index.get(&phone).cloned().flatten();
        }
    }

    let person_iri = if let Some(person_iri) = matched_person {
        let current_keys = crate::owl::get_all_literal_properties(
            conn,
            &person_iri,
            "foundation:whatsappParticipantKey",
        )
        .map_err(|error| error.to_string())?;
        for key in [participant_key.as_str(), source_key] {
            if current_keys.iter().any(|existing| existing == key) {
                continue;
            }
            crate::owl::Individual::new(&person_iri)
                .append_property(
                    conn,
                    "foundation:whatsappParticipantKey",
                    vec![Object::Literal {
                        value: key.to_string(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        person_iri
    } else {
        let person_iri = stable_iri("WhatsAppPerson", &participant_key);
        let name = supplied_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .or_else(|| {
                whatsapp_phone_digits(&participant_key).map(|digits| format!("Contato +{digits}"))
            })
            .unwrap_or_else(|| {
                if source_key.starts_with("unidentified:") {
                    "Remetente não identificado".to_string()
                } else {
                    "Contato do WhatsApp".to_string()
                }
            });
        let person = crate::owl::Individual::new(&person_iri);
        person
            .assert_without_icon(conn, "foundation:Person", &name, ORIGIN)
            .map_err(|error| error.to_string())?;
        let living_status = resolve_person_living_status(conn)?;
        person
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri(living_status)],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        person
            .add_property(
                conn,
                "foundation:name",
                vec![Object::Literal {
                    value: name.clone(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        let keys = if source_key == participant_key {
            vec![participant_key.as_str()]
        } else {
            vec![participant_key.as_str(), source_key]
        };
        for key in keys {
            person
                .append_property(
                    conn,
                    "foundation:whatsappParticipantKey",
                    vec![Object::Literal {
                        value: key.to_string(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        return Ok((person_iri, name));
    };

    let current_name = crate::owl::get_literal_property(conn, &person_iri, "foundation:name")
        .map_err(|error| error.to_string())?
        .or_else(|| {
            crate::owl::get_literal_property(conn, &person_iri, "rdfs:label")
                .ok()
                .flatten()
        });
    let supplied_name = supplied_name.map(str::trim).filter(|name| !name.is_empty());
    let is_generated_placeholder = current_name.as_deref().is_some_and(|name| {
        name == "Contato do WhatsApp"
            || name == "Remetente não identificado"
            || name.starts_with("Contato +")
    });
    let name = if is_generated_placeholder {
        if let Some(supplied_name) = supplied_name {
            crate::owl::replace_all_property_literals(
                conn,
                &person_iri,
                "foundation:name",
                &[supplied_name],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
            let old_labels = crate::owl::query_by_entity_predicate(conn, &person_iri, "rdfs:label")
                .map_err(|error| error.to_string())?
                .triples;
            crate::owl::retract_raw_triples(conn, &old_labels, ORIGIN)
                .map_err(|error| error.to_string())?;
            crate::owl::assert_raw_triples_with_tx(
                conn,
                &[Triple::new(
                    &person_iri,
                    "rdfs:label",
                    Object::Literal {
                        value: supplied_name.to_string(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                )],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
            supplied_name.to_string()
        } else {
            current_name.unwrap_or_else(|| "Contato do WhatsApp".to_string())
        }
    } else {
        current_name
            .or_else(|| supplied_name.map(str::to_string))
            .unwrap_or_else(|| "Contato do WhatsApp".to_string())
    };
    Ok((person_iri, name))
}

fn canonical_whatsapp_participant_key(
    conn: &crate::owl::Connection,
    source_key: &str,
) -> Result<String, String> {
    if whatsapp_phone_digits(source_key).is_some() {
        return Ok(source_key.to_string());
    }
    let Some(lid) = source_key
        .split('@')
        .next()
        .filter(|_| source_key.contains("@lid"))
        .map(|user| user.split(':').next().unwrap_or(user))
    else {
        return Ok(source_key.to_string());
    };
    let subject = protocol_storage_subject("lid_mapping", lid);
    let records = crate::owl::query_by_entity_predicate(conn, &subject, PREDICATE)
        .map_err(|error| error.to_string())?
        .triples;
    for record in records {
        let Some(raw) = record.object.as_literal() else {
            continue;
        };
        let Ok(stored) = serde_json::from_str::<StoredValue<LidPnMappingEntry>>(&raw) else {
            continue;
        };
        if stored.namespace == "lid_mapping"
            && (stored.key == lid || stored.value.lid == lid)
            && !stored.value.phone_number.is_empty()
        {
            return Ok(format!("{}@s.whatsapp.net", stored.value.phone_number));
        }
    }
    Ok(source_key.to_string())
}

fn protocol_storage_subject(namespace: &str, key: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(namespace.as_bytes());
    digest.update([0]);
    digest.update(key.as_bytes());
    let encoded = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("foundation:WhatsAppStorage_{encoded}")
}

fn resolve_person_living_status(conn: &crate::owl::Connection) -> Result<String, String> {
    let matches = crate::owl::Class::get_instances(conn, "foundation:Status")
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|status_iri| {
            crate::owl::get_literal_property(conn, status_iri, "rdfs:label")
                .ok()
                .flatten()
                .as_deref()
                == Some("Vivo")
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [status] => Ok(status.clone()),
        [] => Err("Ontology has no Person status labeled 'Vivo'".to_string()),
        _ => Err("Ontology has multiple Person statuses labeled 'Vivo'".to_string()),
    }
}

fn whatsapp_phone_digits(identifier: &str) -> Option<String> {
    let user = identifier.split('@').next()?;
    if identifier.contains("@lid") || user.is_empty() {
        return None;
    }
    if identifier.contains('@')
        && !identifier.ends_with("@s.whatsapp.net")
        && !identifier.ends_with("@c.us")
    {
        return None;
    }
    let number = user.split(':').next().unwrap_or(user);
    if !number.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    let digits = number
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    (digits.len() >= 7).then_some(digits)
}

fn ontology_phone_digits(
    conn: &crate::owl::Connection,
    phone_iri: &str,
) -> Result<Option<String>, String> {
    let country = crate::owl::get_literal_property(conn, phone_iri, "foundation:countryCode")
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let area = crate::owl::get_literal_property(conn, phone_iri, "foundation:areaCode")
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let local = crate::owl::get_literal_property(conn, phone_iri, "foundation:localPhoneNumber")
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let digits = format!("{country}{area}{local}")
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    Ok((!digits.is_empty()).then_some(digits))
}

fn build_person_phone_index(
    conn: &crate::owl::Connection,
) -> Result<std::collections::HashMap<String, Option<String>>, String> {
    let phone_iris = crate::owl::Class::get_instances(conn, "foundation:PhoneNumber")
        .map_err(|error| error.to_string())?;
    let mut candidates: std::collections::HashMap<String, std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    for phone_iri in phone_iris {
        let Some(phone) = ontology_phone_digits(conn, &phone_iri)? else {
            continue;
        };
        let owners =
            crate::owl::query_by_predicate_object(conn, "foundation:hasPhoneNumber", &phone_iri)
                .map_err(|error| error.to_string())?
                .triples;
        for owner in owners {
            if crate::owl::is_instance_of(conn, &owner.subject, "foundation:Person") {
                candidates
                    .entry(phone.clone())
                    .or_default()
                    .insert(owner.subject);
            }
        }
    }
    Ok(candidates
        .into_iter()
        .map(|(phone, owners)| {
            let owner = (owners.len() == 1)
                .then(|| owners.into_iter().next())
                .flatten();
            (phone, owner)
        })
        .collect())
}

fn whatsapp_message_label(sender_name: &str, content: &str) -> String {
    let preview = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let preview = preview.chars().take(72).collect::<String>();
    if preview.is_empty() {
        format!("Mensagem de {sender_name}")
    } else {
        format!("{sender_name}: {preview}")
    }
}

pub(crate) fn migrate_legacy_message_senders(
    conn: &mut crate::owl::Connection,
) -> Result<(), String> {
    let messages = crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
        .map_err(|error| error.to_string())?;
    let mut sender_cache: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let phone_index = build_person_phone_index(conn)?;
    let active_status = crate::core_ontology::status::resolve_active_status(conn)?;
    for message_iri in messages {
        let sender_values = crate::owl::query_by_entity_predicate(
            conn,
            &message_iri,
            "foundation:whatsappMessageSender",
        )
        .map_err(|error| error.to_string())?
        .triples;
        for sender_fact in sender_values {
            let Some(sender_key) = sender_fact.object.as_literal() else {
                continue;
            };
            let (sender_person_iri, sender_name) =
                if let Some(person) = sender_cache.get(&sender_key) {
                    person.clone()
                } else {
                    let person = ensure_sender_person(
                        conn,
                        &sender_key,
                        None,
                        sender_key == "self",
                        &phone_index,
                    )?;
                    sender_cache.insert(sender_key.clone(), person.clone());
                    person
                };
            crate::owl::retract_raw_triples(
                conn,
                &[Triple::new(
                    &message_iri,
                    "foundation:whatsappMessageSender",
                    sender_fact.object,
                )],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
            crate::owl::assert_raw_triples_with_tx(
                conn,
                &[Triple::new(
                    &message_iri,
                    "foundation:whatsappMessageSender",
                    Object::Iri(sender_person_iri),
                )],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;

            let content = crate::owl::get_literal_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageContent",
            )
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
            let label = whatsapp_message_label(&sender_name, &content);
            let old_labels =
                crate::owl::query_by_entity_predicate(conn, &message_iri, "rdfs:label")
                    .map_err(|error| error.to_string())?
                    .triples;
            crate::owl::retract_raw_triples(conn, &old_labels, ORIGIN)
                .map_err(|error| error.to_string())?;
            crate::owl::assert_raw_triples_with_tx(
                conn,
                &[Triple::new(
                    &message_iri,
                    "rdfs:label",
                    Object::Literal {
                        value: label,
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                )],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        }

        let conversation_iri = crate::owl::get_iri_property(
            conn,
            &message_iri,
            "foundation:whatsappMessageConversation",
        )
        .map_err(|error| error.to_string())?;
        if let Some(conversation_iri) = conversation_iri.as_deref() {
            let conversation_key = crate::owl::get_literal_property(
                conn,
                conversation_iri,
                "foundation:whatsappConversationKey",
            )
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
            if !conversation_key.is_empty() {
                ensure_conversation(conn, &conversation_key, None, &active_status)?;
            }
        }

        let existing_recipient = crate::owl::query_by_entity_predicate(
            conn,
            &message_iri,
            "foundation:whatsappMessageRecipient",
        )
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .find_map(|triple| triple.object.as_iri().map(str::to_string));
        if existing_recipient.is_none() {
            if let Some(conversation_iri) = conversation_iri {
                let conversation_key = crate::owl::get_literal_property(
                    conn,
                    &conversation_iri,
                    "foundation:whatsappConversationKey",
                )
                .map_err(|error| error.to_string())?
                .unwrap_or_default();
                let message_key = crate::owl::get_literal_property(
                    conn,
                    &message_iri,
                    "foundation:whatsappMessageKey",
                )
                .map_err(|error| error.to_string())?
                .unwrap_or_default();
                let is_from_me = message_key.rsplit('|').next() == Some("true");
                let is_group = conversation_key.ends_with("@g.us");
                let recipient_iri = if is_group {
                    conversation_iri
                } else if is_from_me {
                    let (person_iri, _) =
                        ensure_sender_person(conn, &conversation_key, None, false, &phone_index)?;
                    person_iri
                } else {
                    "foundation:ThisUser".to_string()
                };
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[Triple::new(
                        &message_iri,
                        "foundation:whatsappMessageRecipient",
                        Object::Iri(recipient_iri),
                    )],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(())
}

pub(crate) fn remove_redundant_conversation_message_links(
    conn: &mut crate::owl::Connection,
) -> Result<usize, String> {
    let redundant_links =
        crate::owl::query_by_predicate(conn, "foundation:whatsappConversationMessages")
            .map_err(|error| error.to_string())?
            .triples;
    let count = redundant_links.len();
    if count > 0 {
        crate::owl::retract_raw_triples(conn, &redundant_links, ORIGIN)
            .map_err(|error| error.to_string())?;
    }
    Ok(count)
}

pub async fn persist_whatsapp_media_attachment(
    executor: &DbExecutor,
    message: &IncomingWhatsAppMessage,
    media: &IncomingWhatsAppMedia,
    bytes: Vec<u8>,
) -> Result<String, String> {
    let digest = crate::files::sha256_hex(&bytes);
    let extension = media
        .file_name()
        .and_then(|name| std::path::Path::new(name).extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .or_else(|| extension_for_mime(media.mime_type()).map(str::to_string))
        .unwrap_or_else(|| "bin".to_string());
    let file_name = media
        .file_name()
        .map(crate::files::sanitize_filename)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("whatsapp_media.{}", extension));
    let file_name = if std::path::Path::new(&file_name).extension().is_none() {
        format!("{file_name}.{extension}")
    } else {
        file_name
    };
    let storage_name = format!("whatsapp_{}_{}", &digest[7..19], extension);
    let absolute_path = crate::paths::attachments_dir().join(&storage_name);
    tokio::fs::create_dir_all(crate::paths::attachments_dir())
        .await
        .map_err(|error| format!("Could not create WhatsApp attachment directory: {error}"))?;
    if tokio::fs::metadata(&absolute_path).await.is_err() {
        tokio::fs::write(&absolute_path, bytes)
            .await
            .map_err(|error| format!("Could not persist WhatsApp media: {error}"))?;
    }

    let message_identity = format!("{}|{}", message.conversation_key, message.message_key);
    let message_iri = stable_iri("WhatsAppMessage", &message_identity);
    let file_iri = stable_iri("File", &digest);
    let stored_path = crate::paths::to_portable_path(&absolute_path);
    let mime_type = media.mime_type().to_string();
    let size = tokio::fs::metadata(&absolute_path)
        .await
        .map_err(|error| format!("Could not inspect persisted WhatsApp media: {error}"))?
        .len() as i64;
    let file_hash = digest.clone();
    let stored_path_for_write = stored_path.clone();
    let mime_for_write = mime_type.clone();
    let file_name_for_write = file_name.clone();
    let conversation_key_for_write = message.conversation_key.clone();
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                crate::files::assert_file_individual(
                    conn,
                    &crate::files::FileMetadata {
                        iri: &file_iri,
                        class_iri: "foundation:File",
                        icon: "attach_file",
                        file_name: &file_name_for_write,
                        stored_path: &stored_path_for_write,
                        size,
                        hash: &file_hash,
                        mime_type: &mime_for_write,
                        timestamp_ms: chrono::Utc::now().timestamp_millis(),
                        origin: "whatsapp_media",
                    },
                )?;
                crate::owl::Individual::new(&message_iri)
                    .add_property(
                        conn,
                        "foundation:whatsappMessageAttachment",
                        vec![Object::Iri(file_iri.clone())],
                        "whatsapp_media",
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(&message_iri)
                    .add_property(
                        conn,
                        "foundation:whatsappMessageMediaStatus",
                        vec![Object::Literal {
                            value: "downloaded".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_media",
                    )
                    .map_err(|error| error.to_string())?;
                enqueue_whatsapp_source_item(
                    conn,
                    &message_iri,
                    &conversation_key_for_write,
                    true,
                )?;
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(stored_path)
}

pub async fn persist_whatsapp_status_media_attachment(
    executor: &DbExecutor,
    status: &IncomingWhatsAppStatus,
    media: &IncomingWhatsAppMedia,
    bytes: Vec<u8>,
) -> Result<String, String> {
    let digest = crate::files::sha256_hex(&bytes);
    let extension = media
        .file_name()
        .and_then(|name| std::path::Path::new(name).extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .or_else(|| extension_for_mime(media.mime_type()).map(str::to_string))
        .unwrap_or_else(|| "bin".to_string());
    let file_name = media
        .file_name()
        .map(crate::files::sanitize_filename)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("whatsapp_status.{extension}"));
    let file_name = if std::path::Path::new(&file_name).extension().is_none() {
        format!("{file_name}.{extension}")
    } else {
        file_name
    };
    let storage_name = format!("whatsapp_{}_{}", &digest[7..19], extension);
    let absolute_path = crate::paths::attachments_dir().join(&storage_name);
    tokio::fs::create_dir_all(crate::paths::attachments_dir())
        .await
        .map_err(|error| format!("Could not create WhatsApp attachment directory: {error}"))?;
    if tokio::fs::metadata(&absolute_path).await.is_err() {
        tokio::fs::write(&absolute_path, bytes)
            .await
            .map_err(|error| format!("Could not persist WhatsApp status media: {error}"))?;
    }
    let status_iri = stable_iri("WhatsAppStatus", &status.status_key);
    let file_iri = stable_iri("File", &digest);
    let stored_path = crate::paths::to_portable_path(&absolute_path);
    let mime_type = media.mime_type().to_string();
    let size = tokio::fs::metadata(&absolute_path)
        .await
        .map_err(|error| format!("Could not inspect persisted WhatsApp status media: {error}"))?
        .len() as i64;
    let hash = digest;
    let path = stored_path.clone();
    let mime = mime_type.clone();
    let file_name_for_write = file_name.clone();
    let status_key = status.status_key.clone();
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                crate::files::assert_file_individual(
                    conn,
                    &crate::files::FileMetadata {
                        iri: &file_iri,
                        class_iri: "foundation:File",
                        icon: "attach_file",
                        file_name: &file_name_for_write,
                        stored_path: &path,
                        size,
                        hash: &hash,
                        mime_type: &mime,
                        timestamp_ms: chrono::Utc::now().timestamp_millis(),
                        origin: "whatsapp_status_media",
                    },
                )?;
                crate::owl::Individual::new(&status_iri)
                    .add_property(
                        conn,
                        "foundation:whatsappStatusAttachment",
                        vec![Object::Iri(file_iri)],
                        "whatsapp_status_media",
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(&status_iri)
                    .add_property(
                        conn,
                        "foundation:whatsappStatusMediaStatus",
                        vec![Object::Literal {
                            value: "downloaded".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_status_media",
                    )
                    .map_err(|error| error.to_string())?;
                enqueue_whatsapp_status_ingestion_revision(conn, &status_iri, &status_key)?;
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(stored_path)
}

fn enqueue_whatsapp_status_ingestion_revision(
    conn: &mut crate::owl::Connection,
    status_iri: &str,
    status_key: &str,
) -> Result<bool, String> {
    let label = crate::owl::get_literal_property(conn, status_iri, "rdfs:label")
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| "Status do WhatsApp".into());
    crate::core_ontology::ingestion::enqueue_source_item_with_descriptor(
        conn,
        &crate::core_ontology::ingestion::IngestionSourceDescriptor {
            source_kind: "whatsapp_status",
            source_type: "publication",
            source_key: status_key,
            source_label: Some(&label),
            source_entity: Some(status_iri),
            source_conversation: None,
        },
        status_iri,
        status_key,
    )
}

pub async fn persist_whatsapp_profile_image(
    executor: &DbExecutor,
    target_iri: String,
    display_name: String,
    mime_type: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    if bytes.is_empty() || bytes.len() > 5 * 1024 * 1024 {
        return Err("WhatsApp profile image is empty or exceeds 5 MB".into());
    }
    let extension = extension_for_mime(&mime_type)
        .filter(|extension| matches!(*extension, "jpg" | "png" | "webp" | "gif"))
        .ok_or_else(|| format!("Unsupported WhatsApp profile image type: {mime_type}"))?;
    let digest = crate::files::sha256_hex(&bytes);
    let file_iri = stable_iri("File", &digest);
    // Keep the real extension on disk. `convertFileSrc` and the webview asset
    // protocol use it to serve an image with an image MIME type; the previous
    // `_jpg` suffix made valid JPEG bytes render as broken images in the UI.
    let storage_name = format!("whatsapp_profile_{}.{}", &digest[7..19], extension);
    let absolute_path = crate::paths::attachments_dir().join(&storage_name);
    tokio::fs::create_dir_all(crate::paths::attachments_dir())
        .await
        .map_err(|error| format!("Could not create WhatsApp attachment directory: {error}"))?;
    if tokio::fs::metadata(&absolute_path).await.is_err() {
        tokio::fs::write(&absolute_path, bytes)
            .await
            .map_err(|error| format!("Could not persist WhatsApp profile image: {error}"))?;
    }

    let stored_path = crate::paths::to_portable_path(&absolute_path);
    let size = tokio::fs::metadata(&absolute_path)
        .await
        .map_err(|error| format!("Could not inspect WhatsApp profile image: {error}"))?
        .len() as i64;
    let digest_for_write = digest.clone();
    let path_for_write = stored_path.clone();
    let name_for_write = format!(
        "{}.{}",
        crate::files::sanitize_filename(&display_name),
        extension
    );
    let mime_for_write = mime_type.clone();
    let icon_path = stored_path.clone();
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                crate::files::assert_file_individual(
                    conn,
                    &crate::files::FileMetadata {
                        iri: &file_iri,
                        class_iri: "foundation:File",
                        icon: "image",
                        file_name: &name_for_write,
                        stored_path: &path_for_write,
                        size,
                        hash: &digest_for_write,
                        mime_type: &mime_for_write,
                        timestamp_ms: chrono::Utc::now().timestamp_millis(),
                        origin: "whatsapp_profile_image",
                    },
                )?;

                let current_links = crate::owl::get_all_current_triples(conn, &target_iri)
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .filter(|triple| triple.predicate == "foundation:profileImage")
                    .collect::<Vec<_>>();
                let already_linked = current_links
                    .iter()
                    .any(|triple| triple.object.as_iri() == Some(file_iri.as_str()));
                if !already_linked && !current_links.is_empty() {
                    crate::owl::retract_raw_triples(conn, &current_links, "whatsapp_profile_image")
                        .map_err(|error| error.to_string())?;
                }
                if !already_linked {
                    crate::owl::Individual::new(&target_iri)
                        .add_property(
                            conn,
                            "foundation:profileImage",
                            vec![Object::Iri(file_iri.clone())],
                            "whatsapp_profile_image",
                        )
                        .map_err(|error| error.to_string())?;
                }

                // Entity reference chips already render file-backed icons. Keep the
                // semantic image relation above as the source of truth and expose
                // the same local asset as the entity's visual identity.
                let old_icons = crate::owl::get_all_current_triples(conn, &target_iri)
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .filter(|triple| triple.predicate == "foundation:hasIcon")
                    .collect::<Vec<_>>();
                if !old_icons.is_empty() {
                    crate::owl::retract_raw_triples(conn, &old_icons, "whatsapp_profile_image")
                        .map_err(|error| error.to_string())?;
                }
                crate::owl::Individual::new(&target_iri)
                    .add_property(
                        conn,
                        "foundation:hasIcon",
                        vec![Object::Literal {
                            value: icon_path,
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_profile_image",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

pub async fn resolve_whatsapp_profile_targets(
    executor: &DbExecutor,
    identities: Vec<String>,
) -> Result<Vec<WhatsAppProfileTarget>, String> {
    executor
        .read(move |conn| {
            let phone_index = build_person_phone_index(conn)?;
            let mut seen = std::collections::HashSet::new();
            let mut targets = Vec::new();
            for identity in identities {
                let source_key = identity.trim();
                if source_key.is_empty()
                    || source_key == "self"
                    || source_key.starts_with("unidentified:")
                    || source_key.ends_with("@g.us")
                    || !seen.insert(source_key.to_string())
                {
                    continue;
                }
                let participant_key = canonical_whatsapp_participant_key(conn, source_key)?;
                let candidates = [
                    stable_iri("WhatsAppPerson", &participant_key),
                    stable_iri("WhatsAppPerson", source_key),
                ];
                let mut person_iri = candidates.into_iter().find(|candidate| {
                    crate::owl::Individual::get(conn, candidate)
                        .ok()
                        .flatten()
                        .is_some()
                });
                if person_iri.is_none() {
                    if let Some(phone) = whatsapp_phone_digits(&participant_key) {
                        person_iri = phone_index.get(&phone).cloned().flatten();
                    }
                }
                let Some(person_iri) = person_iri else {
                    continue;
                };
                if !seen.insert(person_iri.clone()) {
                    continue;
                }
                let display_name =
                    crate::owl::get_literal_property(conn, &person_iri, "rdfs:label")
                        .map_err(|error| error.to_string())?
                        .unwrap_or_else(|| "Contato do WhatsApp".to_string());
                let needs_image = whatsapp_profile_image_needs_backfill(conn, &person_iri)?;
                targets.push(WhatsAppProfileTarget {
                    iri: person_iri,
                    source_identity: participant_key,
                    display_name,
                    needs_image,
                });
            }
            Ok(targets)
        })
        .await
}

pub async fn whatsapp_profile_image_needed(
    executor: &DbExecutor,
    target_iri: String,
) -> Result<bool, String> {
    executor
        .read(move |conn| whatsapp_profile_image_needs_backfill(conn, &target_iri))
        .await
}

fn whatsapp_profile_image_needs_backfill(
    conn: &crate::owl::Connection,
    target_iri: &str,
) -> Result<bool, String> {
    let triples =
        crate::owl::get_all_current_triples(conn, target_iri).map_err(|error| error.to_string())?;
    let Some(file_iri) = triples
        .iter()
        .find(|triple| triple.predicate == "foundation:profileImage")
        .and_then(|triple| triple.object.as_iri())
    else {
        return Ok(true);
    };
    let stored_path = crate::owl::get_literal_property(conn, file_iri, "foundation:filePath")
        .map_err(|error| error.to_string())?;
    let Some(stored_path) = stored_path else {
        return Ok(true);
    };
    let path = crate::paths::resolve_path(&stored_path);
    let has_image_extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        });
    Ok(!has_image_extension || !path.is_file())
}

pub async fn pending_whatsapp_profile_images(
    executor: &DbExecutor,
) -> Result<(Vec<String>, Vec<IncomingWhatsAppConversation>), String> {
    executor
        .read(|conn| {
            let mut identities = Vec::new();
            for person_iri in crate::owl::Class::get_instances(conn, "foundation:Person")
                .map_err(|error| error.to_string())?
            {
                let properties = crate::owl::get_all_current_triples(conn, &person_iri)
                    .map_err(|error| error.to_string())?;
                if !whatsapp_profile_image_needs_backfill(conn, &person_iri)? {
                    continue;
                }
                identities.extend(
                    properties
                        .iter()
                        .filter(|triple| triple.predicate == "foundation:whatsappParticipantKey")
                        .filter_map(|triple| triple.object.as_literal()),
                );
            }
            let mut conversations = Vec::new();
            for conversation_iri in
                crate::owl::Class::get_instances(conn, "foundation:WhatsAppConversation")
                    .map_err(|error| error.to_string())?
            {
                let properties = crate::owl::get_all_current_triples(conn, &conversation_iri)
                    .map_err(|error| error.to_string())?;
                if !whatsapp_profile_image_needs_backfill(conn, &conversation_iri)? {
                    continue;
                }
                let Some(key) = properties
                    .iter()
                    .find(|triple| triple.predicate == "foundation:whatsappConversationKey")
                    .and_then(|triple| triple.object.as_literal())
                    .filter(|key| key.ends_with("@g.us"))
                else {
                    continue;
                };
                let name = crate::owl::get_literal_property(conn, &conversation_iri, "rdfs:label")
                    .map_err(|error| error.to_string())?;
                conversations.push(IncomingWhatsAppConversation {
                    key,
                    name,
                    history_end_type: None,
                });
            }
            Ok((identities, conversations))
        })
        .await
}

pub async fn pending_whatsapp_group_titles(
    executor: &DbExecutor,
) -> Result<Vec<IncomingWhatsAppConversation>, String> {
    executor
        .read(|conn| {
            let mut conversations = Vec::new();
            for conversation_iri in
                crate::owl::Class::get_instances(conn, "foundation:WhatsAppConversation")
                    .map_err(|error| error.to_string())?
            {
                let Some(key) = crate::owl::get_literal_property(
                    conn,
                    &conversation_iri,
                    "foundation:whatsappConversationKey",
                )
                .map_err(|error| error.to_string())?
                .filter(|key| key.ends_with("@g.us")) else {
                    continue;
                };
                let label = crate::owl::get_literal_property(conn, &conversation_iri, "rdfs:label")
                    .map_err(|error| error.to_string())?;
                if !needs_whatsapp_group_title_lookup(label.as_deref(), &key) {
                    continue;
                }
                conversations.push(IncomingWhatsAppConversation {
                    key,
                    name: label,
                    history_end_type: None,
                });
            }
            Ok(conversations)
        })
        .await
}

pub async fn persist_whatsapp_group_title(
    executor: &DbExecutor,
    key: String,
    title: String,
    authoritative_update: bool,
) -> Result<bool, String> {
    if !key.ends_with("@g.us") {
        return Ok(false);
    }
    let title = confirmed_whatsapp_group_title(&title);
    let updated = executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let conversation_iri = stable_iri("WhatsAppConversation", &key);
                let Some(_) = crate::owl::Individual::get(conn, &conversation_iri)
                    .map_err(|error| error.to_string())?
                else {
                    return Ok("false".to_string());
                };
                let current_label =
                    crate::owl::get_literal_property(conn, &conversation_iri, "rdfs:label")
                        .map_err(|error| error.to_string())?;
                if !authoritative_update
                    && !is_replaceable_whatsapp_group_label(current_label.as_deref(), &key)
                {
                    return Ok("false".to_string());
                }
                if current_label.as_deref() == Some(title.as_str()) {
                    return Ok("false".to_string());
                }
                crate::owl::replace_all_property_literals(
                    conn,
                    &conversation_iri,
                    "rdfs:label",
                    &[title.as_str()],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                Ok("true".to_string())
            })
        })
        .await?;
    Ok(updated == "true")
}

pub(crate) fn confirmed_whatsapp_group_title(subject: &str) -> String {
    let subject = subject.trim();
    if subject.is_empty() {
        "Grupo sem nome disponível".to_string()
    } else {
        subject.to_string()
    }
}

fn is_replaceable_whatsapp_group_label(label: Option<&str>, key: &str) -> bool {
    label.is_none_or(|label| {
        let label = label.trim();
        label.is_empty()
            || label == key
            || label == "Grupo do WhatsApp"
            || label == "Grupo sem nome disponível"
    })
}

fn needs_whatsapp_group_title_lookup(label: Option<&str>, key: &str) -> bool {
    label.is_none_or(|label| {
        let label = label.trim();
        label.is_empty() || label == key || label == "Grupo do WhatsApp"
    })
}

pub async fn set_whatsapp_media_status(
    executor: &DbExecutor,
    message: &IncomingWhatsAppMessage,
    status: &'static str,
) -> Result<(), String> {
    let message_iri = stable_iri(
        "WhatsAppMessage",
        &format!("{}|{}", message.conversation_key, message.message_key),
    );
    set_whatsapp_media_status_by_iri(executor, message_iri, status).await
}

pub async fn set_whatsapp_media_status_by_iri(
    executor: &DbExecutor,
    message_iri: String,
    status: &'static str,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let entity = crate::owl::Individual::new(&message_iri);
                entity
                    .add_property(
                        conn,
                        "foundation:whatsappMessageMediaStatus",
                        vec![Object::Literal {
                            value: status.to_string(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_media",
                    )
                    .map_err(|error| error.to_string())?;
                if status.starts_with("retry_pending") && status != "retry_pending_page_fetch" {
                    let attempts = crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageMediaRetryAttempts",
                    )
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or_default();
                    let retry_after = chrono::Utc::now() + media_retry_backoff(attempts);
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaRetryAfter",
                            vec![Object::DateTime(retry_after.to_rfc3339())],
                            "whatsapp_media",
                        )
                        .map_err(|error| error.to_string())?;
                }
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

fn media_retry_backoff(attempts: u32) -> chrono::Duration {
    let exponent = attempts.saturating_sub(1).min(11);
    let seconds = 60u64.saturating_mul(1u64 << exponent).min(86_400);
    chrono::Duration::seconds(seconds as i64)
}

fn media_download_attempt_transition(
    status: Option<&str>,
    retry_due: bool,
) -> (bool, &'static str) {
    match status {
        None | Some("pending_download") | Some("retry_pending_page_fetch") => {
            (true, "media_attempting")
        }
        Some(value) if value.starts_with("retry_pending") && retry_due => {
            (true, "media_attempting")
        }
        _ => (false, "media_attempting"),
    }
}

pub async fn claim_whatsapp_media_download(
    executor: &DbExecutor,
    message_iri: String,
) -> Result<bool, String> {
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let status = crate::owl::get_literal_property(
                    conn,
                    &message_iri,
                    "foundation:whatsappMessageMediaStatus",
                )
                .map_err(|error| error.to_string())?;
                let retry_after = crate::owl::get_literal_property(
                    conn,
                    &message_iri,
                    "foundation:whatsappMessageMediaRetryAfter",
                )
                .map_err(|error| error.to_string())?
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.timestamp_millis());
                let retry_due = retry_after
                    .is_none_or(|retry_after| retry_after <= chrono::Utc::now().timestamp_millis());
                let (claimed, next_status) =
                    media_download_attempt_transition(status.as_deref(), retry_due);
                if claimed {
                    let entity = crate::owl::Individual::new(&message_iri);
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaStatus",
                            vec![Object::Literal {
                                value: next_status.to_string(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            }],
                            "whatsapp_media",
                        )
                        .map_err(|error| error.to_string())?;
                    let attempts = crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageMediaRetryAttempts",
                    )
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or_default()
                    .saturating_add(1);
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaRetryAttempts",
                            vec![Object::Literal {
                                value: attempts.to_string(),
                                datatype: Some("xsd:integer".into()),
                                language: None,
                            }],
                            "whatsapp_media",
                        )
                        .map_err(|error| error.to_string())?;
                }
                Ok(claimed.to_string())
            })
        })
        .await
        .map(|claimed| claimed == "true")
}

pub async fn prepare_whatsapp_media_reimport(
    executor: &DbExecutor,
    message_iri: String,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let status = crate::owl::get_literal_property(
                    conn,
                    &message_iri,
                    "foundation:whatsappMessageMediaStatus",
                )
                .map_err(|error| error.to_string())?;
                if status.as_deref().is_some_and(|value| {
                    value == "pending_download" || value.starts_with("retry_pending")
                }) {
                    crate::owl::Individual::new(&message_iri)
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaStatus",
                            vec![Object::Literal {
                                value: "retry_pending_page_fetch".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            }],
                            "whatsapp_media",
                        )
                        .map_err(|error| error.to_string())?;
                }
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

pub async fn settle_whatsapp_media_reimport_page(
    executor: &DbExecutor,
    message_iri: String,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let status = crate::owl::get_literal_property(
                    conn,
                    &message_iri,
                    "foundation:whatsappMessageMediaStatus",
                )
                .map_err(|error| error.to_string())?;
                if status.as_deref() == Some("retry_pending_page_fetch") {
                    let entity = crate::owl::Individual::new(&message_iri);
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaStatus",
                            vec![Object::Literal {
                                value: "retry_pending_not_returned_by_history".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            }],
                            "whatsapp_media",
                        )
                        .map_err(|error| error.to_string())?;
                    let attempts = crate::owl::get_literal_property(
                        conn,
                        &message_iri,
                        "foundation:whatsappMessageMediaRetryAttempts",
                    )
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or_default()
                    .saturating_add(1);
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaRetryAttempts",
                            vec![Object::Literal {
                                value: attempts.to_string(),
                                datatype: Some("xsd:integer".into()),
                                language: None,
                            }],
                            "whatsapp_media",
                        )
                        .map_err(|error| error.to_string())?;
                    let retry_after = chrono::Utc::now() + media_retry_backoff(attempts);
                    entity
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaRetryAfter",
                            vec![Object::DateTime(retry_after.to_rfc3339())],
                            "whatsapp_media",
                        )
                        .map_err(|error| error.to_string())?;
                }
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

pub async fn set_whatsapp_extraction_status(
    executor: &DbExecutor,
    message_iri: String,
    status: &'static str,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                crate::owl::Individual::new(&message_iri)
                    .add_property(
                        conn,
                        "foundation:whatsappMessageExtractionStatus",
                        vec![Object::Literal {
                            value: status.to_string(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_reimport",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

pub async fn whatsapp_reimport_target_state(
    executor: &DbExecutor,
    message_iri: String,
) -> Result<(bool, bool), String> {
    executor
        .read(move |conn| {
            let extraction_status = crate::owl::get_literal_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageExtractionStatus",
            )
            .map_err(|error| error.to_string())?;
            let media_status = crate::owl::get_literal_property(
                conn,
                &message_iri,
                "foundation:whatsappMessageMediaStatus",
            )
            .map_err(|error| error.to_string())?;
            Ok((
                extraction_status.as_deref() == Some("reimport_pending"),
                media_status.is_some_and(|status| status.starts_with("retry_pending")),
            ))
        })
        .await
}

fn existing_whatsapp_messages_for_batch(
    conn: &crate::owl::Connection,
    messages: &[IncomingWhatsAppMessage],
) -> Result<std::collections::HashMap<(String, String, bool), Vec<(String, String)>>, String> {
    let mut candidate_sources =
        std::collections::HashMap::<String, Vec<(String, String, bool)>>::new();
    for message in messages {
        let Some((message_id, from_me)) = parse_history_message_key(&message.message_key) else {
            continue;
        };
        let Some((_, sender_key, _)) =
            message.message_key.split_once('|').and_then(|(id, rest)| {
                rest.rsplit_once('|')
                    .map(|(sender, from_me)| (id, sender, from_me))
            })
        else {
            continue;
        };
        let conversation_iri = stable_iri("WhatsAppConversation", &message.conversation_key);
        let source = (conversation_iri.clone(), message_id, from_me);
        let mut candidate_senders = std::collections::HashSet::new();
        for identity in [
            sender_key,
            message.sender_identity.as_str(),
            message.sender.as_str(),
        ] {
            candidate_senders.insert(identity.to_string());
            candidate_senders.insert(canonical_whatsapp_participant_key(conn, identity)?);
        }
        for candidate_sender in candidate_senders {
            let key = format!("{}|{}|{}", source.1, candidate_sender, source.2);
            let values = candidate_sources.entry(key).or_default();
            if !values.contains(&source) {
                values.push(source.clone());
            }
        }
    }

    let mut candidate_subjects =
        std::collections::HashMap::<String, Vec<(String, String, bool)>>::new();
    let mut all_subjects = std::collections::HashSet::new();
    for (key, sources) in candidate_sources {
        let matches = crate::owl::query_by_predicate_literal_value(
            conn,
            "foundation:whatsappMessageKey",
            &key,
        )
        .map_err(|error| error.to_string())?;
        let source_keys = sources
            .into_iter()
            .map(|source| (source.0, source.1, source.2))
            .collect::<Vec<_>>();
        for triple in matches.triples {
            all_subjects.insert(triple.subject.clone());
            candidate_subjects
                .entry(triple.subject)
                .or_default()
                .extend(source_keys.iter().cloned());
        }
    }

    let subjects = all_subjects.into_iter().collect::<Vec<_>>();
    let properties = crate::owl::get_predicates_for_subjects(
        conn,
        &subjects,
        &[
            "foundation:whatsappMessageConversation",
            "foundation:whatsappMessageSender",
        ],
    )
    .map_err(|error| error.to_string())?;
    let mut subject_metadata = std::collections::HashMap::<String, (Option<String>, String)>::new();
    for (subject, predicate, object) in properties {
        let entry = subject_metadata
            .entry(subject)
            .or_insert_with(|| (None, String::new()));
        match predicate.as_str() {
            "foundation:whatsappMessageConversation" => {
                entry.0 = object.as_iri().map(str::to_string);
            }
            "foundation:whatsappMessageSender" => {
                entry.1 = object.as_iri().map(str::to_string).unwrap_or_default();
            }
            _ => {}
        }
    }

    let mut existing =
        std::collections::HashMap::<(String, String, bool), Vec<(String, String)>>::new();
    for (subject, sources) in candidate_subjects {
        let Some((Some(conversation_iri), sender_iri)) = subject_metadata.get(&subject) else {
            continue;
        };
        for (expected_conversation, message_id, from_me) in sources {
            if conversation_iri != &expected_conversation {
                continue;
            }
            let candidates = existing
                .entry((expected_conversation, message_id, from_me))
                .or_default();
            let candidate = (subject.clone(), sender_iri.clone());
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    Ok(existing)
}

pub async fn enqueue_whatsapp_statuses(
    executor: &DbExecutor,
    statuses: Vec<IncomingWhatsAppStatus>,
) -> Result<usize, String> {
    if statuses.is_empty() {
        return Ok(0);
    }
    let encoded = executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let mut queued = 0usize;
                for status in statuses {
                    let status_iri = stable_iri("WhatsAppStatus", &status.status_key);
                    let label = crate::owl::get_literal_property(conn, &status_iri, "rdfs:label")
                        .map_err(|error| error.to_string())?
                        .unwrap_or_else(|| "Status do WhatsApp".into());
                    if crate::core_ontology::ingestion::enqueue_source_item_with_descriptor(
                        conn,
                        &crate::core_ontology::ingestion::IngestionSourceDescriptor {
                            source_kind: "whatsapp_status",
                            source_type: "publication",
                            source_key: &status.status_key,
                            source_label: Some(&label),
                            source_entity: Some(&status_iri),
                            source_conversation: None,
                        },
                        &status_iri,
                        &status.status_key,
                    )? {
                        queued += 1;
                    }
                }
                Ok(queued.to_string())
            })
        })
        .await?;
    encoded
        .parse()
        .map_err(|error| format!("Invalid queued WhatsApp status count: {error}"))
}

fn extension_for_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "video/mp4" => Some("mp4"),
        "audio/ogg" => Some("ogg"),
        "audio/mpeg" => Some("mp3"),
        "application/pdf" => Some("pdf"),
        _ => None,
    }
}

fn ensure_conversation(
    conn: &mut crate::owl::Connection,
    key: &str,
    name: Option<&str>,
    status: &str,
) -> Result<(), String> {
    crate::core_ontology::whatsapp::ensure_session(conn)?;
    let iri = stable_iri("WhatsAppConversation", key);
    let existing = crate::owl::Individual::exists(conn, &iri)
        .map_err(|error| error.to_string())?;
    let fallback_label = if key.ends_with("@g.us") {
        "Grupo do WhatsApp"
    } else {
        "Conversa do WhatsApp"
    };
    let supplied_name = name.map(str::trim).filter(|name| !name.is_empty());
    if existing {
        ensure_message_reference(
            conn,
            &iri,
            "foundation:whatsappConversationSession",
            crate::core_ontology::whatsapp::SESSION_IRI,
        )?;
        let current_label = crate::owl::get_literal_property(conn, &iri, "rdfs:label")
            .map_err(|error| error.to_string())?;
        let can_replace = current_label.as_deref() == Some(key)
            || current_label.as_deref() == Some("Grupo do WhatsApp")
            || current_label.as_deref() == Some("Conversa do WhatsApp");
        if can_replace {
            let label = supplied_name.unwrap_or(fallback_label);
            if current_label.as_deref() != Some(label) {
                crate::owl::replace_all_property_literals(
                    conn,
                    &iri,
                    "rdfs:label",
                    &[label],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
            }
        }
        return Ok(());
    }
    let label = supplied_name.unwrap_or(fallback_label);
    let conversation = crate::owl::Individual::new(&iri);
    conversation
        .assert_without_icon(conn, "foundation:WhatsAppConversation", label, ORIGIN)
        .map_err(|error| error.to_string())?;
    conversation
        .add_property(
            conn,
            "foundation:whatsappConversationSession",
            vec![Object::Iri(
                crate::core_ontology::whatsapp::SESSION_IRI.into(),
            )],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    conversation
        .add_property(
            conn,
            "foundation:whatsappConversationLastActivity",
            vec![Object::DateTime("0001-01-01T00:00:00Z".into())],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    conversation
        .add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri(status.to_string())],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    conversation
        .add_property(
            conn,
            "foundation:whatsappConversationKey",
            vec![Object::Literal {
                value: key.to_string(),
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn persist_conversation_history_end_type(
    conn: &mut crate::owl::Connection,
    key: &str,
    end_type: i32,
) -> Result<(), String> {
    let conversation_iri = stable_iri("WhatsAppConversation", key);
    let state = match end_type {
        1 => "exhausted",
        3 => "no_access",
        0 | 2 => "more_available",
        _ => "unknown_signal",
    };
    crate::owl::replace_all_property_literals(
        conn,
        &conversation_iri,
        "foundation:whatsappHistoryCoverageState",
        &[state],
        ORIGIN,
    )
    .map_err(|error| error.to_string())?;
    crate::owl::replace_all_property_literals(
        conn,
        &conversation_iri,
        "foundation:whatsappHistoryEndType",
        &[&end_type.to_string()],
        ORIGIN,
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn stable_iri(entity_type: &str, key: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(entity_type.as_bytes());
    digest.update([0]);
    digest.update(key.as_bytes());
    let encoded = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("foundation:{entity_type}_{encoded}")
}

#[async_trait]
impl ProtocolStore for OntologyWhatsAppBackend {
    async fn get_sender_key_devices(&self, group_jid: &str) -> WaResult<Vec<(String, bool)>> {
        let prefix = format!("{group_jid}|");
        Ok(self
            .entries::<bool>("sender_key_device")
            .await?
            .into_iter()
            .filter_map(|(key, value)| {
                key.strip_prefix(&prefix)
                    .map(|device| (device.to_string(), value))
            })
            .collect())
    }
    async fn set_sender_key_status(
        &self,
        group_jid: &str,
        entries: &[(&str, bool)],
    ) -> WaResult<()> {
        self.put_batch(
            "sender_key_device",
            entries
                .iter()
                .map(|(device, status)| (format!("{group_jid}|{device}"), *status))
                .collect(),
        )
        .await
    }
    async fn clear_sender_key_devices(&self, group_jid: &str) -> WaResult<()> {
        let prefix = format!("{group_jid}|");
        let keys = self
            .entries::<bool>("sender_key_device")
            .await?
            .into_iter()
            .filter(|(key, _)| key.starts_with(&prefix))
            .map(|(key, _)| key)
            .collect();
        self.remove_keys("sender_key_device", keys).await
    }
    async fn delete_sender_key_device_rows(&self, device_jids: &[&str]) -> WaResult<()> {
        let devices = device_jids
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let keys = self
            .entries::<bool>("sender_key_device")
            .await?
            .into_iter()
            .filter(|(key, _)| {
                key.rsplit('|')
                    .next()
                    .is_some_and(|device| devices.contains(device))
            })
            .map(|(key, _)| key)
            .collect();
        self.remove_keys("sender_key_device", keys).await
    }
    async fn clear_all_sender_key_devices(&self) -> WaResult<()> {
        self.remove_namespace("sender_key_device").await
    }

    async fn get_lid_mapping(&self, lid: &str) -> WaResult<Option<LidPnMappingEntry>> {
        self.get("lid_mapping", lid.to_string()).await
    }
    async fn get_pn_mapping(&self, phone: &str) -> WaResult<Option<LidPnMappingEntry>> {
        Ok(self
            .entries::<LidPnMappingEntry>("lid_mapping")
            .await?
            .into_iter()
            .map(|(_, entry)| entry)
            .filter(|entry| entry.phone_number == phone)
            .max_by_key(|entry| entry.updated_at))
    }
    async fn put_lid_mapping(&self, entry: &LidPnMappingEntry) -> WaResult<()> {
        self.put("lid_mapping", entry.lid.clone(), entry.clone())
            .await
    }
    async fn put_lid_mappings(&self, entries: &[LidPnMappingEntry]) -> WaResult<()> {
        self.put_batch(
            "lid_mapping",
            entries
                .iter()
                .map(|entry| (entry.lid.clone(), entry.clone()))
                .collect(),
        )
        .await
    }
    async fn get_all_lid_mappings(&self) -> WaResult<Vec<LidPnMappingEntry>> {
        Ok(self
            .entries::<LidPnMappingEntry>("lid_mapping")
            .await?
            .into_iter()
            .map(|(_, entry)| entry)
            .collect())
    }

    async fn save_base_key(
        &self,
        address: &str,
        message_id: &str,
        base_key: &[u8],
    ) -> WaResult<()> {
        self.put(
            "base_key",
            format!("{address}|{message_id}"),
            base_key.to_vec(),
        )
        .await
    }
    async fn has_same_base_key(
        &self,
        address: &str,
        message_id: &str,
        current_base_key: &[u8],
    ) -> WaResult<bool> {
        Ok(self
            .get::<Vec<u8>>("base_key", format!("{address}|{message_id}"))
            .await?
            .is_some_and(|saved| saved == current_base_key))
    }
    async fn delete_base_key(&self, address: &str, message_id: &str) -> WaResult<()> {
        self.remove("base_key", format!("{address}|{message_id}"))
            .await
            .map(|_| ())
    }

    async fn update_device_list(
        &self,
        record: whatsapp_rust::wacore::store::traits::DeviceListRecord,
    ) -> WaResult<()> {
        self.put("device_list", record.user.clone(), record).await
    }
    async fn update_device_lists(
        &self,
        records: Vec<whatsapp_rust::wacore::store::traits::DeviceListRecord>,
    ) -> WaResult<()> {
        self.put_batch(
            "device_list",
            records
                .into_iter()
                .map(|record| (record.user.clone(), record))
                .collect(),
        )
        .await
    }
    async fn get_devices(
        &self,
        user: &str,
    ) -> WaResult<Option<whatsapp_rust::wacore::store::traits::DeviceListRecord>> {
        self.get("device_list", user.to_string()).await
    }
    async fn delete_devices(&self, user: &str) -> WaResult<()> {
        self.remove("device_list", user.to_string())
            .await
            .map(|_| ())
    }

    async fn get_group_metadata(&self, group_jid: &str) -> WaResult<Option<Vec<u8>>> {
        self.get("group_metadata", group_jid.to_string()).await
    }
    async fn put_group_metadata(&self, group_jid: &str, blob: &[u8]) -> WaResult<()> {
        self.put("group_metadata", group_jid.to_string(), blob.to_vec())
            .await
    }
    async fn delete_group_metadata(&self, group_jid: &str) -> WaResult<()> {
        self.remove("group_metadata", group_jid.to_string())
            .await
            .map(|_| ())
    }

    async fn get_tc_token(&self, jid: &str) -> WaResult<Option<TcTokenEntry>> {
        self.get("tc_token", jid.to_string()).await
    }
    async fn put_tc_token(&self, jid: &str, entry: &TcTokenEntry) -> WaResult<()> {
        self.put("tc_token", jid.to_string(), entry).await
    }
    async fn delete_tc_token(&self, jid: &str) -> WaResult<()> {
        self.remove("tc_token", jid.to_string()).await.map(|_| ())
    }
    async fn get_all_tc_token_jids(&self) -> WaResult<Vec<String>> {
        Ok(self
            .entries::<TcTokenEntry>("tc_token")
            .await?
            .into_iter()
            .map(|(key, _)| key)
            .collect())
    }
    async fn delete_expired_tc_tokens(
        &self,
        token_cutoff: i64,
        sender_cutoff: i64,
    ) -> WaResult<u32> {
        let stale = self
            .entries::<TcTokenEntry>("tc_token")
            .await?
            .into_iter()
            .filter(|(_, token)| {
                (token.token.is_empty() || token.token_timestamp < token_cutoff)
                    && token
                        .sender_timestamp
                        .is_none_or(|timestamp| timestamp < sender_cutoff)
            })
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        let count = stale.len() as u32;
        self.remove_keys("tc_token", stale).await?;
        Ok(count)
    }
    async fn touch_tc_token_sender_timestamp(
        &self,
        jid: &str,
        sender_timestamp: i64,
    ) -> WaResult<()> {
        let key = jid.to_string();
        let jid_key = key.clone();
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let existing = Self::current::<TcTokenEntry>(conn, "tc_token", &jid_key)?;
                    let entry = match existing {
                        Some(existing) => TcTokenEntry {
                            sender_timestamp: Some(
                                existing
                                    .sender_timestamp
                                    .map_or(sender_timestamp, |value| value.max(sender_timestamp)),
                            ),
                            ..existing
                        },
                        None => TcTokenEntry {
                            token: Vec::new(),
                            token_timestamp: sender_timestamp,
                            sender_timestamp: Some(sender_timestamp),
                        },
                    };
                    Self::write_batch(conn, "tc_token", &[(key, entry)])?;
                    Ok(String::new())
                })
            })
            .await
            .map_err(database_error)?;
        Ok(())
    }
    async fn store_received_tc_token(
        &self,
        jid: &str,
        token: &[u8],
        token_timestamp: i64,
    ) -> WaResult<()> {
        let key = jid.to_string();
        let jid_key = key.clone();
        let token = token.to_vec();
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let existing = Self::current::<TcTokenEntry>(conn, "tc_token", &jid_key)?;
                    if existing.as_ref().is_some_and(|value| {
                        !value.token.is_empty() && token_timestamp < value.token_timestamp
                    }) {
                        return Ok(String::new());
                    }
                    let sender_timestamp = existing.and_then(|value| value.sender_timestamp);
                    Self::write_batch(
                        conn,
                        "tc_token",
                        &[(
                            key,
                            TcTokenEntry {
                                token,
                                token_timestamp,
                                sender_timestamp,
                            },
                        )],
                    )?;
                    Ok(String::new())
                })
            })
            .await
            .map_err(database_error)?;
        Ok(())
    }

    async fn store_sent_message(
        &self,
        chat_jid: &str,
        message_id: &str,
        payload: &[u8],
    ) -> WaResult<()> {
        self.put(
            "sent_message",
            format!("{chat_jid}|{message_id}"),
            (payload.to_vec(), chrono::Utc::now().timestamp()),
        )
        .await
    }
    async fn take_sent_message(
        &self,
        chat_jid: &str,
        message_id: &str,
    ) -> WaResult<Option<Vec<u8>>> {
        self.take::<(Vec<u8>, i64)>("sent_message", format!("{chat_jid}|{message_id}"))
            .await
            .map(|entry| entry.map(|(payload, _)| payload))
    }
    async fn delete_expired_sent_messages(&self, cutoff_timestamp: i64) -> WaResult<u32> {
        let expired = self
            .entries::<(Vec<u8>, i64)>("sent_message")
            .await?
            .into_iter()
            .filter(|(_, (_, created))| *created < cutoff_timestamp)
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        let count = expired.len() as u32;
        self.remove_keys("sent_message", expired).await?;
        Ok(count)
    }
    async fn store_pending_inbound(
        &self,
        chat: &str,
        sender: &str,
        id: &str,
        message: &[u8],
    ) -> WaResult<()> {
        self.put(
            "pending_inbound",
            format!("{chat}|{sender}|{id}"),
            (message.to_vec(), chrono::Utc::now().timestamp()),
        )
        .await
    }
    async fn get_pending_inbound(
        &self,
        chat: &str,
        sender: &str,
        id: &str,
    ) -> WaResult<Option<Vec<u8>>> {
        self.get::<(Vec<u8>, i64)>("pending_inbound", format!("{chat}|{sender}|{id}"))
            .await
            .map(|row| row.map(|(message, _)| message))
    }
    async fn delete_pending_inbound(&self, chat: &str, sender: &str, id: &str) -> WaResult<()> {
        self.remove("pending_inbound", format!("{chat}|{sender}|{id}"))
            .await
            .map(|_| ())
    }
    async fn delete_expired_pending_inbound(&self, cutoff_timestamp: i64) -> WaResult<u32> {
        let expired = self
            .entries::<(Vec<u8>, i64)>("pending_inbound")
            .await?
            .into_iter()
            .filter(|(_, (_, timestamp))| *timestamp < cutoff_timestamp)
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        let count = expired.len() as u32;
        self.remove_keys("pending_inbound", expired).await?;
        Ok(count)
    }
    async fn store_pending_inbound_batch(&self, rows: &[PendingInboundRow<'_>]) -> WaResult<()> {
        self.put_batch(
            "pending_inbound",
            rows.iter()
                .map(|row| {
                    (
                        format!("{}|{}|{}", row.chat, row.sender, row.id),
                        (row.message.to_vec(), chrono::Utc::now().timestamp()),
                    )
                })
                .collect(),
        )
        .await
    }
    async fn delete_pending_inbound_batch(&self, keys: &[PendingInboundKey<'_>]) -> WaResult<()> {
        self.remove_keys(
            "pending_inbound",
            keys.iter()
                .map(|key| format!("{}|{}|{}", key.chat, key.sender, key.id))
                .collect(),
        )
        .await
    }
}

#[async_trait]
impl MsgSecretStore for OntologyWhatsAppBackend {
    async fn put_msg_secrets(&self, entries: Vec<MsgSecretEntry>) -> WaResult<usize> {
        let count = entries.len();
        self.executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let mut rows = Vec::with_capacity(entries.len());
                    for incoming in entries {
                        let key =
                            format!("{}|{}|{}", incoming.chat, incoming.sender, incoming.msg_id);
                        let merged =
                            match Self::current::<MsgSecretEntry>(conn, "message_secret", &key)? {
                                Some(existing) => MsgSecretEntry {
                                    expires_at: traits::merge_msg_secret_expiry(
                                        existing.expires_at,
                                        incoming.expires_at,
                                    ),
                                    message_ts: traits::merge_msg_secret_message_ts(
                                        existing.message_ts,
                                        incoming.message_ts,
                                    ),
                                    ..incoming
                                },
                                None => incoming,
                            };
                        rows.push((key, merged));
                    }
                    Self::write_batch(conn, "message_secret", &rows)?;
                    Ok(String::new())
                })
            })
            .await
            .map_err(database_error)?;
        Ok(count)
    }
    async fn get_msg_secret(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> WaResult<Option<Vec<u8>>> {
        self.get::<MsgSecretEntry>("message_secret", format!("{chat}|{sender}|{msg_id}"))
            .await
            .map(|entry| entry.map(|entry| entry.secret.to_vec()))
    }
    async fn get_msg_secret_with_ts(
        &self,
        chat: &str,
        sender: &str,
        msg_id: &str,
    ) -> WaResult<Option<(Vec<u8>, i64)>> {
        self.get::<MsgSecretEntry>("message_secret", format!("{chat}|{sender}|{msg_id}"))
            .await
            .map(|entry| entry.map(|entry| (entry.secret.to_vec(), entry.message_ts)))
    }
    async fn delete_expired_msg_secrets(&self, cutoff_timestamp: i64) -> WaResult<u32> {
        let expired = self
            .entries::<MsgSecretEntry>("message_secret")
            .await?
            .into_iter()
            .filter(|(_, entry)| entry.expires_at != 0 && entry.expires_at <= cutoff_timestamp)
            .map(|(key, _)| key)
            .collect::<Vec<_>>();
        let count = expired.len() as u32;
        self.remove_keys("message_secret", expired).await?;
        Ok(count)
    }
}

#[async_trait]
impl DeviceStore for OntologyWhatsAppBackend {
    async fn save(&self, device: &whatsapp_rust::wacore::store::Device) -> WaResult<()> {
        self.put("device", "active".to_string(), device).await
    }
    async fn load(&self) -> WaResult<Option<whatsapp_rust::wacore::store::Device>> {
        self.get("device", "active".to_string()).await
    }
    async fn exists(&self) -> WaResult<bool> {
        self.get::<i32>("device_id", "active".to_string())
            .await
            .map(|value| value.is_some())
    }
    async fn create(&self) -> WaResult<i32> {
        let id = self
            .executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    if let Some(id) = Self::current::<i32>(conn, "device_id", "active")? {
                        return Ok(id.to_string());
                    }
                    Self::write_batch(conn, "device_id", &[("active".to_string(), 1i32)])?;
                    Ok("1".to_string())
                })
            })
            .await
            .map_err(database_error)?;
        id.parse().map_err(serialization_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ensure_conversation_matches_legacy_existence_for_partial_and_retracted_subjects() {
        const CHILD_ENV: &str = "FOUNDATION_CONVERSATION_EXISTS_TEST_DIR";
        let data_dir = dirs::data_local_dir().expect("fixture requires an isolated app-data directory");
        if let Ok(dir) = std::env::var(CHILD_ENV) {
            let namespace = format!("foundation-test-conversation-exists-{}", std::process::id());
            foundation_core::paths::configure("Foundation Test", "fixture.db", &namespace);
            assert_eq!(foundation_core::paths::app_namespace(), namespace);
            foundation_core::paths::set_foundation_dir(PathBuf::from(dir));
        } else {
            let directory = tempfile::tempdir().expect("isolated child paths");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("whatsapp_store::tests::ensure_conversation_matches_legacy_existence_for_partial_and_retracted_subjects")
                .arg("--nocapture")
                .env(CHILD_ENV, directory.path())
                .spawn()
                .expect("start isolated fixture process");
            let namespace = format!("foundation-test-conversation-exists-{}", child.id());
            let status = child.wait().expect("wait for isolated fixture process");
            let index_dir = data_dir.join(namespace);
            if index_dir.exists() {
                std::fs::remove_dir_all(index_dir).expect("remove isolated search index");
            }
            assert!(status.success(), "isolated fixture process failed");
            return;
        }
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        executor.write(|conn| {
            let status = crate::core_ontology::status::resolve_active_status(conn)?;
            let key = "partial-identity@g.us";
            let iri = stable_iri("WhatsAppConversation", key);
            let partial = crate::owl::Triple::new(
                &iri,
                "rdfs:label",
                Object::Literal { value: "Existing group".into(), datatype: Some("xsd:string".into()), language: None },
            );
            crate::owl::assert_raw_triples_with_tx(conn, &[partial.clone()], ORIGIN)
                .map_err(|error| error.to_string())?;
            assert!(crate::owl::Individual::get(conn, &iri).map_err(|e| e.to_string())?.is_some());
            assert!(crate::owl::Individual::exists(conn, &iri).map_err(|e| e.to_string())?);
            let before = crate::owl::query_by_entity_predicate(conn, &iri, "rdf:type")
                .map_err(|e| e.to_string())?.triples;
            assert!(before.is_empty());
            assert!(ensure_conversation(conn, key, Some("Replacement"), &status).is_err());
            let after = crate::owl::query_by_entity_predicate(conn, &iri, "rdf:type")
                .map_err(|e| e.to_string())?.triples;
            assert!(after.is_empty(), "partial subject must not be recreated as a new conversation");
            crate::owl::retract_raw_triples(conn, &[partial], ORIGIN).map_err(|e| e.to_string())?;
            // The failed partial-subject path must not have created other direct facts.
            assert!(!crate::owl::Individual::exists(conn, &iri).map_err(|e| e.to_string())?);
            ensure_conversation(conn, key, Some("Restored group"), &status)?;
            assert_eq!(crate::owl::get_literal_property(conn, &iri, "rdfs:label").map_err(|e| e.to_string())?.as_deref(), Some("Restored group"));
            Ok("verified".to_string())
        }).await.expect("verify conversation existence semantics");
    }

    #[test]
    fn whatsapp_group_label_timestamp_converts_seconds_to_milliseconds() {
        assert_eq!(
            whatsapp_seconds_to_millis(1_800_000_000),
            Some(1_800_000_000_000)
        );
        assert_eq!(whatsapp_seconds_to_millis(0), None);
        assert_eq!(whatsapp_seconds_to_millis(i64::MAX), None);
    }

    #[tokio::test]
    async fn removing_group_member_label_clears_contextual_value_and_restores_person_name() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let membership = "foundation:WhatsAppGroupMembership_label_removal_fixture";
        let person = "foundation:WhatsAppPerson_label_removal_fixture";
        let membership_for_write = membership.to_string();
        let person_for_write = person.to_string();
        executor
            .write(move |conn| {
                crate::owl::Individual::new(&person_for_write)
                    .assert_without_icon(conn, "foundation:Person", "Alice", ORIGIN)
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(&person_for_write)
                    .add_property(
                        conn,
                        "foundation:name",
                        vec![Object::Literal {
                            value: "Alice".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(&membership_for_write)
                    .assert_without_icon(
                        conn,
                        "foundation:WhatsAppGroupMembership",
                        "Alice (work)",
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                apply_membership_display_label(
                    conn,
                    &membership_for_write,
                    &person_for_write,
                    Some("Alice (work)"),
                )?;
                apply_membership_display_label(
                    conn,
                    &membership_for_write,
                    &person_for_write,
                    None,
                )?;
                Ok("cleared label".to_string())
            })
            .await
            .expect("apply label removal");
        let membership_for_read = membership.to_string();
        let values = executor
            .read(move |conn| {
                Ok((
                    crate::owl::get_literal_property(
                        conn,
                        &membership_for_read,
                        "foundation:whatsappGroupMembershipDisplayName",
                    )
                    .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(conn, &membership_for_read, "rdfs:label")
                        .map_err(|error| error.to_string())?,
                    crate::owl::Individual::get(conn, &membership_for_read)
                        .map_err(|error| error.to_string())?
                        .is_some(),
                ))
            })
            .await
            .expect("read removed label");
        assert_eq!(values.0, None);
        assert_eq!(values.1.as_deref(), Some("Alice"));
        assert!(values.2);
    }

    #[tokio::test]
    async fn direct_message_edit_without_participant_resolves_unique_remote_jid_sender() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversation = stable_iri("WhatsAppConversation", "5511999999999@s.whatsapp.net");
        let candidate = "foundation:WhatsAppMessage_direct_edit_fixture";
        let candidate_for_write = candidate.to_string();
        let conversation_for_write = conversation.clone();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &candidate_for_write,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: "edit-id|5511999999999@s.whatsapp.net|false".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &candidate_for_write,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write),
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                Ok("seeded direct message".to_string())
            })
            .await
            .expect("seed direct message");
        let resolved = executor
            .read(move |conn| {
                find_unique_message_edit_target(
                    conn,
                    &["5511999999999@s.whatsapp.net".into()],
                    "edit-id",
                    false,
                    &conversation,
                )
            })
            .await
            .expect("resolve direct edit");
        assert_eq!(resolved.as_deref(), Some(candidate));
    }

    #[test]
    fn media_retry_requires_one_explicit_page_fetch_claim() {
        let (first_claimed, attempting) = media_download_attempt_transition(None, true);
        assert!(first_claimed);
        assert_eq!(attempting, "media_attempting");

        let (duplicate_claimed, _) = media_download_attempt_transition(Some(attempting), true);
        assert!(!duplicate_claimed);

        let (retry_claimed, _) =
            media_download_attempt_transition(Some("retry_pending_http_403"), false);
        assert!(!retry_claimed);

        let (due_retry_claimed, _) =
            media_download_attempt_transition(Some("retry_pending_http_403"), true);
        assert!(due_retry_claimed);

        let (page_claimed, page_attempting) =
            media_download_attempt_transition(Some("retry_pending_page_fetch"), false);
        assert!(page_claimed);
        assert_eq!(page_attempting, "media_attempting");

        let (same_page_duplicate, _) =
            media_download_attempt_transition(Some(page_attempting), true);
        assert!(!same_page_duplicate);
    }

    #[test]
    fn media_retry_backoff_increases_and_caps_without_terminalizing() {
        assert!(media_retry_backoff(1) < media_retry_backoff(2));
        assert_eq!(media_retry_backoff(100), chrono::Duration::hours(24));
    }

    #[tokio::test]
    async fn media_retry_is_durable_due_gated_and_claimed_once() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversation = "foundation:WhatsAppConversation_media_retry_fixture";
        let message = "foundation:WhatsAppMessage_media_retry_fixture";
        let anchor = "foundation:WhatsAppMessage_media_retry_anchor";
        let conversation_key = "media-retry-group@g.us";
        let conversation_for_write = conversation.to_string();
        let message_for_write = message.to_string();
        let anchor_for_write = anchor.to_string();
        let future_retry = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let future_retry_for_write = future_retry.clone();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &conversation_for_write,
                            "rdf:type",
                            Object::Iri("foundation:WhatsAppConversation".into()),
                        ),
                        crate::owl::Triple::new(
                            &message_for_write,
                            "rdf:type",
                            Object::Iri("foundation:WhatsAppMessage".into()),
                        ),
                        crate::owl::Triple::new(
                            &anchor_for_write,
                            "rdf:type",
                            Object::Iri("foundation:WhatsAppMessage".into()),
                        ),
                        crate::owl::Triple::new(
                            &conversation_for_write,
                            "foundation:whatsappConversationKey",
                            Object::Literal {
                                value: conversation_key.into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &message_for_write,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write.clone()),
                        ),
                        crate::owl::Triple::new(
                            &message_for_write,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: "media-id|participant@lid|false".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &message_for_write,
                            "foundation:whatsappMessageTimestamp",
                            Object::Literal {
                                value: "2026-11-18T10:00:00Z".into(),
                                datatype: Some("xsd:dateTime".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &message_for_write,
                            "foundation:whatsappMessageMediaStatus",
                            Object::Literal {
                                value: "retry_pending_http_403".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &message_for_write,
                            "foundation:whatsappMessageMediaRetryAfter",
                            Object::DateTime(future_retry_for_write),
                        ),
                        crate::owl::Triple::new(
                            &anchor_for_write,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write),
                        ),
                        crate::owl::Triple::new(
                            &anchor_for_write,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: "anchor-id|participant@lid|false".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &anchor_for_write,
                            "foundation:whatsappMessageTimestamp",
                            Object::Literal {
                                value: "2026-11-18T11:00:00Z".into(),
                                datatype: Some("xsd:dateTime".into()),
                                language: None,
                            },
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                Ok("seeded retry state".to_string())
            })
            .await
            .expect("seed retry state");

        assert!(
            whatsapp_reimport_points(&executor, Default::default(), None)
                .await
                .expect("read future retry")
                .is_empty()
        );
        assert!(whatsapp_next_media_retry_delay(&executor)
            .await
            .expect("read persisted next retry")
            .is_some_and(|delay| delay > std::time::Duration::ZERO));

        let message_for_due = message.to_string();
        executor
            .write(move |conn| {
                crate::owl::Individual::new(&message_for_due)
                    .add_property(
                        conn,
                        "foundation:whatsappMessageMediaRetryAfter",
                        vec![Object::DateTime("2020-01-01T00:00:00Z".into())],
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                Ok("made retry due".to_string())
            })
            .await
            .expect("make retry due");

        let points = whatsapp_reimport_points(&executor, Default::default(), None)
            .await
            .expect("resume due retry after persisted state reload");
        assert_eq!(points.len(), 1);
        assert!(points[0].media_pending);
        assert_eq!(
            whatsapp_next_media_retry_delay(&executor).await.unwrap(),
            Some(std::time::Duration::ZERO)
        );

        assert!(claim_whatsapp_media_download(&executor, message.into())
            .await
            .expect("claim due retry"));
        assert!(!claim_whatsapp_media_download(&executor, message.into())
            .await
            .expect("avoid duplicate in-flight retry"));
        set_whatsapp_media_status_by_iri(&executor, message.into(), "retry_pending_http_403")
            .await
            .expect("persist retryable failure and backoff");
        assert!(whatsapp_next_media_retry_delay(&executor)
            .await
            .expect("read next backoff")
            .is_some_and(|delay| delay > std::time::Duration::ZERO));
    }

    #[tokio::test]
    async fn status_media_retry_claim_and_backoff_are_durable() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let status = "foundation:WhatsAppStatus_retry_fixture";
        let status_for_write = status.to_string();
        executor
            .write(move |conn| {
                crate::owl::Individual::new(&status_for_write)
                    .assert_without_icon(
                        conn,
                        "foundation:WhatsAppStatus",
                        "Status de teste",
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(&status_for_write)
                    .add_property(
                        conn,
                        "foundation:whatsappStatusMediaStatus",
                        vec![Object::Literal {
                            value: "pending".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                Ok("seeded".to_string())
            })
            .await
            .expect("seed isolated status media state");

        assert!(
            claim_whatsapp_status_media_download(&executor, status.into())
                .await
                .unwrap()
        );
        assert!(
            !claim_whatsapp_status_media_download(&executor, status.into())
                .await
                .unwrap()
        );
        let attempt_count = executor
            .read(move |conn| {
                crate::owl::get_literal_property(
                    conn,
                    status,
                    "foundation:whatsappStatusMediaRetryAttempts",
                )
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(attempt_count.as_deref(), Some("1"));

        set_whatsapp_status_media_status(&executor, status.into(), "retry_pending_download")
            .await
            .unwrap();
        assert!(pending_whatsapp_status_media_retries(&executor)
            .await
            .unwrap()
            .is_empty());
        assert!(
            whatsapp_next_media_retry_delay(&executor)
                .await
                .unwrap()
                .unwrap()
                > std::time::Duration::ZERO
        );
    }

    #[tokio::test]
    async fn downloaded_status_media_enqueues_new_revision_atomically_with_attachment() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let status_iri = stable_iri("WhatsAppStatus", "late-media-status");
        let status_key = "late-media-status".to_string();
        let status_for_write = status_iri.clone();
        let key_for_write = status_key.clone();
        let initial_revision = executor
            .write(move |conn| {
                crate::owl::Individual::new(&status_for_write)
                    .assert_without_icon(
                        conn,
                        "foundation:WhatsAppStatus",
                        "Status de mídia tardia",
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                crate::core_ontology::ingestion::enqueue_source_item_with_descriptor(
                    conn,
                    &crate::core_ontology::ingestion::IngestionSourceDescriptor {
                        source_kind: "whatsapp_status",
                        source_type: "publication",
                        source_key: &key_for_write,
                        source_label: Some("Status de mídia tardia"),
                        source_entity: Some(&status_for_write),
                        source_conversation: None,
                    },
                    &status_for_write,
                    &key_for_write,
                )?;
                let item_iri = crate::core_ontology::ingestion::individuals_of_class(
                    conn,
                    "foundation:IngestionItem",
                )?
                .into_iter()
                .find(|iri| {
                    crate::owl::get_literal_property(conn, iri, "foundation:ingestionStableKey")
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some(key_for_write.as_str())
                })
                .ok_or_else(|| "initial ingestion item missing".to_string())?;
                let revision = crate::owl::get_literal_property(
                    conn,
                    &item_iri,
                    "foundation:ingestionContentRevision",
                )
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "initial ingestion revision missing".to_string())?;
                Ok(serde_json::json!({"item": item_iri, "revision": revision}).to_string())
            })
            .await
            .unwrap();
        let initial_state: serde_json::Value = serde_json::from_str(&initial_revision).unwrap();
        let item_iri = initial_state["item"].as_str().unwrap().to_string();
        let initial_revision = initial_state["revision"].as_str().unwrap().to_string();

        let status_for_media = status_iri.clone();
        let key_for_media = status_key.clone();
        let item_count = executor
            .write(move |conn| {
                if !crate::owl::Class::exists(conn, "foundation:File") {
                    crate::owl::Class::new("foundation:File")
                        .assert(
                            conn,
                            crate::owl::ClassType::OwlClass,
                            "File",
                            "attach_file",
                            None,
                            ORIGIN,
                        )
                        .map_err(|error| error.to_string())?;
                }
                crate::owl::Individual::new("foundation:File_late_status_fixture")
                    .assert_without_icon(conn, "foundation:File", "Status image fixture", ORIGIN)
                    .map_err(|error| error.to_string())?;
                foundation_core::eavto::with_transaction(conn, |conn| {
                    crate::owl::Individual::new(&status_for_media)
                        .add_property(
                            conn,
                            "foundation:whatsappStatusAttachment",
                            vec![Object::Iri("foundation:File_late_status_fixture".into())],
                            ORIGIN,
                        )
                        .map_err(|error| error.to_string())?;
                    enqueue_whatsapp_status_ingestion_revision(
                        conn,
                        &status_for_media,
                        &key_for_media,
                    )?;
                    Ok(())
                })?;
                Ok(crate::core_ontology::ingestion::individuals_of_class(
                    conn,
                    "foundation:IngestionItem",
                )?
                .len()
                .to_string())
            })
            .await
            .unwrap();
        assert_eq!(item_count.parse::<usize>().unwrap(), 1);

        let item_for_read = item_iri.clone();
        let state = executor
            .read(move |conn| {
                let item = crate::owl::Individual::get(conn, &item_for_read)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "status ingestion item missing after media retry".to_string())?;
                let value = |predicate: &str| {
                    item.properties
                        .iter()
                        .find(|(property, _)| property == predicate)
                        .and_then(|(_, value)| value.as_literal())
                };
                Ok(serde_json::json!({
                    "status": value("foundation:ingestionItemStatus"),
                    "revision": value("foundation:ingestionContentRevision"),
                })
                .to_string())
            })
            .await
            .unwrap();
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        assert_eq!(state["status"], "Pending");
        assert_ne!(state["revision"], initial_revision);
        let source_context = executor
            .read(move |conn| {
                let session = crate::core_ontology::ingestion::individuals_of_class(
                    conn,
                    "foundation:IngestionSession",
                )?
                .into_iter()
                .find(|iri| {
                    crate::owl::get_literal_property(conn, iri, "foundation:ingestionSourceKey")
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some(status_key.as_str())
                })
                .ok_or_else(|| "publication ingestion session missing".to_string())?;
                crate::core_ontology::ingestion::source_context(conn, &session)
                    .map(|(_, source_type, _, _)| source_type)
            })
            .await
            .unwrap();
        assert_eq!(source_context.as_deref(), Some("publication"));
    }

    #[tokio::test]
    async fn legacy_status_migration_resumes_pages_and_preserves_source_links() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let legacy_conversation = stable_iri("WhatsAppConversation", "status@broadcast");
        let message_a = stable_iri(
            "WhatsAppMessage",
            "status@broadcast|status-a|sender@lid|false",
        );
        let message_b = stable_iri(
            "WhatsAppMessage",
            "status@broadcast|status-b|sender@lid|false",
        );
        let person = stable_iri("WhatsAppPerson", "sender@lid");
        let source = "foundation:IngestionItem_legacy_status_reference".to_string();
        let (
            conversation_for_write,
            message_a_for_write,
            message_b_for_write,
            person_for_write,
            source_for_write,
        ) = (
            legacy_conversation.clone(),
            message_a.clone(),
            message_b.clone(),
            person.clone(),
            source.clone(),
        );
        executor
            .write(move |conn| {
                crate::owl::Individual::new(&conversation_for_write)
                    .assert_without_icon(
                        conn,
                        "foundation:WhatsAppConversation",
                        "Status do WhatsApp",
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[Triple::new(
                        &conversation_for_write,
                        "foundation:whatsappConversationKey",
                        Object::Literal {
                            value: "status@broadcast".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        },
                    )],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(&person_for_write)
                    .assert_without_icon(conn, "foundation:Person", "Alice", ORIGIN)
                    .map_err(|error| error.to_string())?;
                for (message_iri, key, content) in [
                    (
                        &message_a_for_write,
                        "status-a|sender@lid|false",
                        "Publicação A",
                    ),
                    (
                        &message_b_for_write,
                        "status-b|sender@lid|false",
                        "Publicação B",
                    ),
                ] {
                    crate::owl::Individual::new(message_iri)
                        .assert_without_icon(conn, "foundation:WhatsAppMessage", content, ORIGIN)
                        .map_err(|error| error.to_string())?;
                    for triple in [
                        Triple::new(
                            message_iri,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: key.into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        Triple::new(
                            message_iri,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write.clone()),
                        ),
                        Triple::new(
                            message_iri,
                            "foundation:whatsappMessageSender",
                            Object::Iri(person_for_write.clone()),
                        ),
                        Triple::new(
                            message_iri,
                            "foundation:whatsappMessageContent",
                            Object::Literal {
                                value: content.into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        Triple::new(
                            message_iri,
                            "foundation:whatsappMessageTimestamp",
                            Object::DateTime("2026-11-01T12:00:00Z".into()),
                        ),
                        Triple::new(
                            message_iri,
                            "foundation:whatsappMessageMediaStatus",
                            Object::Literal {
                                value: "none".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                    ] {
                        crate::owl::assert_raw_triples_with_tx(conn, &[triple], ORIGIN)
                            .map_err(|error| error.to_string())?;
                    }
                }
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        Triple::new(
                            &source_for_write,
                            "rdf:type",
                            Object::Iri("foundation:IngestionItem".into()),
                        ),
                        Triple::new(
                            &source_for_write,
                            "foundation:ingestionSourceEntity",
                            Object::Iri(message_a_for_write),
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                Ok("fixture seeded".to_string())
            })
            .await
            .expect("seed isolated legacy Status feed");

        let first = executor
            .write(|conn| {
                foundation_core::eavto::with_transaction(conn, |conn| {
                    serde_json::to_string(&migrate_legacy_status_page(conn, 1)?)
                        .map_err(|error| error.to_string())
                })
            })
            .await
            .expect("migrate first fixture page");
        let first: LegacyStatusMigrationPage = serde_json::from_str(&first).unwrap();
        assert_eq!(first.converted, 1);
        assert!(!first.complete);
        assert_eq!(first.blocked_by, None);

        let second = executor
            .write(|conn| {
                foundation_core::eavto::with_transaction(conn, |conn| {
                    serde_json::to_string(&migrate_legacy_status_page(conn, 1)?)
                        .map_err(|error| error.to_string())
                })
            })
            .await
            .expect("resume second fixture page");
        let second: LegacyStatusMigrationPage = serde_json::from_str(&second).unwrap();
        assert_eq!(second.converted, 1);
        assert!(second.complete);

        let status_a = stable_iri("WhatsAppStatus", "status-a|sender@lid");
        let status_b = stable_iri("WhatsAppStatus", "status-b|sender@lid");
        let expected = (
            legacy_conversation.clone(),
            message_a.clone(),
            message_b.clone(),
            status_a.clone(),
            status_b.clone(),
            source.clone(),
        );
        let readback = executor
            .read(move |conn| {
                Ok((
                    crate::owl::Individual::get(conn, &expected.0)
                        .map_err(|error| error.to_string())?
                        .is_some(),
                    crate::owl::Individual::get(conn, &expected.1)
                        .map_err(|error| error.to_string())?
                        .is_some(),
                    crate::owl::Individual::get(conn, &expected.2)
                        .map_err(|error| error.to_string())?
                        .is_some(),
                    crate::owl::get_literal_property(
                        conn,
                        &expected.3,
                        "foundation:whatsappStatusContent",
                    )
                    .map_err(|error| error.to_string())?,
                    crate::owl::get_iri_property(
                        conn,
                        &expected.3,
                        "foundation:whatsappStatusAuthor",
                    )
                    .map_err(|error| error.to_string())?,
                    crate::owl::get_iri_property(
                        conn,
                        &expected.5,
                        "foundation:ingestionSourceEntity",
                    )
                    .map_err(|error| error.to_string())?,
                    crate::owl::Individual::get(conn, &expected.4)
                        .map_err(|error| error.to_string())?
                        .is_some(),
                ))
            })
            .await
            .expect("read migrated fixture entities");
        assert!(!readback.0 && !readback.1 && !readback.2);
        assert_eq!(readback.3.as_deref(), Some("Publicação A"));
        assert_eq!(readback.4.as_deref(), Some(person.as_str()));
        assert_eq!(readback.5.as_deref(), Some(status_a.as_str()));
        assert!(readback.6);
    }

    #[tokio::test]
    async fn interrupted_media_attempt_becomes_retryable_once() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let subject = "foundation:WhatsAppMessage_interrupted_media_fixture";
        let subject_for_write = subject.to_string();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "rdf:type",
                            Object::Iri("foundation:WhatsAppMessage".into()),
                        ),
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "foundation:whatsappMessageMediaStatus",
                            Object::Literal {
                                value: "media_attempting".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                Ok("seeded".to_string())
            })
            .await
            .expect("seed interrupted attempt");

        for expected_count in ["1", "0"] {
            let changed = executor
                .write(move |conn| Ok(migrate_interrupted_media_attempts(conn)?.to_string()))
                .await
                .expect("recover interrupted media attempt");
            assert_eq!(changed, expected_count);
        }

        let subject_for_read = subject.to_string();
        let status = executor
            .read(move |conn| {
                crate::owl::get_literal_property(
                    conn,
                    &subject_for_read,
                    "foundation:whatsappMessageMediaStatus",
                )
                .map_err(|error| error.to_string())
            })
            .await
            .expect("read recovered media status");
        assert_eq!(status.as_deref(), Some("retry_pending_interrupted"));
    }
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn history_message_key_extracts_id_and_sender_direction() {
        assert_eq!(
            parse_history_message_key("message-1|15551234567@s.whatsapp.net|true"),
            Some(("message-1".into(), true))
        );
        assert_eq!(
            parse_history_message_key("message-2|236245045223497@lid|false"),
            Some(("message-2".into(), false))
        );
        assert_eq!(
            parse_history_message_key("malformed|participant|maybe"),
            None
        );
    }

    #[test]
    fn recovery_progress_uses_friendly_conversation_label_without_jid_fallback() {
        assert_eq!(
            whatsapp_recovery_conversation_name("120363@g.us", Some("  Família  ")),
            "Família"
        );
        assert_eq!(
            whatsapp_recovery_conversation_name("120363@g.us", Some("120363@g.us")),
            "Grupo do WhatsApp"
        );
        assert_eq!(
            whatsapp_recovery_conversation_name("5511999999999@s.whatsapp.net", None),
            "Conversa do WhatsApp"
        );
    }

    #[test]
    fn whatsapp_group_title_lookup_only_targets_unresolved_labels() {
        assert!(needs_whatsapp_group_title_lookup(None, "group@g.us"));
        assert!(needs_whatsapp_group_title_lookup(
            Some("Grupo do WhatsApp"),
            "group@g.us"
        ));
        assert!(needs_whatsapp_group_title_lookup(
            Some("group@g.us"),
            "group@g.us"
        ));
        assert!(!needs_whatsapp_group_title_lookup(
            Some("Grupo sem nome disponível"),
            "group@g.us"
        ));
        assert!(!needs_whatsapp_group_title_lookup(
            Some("Família"),
            "group@g.us"
        ));
        assert_eq!(confirmed_whatsapp_group_title("  Família  "), "Família");
        assert_eq!(
            confirmed_whatsapp_group_title("  "),
            "Grupo sem nome disponível"
        );
    }

    #[tokio::test]
    async fn group_title_backfill_is_idempotent_and_preserves_message_links() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let key = "120363000000000000@g.us".to_string();
        let conversation_iri = stable_iri("WhatsAppConversation", &key);
        let message_iri = "foundation:WhatsAppMessage_group_title_fixture".to_string();
        let conversation_for_write = conversation_iri.clone();
        let key_for_write = key.clone();
        let message_for_write = message_iri.clone();
        executor
            .write(move |conn| {
                let active_status = crate::core_ontology::status::resolve_active_status(conn)?;
                ensure_conversation(conn, &key_for_write, None, &active_status)?;
                crate::owl::Individual::new(&message_for_write)
                    .assert_without_icon(
                        conn,
                        "foundation:WhatsAppMessage",
                        "Preserved message",
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(&message_for_write)
                    .add_property(
                        conn,
                        "foundation:whatsappMessageConversation",
                        vec![Object::Iri(conversation_for_write)],
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                Ok("group fixture persisted".to_string())
            })
            .await
            .expect("create group and linked message fixture");

        assert!(persist_whatsapp_group_title(
            &executor,
            key.clone(),
            "Equipe de projeto".into(),
            false
        )
        .await
        .expect("persist confirmed group title"));
        assert!(!persist_whatsapp_group_title(
            &executor,
            key.clone(),
            "Equipe de projeto".into(),
            false
        )
        .await
        .expect("repeat group title backfill"));
        assert!(!persist_whatsapp_group_title(
            &executor,
            key.clone(),
            "Outro título".into(),
            false
        )
        .await
        .expect("do not overwrite an already meaningful title"));

        let conversation_for_read = conversation_iri.clone();
        let message_for_read = message_iri.clone();
        let (label, message_link, candidates, message_exists) = executor
            .read(move |conn| {
                let message_link = crate::owl::get_iri_property(
                    conn,
                    &message_for_read,
                    "foundation:whatsappMessageConversation",
                )
                .map_err(|error| error.to_string())?;
                let label =
                    crate::owl::get_literal_property(conn, &conversation_for_read, "rdfs:label")
                        .map_err(|error| error.to_string())?;
                let message_exists = crate::owl::Individual::get(conn, &message_for_read)
                    .map_err(|error| error.to_string())?
                    .is_some();
                let candidates =
                    crate::owl::Class::get_instances(conn, "foundation:WhatsAppConversation")
                        .map_err(|error| error.to_string())?;
                Ok((label, message_link, candidates, message_exists))
            })
            .await
            .expect("read group title and preserved links");
        assert_eq!(label.as_deref(), Some("Equipe de projeto"));
        assert_eq!(message_link.as_deref(), Some(conversation_iri.as_str()));
        assert!(message_exists);
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.as_str() == conversation_iri)
                .count(),
            1
        );
        assert!(
            persist_whatsapp_group_title(&executor, key, "Novo nome oficial".into(), true,)
                .await
                .expect("apply authoritative group subject update")
        );
        let renamed_iri = conversation_iri.clone();
        let renamed_label = executor
            .read(move |conn| {
                crate::owl::get_literal_property(conn, &renamed_iri, "rdfs:label")
                    .map_err(|error| error.to_string())
            })
            .await
            .expect("read authoritative group rename");
        assert_eq!(renamed_label.as_deref(), Some("Novo nome oficial"));
    }

    #[tokio::test]
    async fn history_group_title_is_kept_and_confirmed_absence_gets_fallback() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let history_key = "120363000000000001@g.us".to_string();
        let absent_key = "120363000000000002@g.us".to_string();
        let history_key_for_write = history_key.clone();
        let absent_key_for_write = absent_key.clone();
        executor
            .write(move |conn| {
                let active_status = crate::core_ontology::status::resolve_active_status(conn)?;
                ensure_conversation(
                    conn,
                    &history_key_for_write,
                    Some("Equipe de história"),
                    &active_status,
                )?;
                ensure_conversation(conn, &absent_key_for_write, None, &active_status)?;
                Ok("history and unnamed group fixtures persisted".to_string())
            })
            .await
            .expect("persist history group fixtures");

        assert!(
            persist_whatsapp_group_title(&executor, absent_key.clone(), "  ".into(), false)
                .await
                .expect("persist confirmed absent subject")
        );
        let history_iri = stable_iri("WhatsAppConversation", &history_key);
        let absent_iri = stable_iri("WhatsAppConversation", &absent_key);
        let (history_label, absent_label) = executor
            .read(move |conn| {
                Ok((
                    crate::owl::get_literal_property(conn, &history_iri, "rdfs:label")
                        .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(conn, &absent_iri, "rdfs:label")
                        .map_err(|error| error.to_string())?,
                ))
            })
            .await
            .expect("read history and absent group labels");
        assert_eq!(history_label.as_deref(), Some("Equipe de história"));
        assert_eq!(absent_label.as_deref(), Some("Grupo sem nome disponível"));
    }

    #[tokio::test]
    async fn existing_group_message_match_keeps_participant_and_conversation_identity() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversation_iri = stable_iri("WhatsAppConversation", "group@g.us");
        let alice_iri = "foundation:WhatsAppMessage_group_alice".to_string();
        let bob_iri = "foundation:WhatsAppMessage_group_bob".to_string();
        let alice_for_write = alice_iri.clone();
        let bob_for_write = bob_iri.clone();
        let conversation_for_write = conversation_iri.clone();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &alice_for_write,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: "same-id|alice@lid|false".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &alice_for_write,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write.clone()),
                        ),
                        crate::owl::Triple::new(
                            &alice_for_write,
                            "foundation:whatsappMessageSender",
                            Object::Iri("foundation:WhatsAppPerson_alice".into()),
                        ),
                        crate::owl::Triple::new(
                            &bob_for_write,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: "same-id|bob@lid|false".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &bob_for_write,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write),
                        ),
                        crate::owl::Triple::new(
                            &bob_for_write,
                            "foundation:whatsappMessageSender",
                            Object::Iri("foundation:WhatsAppPerson_bob".into()),
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                Ok("seeded group messages".to_string())
            })
            .await
            .expect("seed group messages");

        let incoming = IncomingWhatsAppMessage {
            conversation_key: "group@g.us".into(),
            conversation_name: Some("Group".into()),
            message_key: "same-id|alice@lid|false".into(),
            sender: "alice@lid".into(),
            sender_identity: "alice@lid".into(),
            sender_name: Some("Alice".into()),
            sender_is_self: false,
            recipient_identity: "group@g.us".into(),
            recipient_name: Some("Group".into()),
            recipient_is_self: false,
            recipient_is_conversation: true,
            content: "Hi".into(),
            payload_type: "conversation".into(),
            extraction_status: "available".into(),
            raw_payload: None,
            timestamp_seconds: 1_800_000_000,
            media_type: None,
            media: None,
            origin: "history",
        };
        let incoming_for_read = incoming.clone();
        let matched = executor
            .read(move |conn| existing_whatsapp_messages_for_batch(conn, &[incoming_for_read]))
            .await
            .expect("match group sender identity");
        let candidates = matched
            .get(&(conversation_iri, "same-id".into(), false))
            .expect("group source identity found");
        assert_eq!(
            candidates,
            &vec![(alice_iri, "foundation:WhatsAppPerson_alice".into())]
        );
    }

    #[tokio::test]
    async fn replay_replaces_legacy_whatsapp_placeholder_with_real_content() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let subject = "foundation:WhatsAppMessage_placeholder_fixture";
        let subject_for_write = subject.to_string();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "rdf:type",
                            Object::Iri("foundation:WhatsAppMessage".into()),
                        ),
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "foundation:whatsappMessageContent",
                            Object::Literal {
                                value: "[Conteúdo WhatsApp: audio]".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                ensure_message_content(conn, &subject_for_write, "Áudio da reunião")?;
                Ok("updated".to_string())
            })
            .await
            .expect("replace legacy placeholder");

        let subject_for_read = subject.to_string();
        let values = executor
            .read(move |conn| {
                crate::owl::query_by_entity_predicate(
                    conn,
                    &subject_for_read,
                    "foundation:whatsappMessageContent",
                )
                .map(|result| {
                    result
                        .triples
                        .into_iter()
                        .filter_map(|triple| triple.object.as_literal())
                        .collect::<Vec<_>>()
                })
                .map_err(|error| error.to_string())
            })
            .await
            .expect("read current message content");
        assert_eq!(values, vec!["Áudio da reunião"]);
    }

    #[tokio::test]
    async fn legacy_placeholder_migration_removes_fake_content_and_marks_retry() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let subject = "foundation:WhatsAppMessage_legacy_fixture";
        let subject_for_write = subject.to_string();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "rdf:type",
                            Object::Iri("foundation:WhatsAppMessage".into()),
                        ),
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "rdfs:label",
                            Object::Literal {
                                value: "Mari Terra: [Conteúdo WhatsApp: audio]".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "foundation:whatsappMessageContent",
                            Object::Literal {
                                value: "[Conteúdo WhatsApp: audio]".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &subject_for_write,
                            "foundation:whatsappMessageExtractionStatus",
                            Object::Literal {
                                value: "pending_extraction".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                migrate_legacy_message_payload_states(conn)?;
                migrate_legacy_message_payload_states(conn)?;
                Ok("migrated".to_string())
            })
            .await
            .expect("mark legacy placeholder for reimport");

        let subject_for_read = subject.to_string();
        let values = executor
            .read(move |conn| {
                let content = crate::owl::get_literal_property(
                    conn,
                    &subject_for_read,
                    "foundation:whatsappMessageContent",
                )
                .map_err(|error| error.to_string())?;
                let status = crate::owl::get_literal_property(
                    conn,
                    &subject_for_read,
                    "foundation:whatsappMessageExtractionStatus",
                )
                .map_err(|error| error.to_string())?;
                let label = crate::owl::get_literal_property(conn, &subject_for_read, "rdfs:label")
                    .map_err(|error| error.to_string())?;
                Ok((content, status, label))
            })
            .await
            .expect("read migrated placeholder");
        assert_eq!(values.0, None);
        assert_eq!(values.1.as_deref(), Some("reimport_pending"));
        assert_eq!(values.2.as_deref(), Some("Mensagem de Mari Terra"));
    }

    #[tokio::test]
    async fn reimport_queue_uses_next_newer_message_as_history_anchor() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversation = "foundation:WhatsAppConversation_reimport_fixture";
        let target = "foundation:WhatsAppMessage_reimport_target";
        let anchor = "foundation:WhatsAppMessage_reimport_anchor";
        let conversation_key = "15551234567@s.whatsapp.net";
        let conversation_for_write = conversation.to_string();
        let target_for_write = target.to_string();
        let anchor_for_write = anchor.to_string();
        let conversation_key_for_write = conversation_key.to_string();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &conversation_for_write,
                            "foundation:whatsappConversationKey",
                            Object::Literal {
                                value: conversation_key_for_write,
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &target_for_write,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write.clone()),
                        ),
                        crate::owl::Triple::new(
                            &target_for_write,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: "target|15551234567@s.whatsapp.net|false".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &target_for_write,
                            "foundation:whatsappMessageTimestamp",
                            Object::Literal {
                                value: "2026-11-18T10:00:00Z".into(),
                                datatype: Some("xsd:dateTime".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &target_for_write,
                            "foundation:whatsappMessageExtractionStatus",
                            Object::Literal {
                                value: "reimport_pending".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &anchor_for_write,
                            "foundation:whatsappMessageConversation",
                            Object::Iri(conversation_for_write),
                        ),
                        crate::owl::Triple::new(
                            &anchor_for_write,
                            "foundation:whatsappMessageKey",
                            Object::Literal {
                                value: "anchor|15551234567@s.whatsapp.net|false".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            },
                        ),
                        crate::owl::Triple::new(
                            &anchor_for_write,
                            "foundation:whatsappMessageTimestamp",
                            Object::Literal {
                                value: "2026-11-18T10:01:00Z".into(),
                                datatype: Some("xsd:dateTime".into()),
                                language: None,
                            },
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                Ok("fixture".to_string())
            })
            .await
            .expect("create isolated reimport fixture");

        let points = whatsapp_reimport_points(&executor, std::collections::HashSet::new(), None)
            .await
            .expect("read incomplete message queue");
        let point = points
            .iter()
            .find(|point| point.target_message_iri == target)
            .expect("target appears in queue");
        assert_eq!(point.conversation_key, conversation_key);
        assert_eq!(point.anchor_message_id.as_deref(), Some("anchor"));
        assert_eq!(point.anchor_from_me, Some(false));
        assert_eq!(point.anchor_timestamp_ms, Some(1_794_996_060_000));
        assert!(point.content_pending);
        assert!(!point.media_pending);
    }

    #[tokio::test]
    async fn removing_duplicate_conversation_links_preserves_canonical_message_relation() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversation = "foundation:WhatsAppConversation_fixture";
        let message = "foundation:WhatsAppMessage_fixture";
        let conversation_for_write = conversation.to_string();
        let message_for_write = message.to_string();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[
                        crate::owl::Triple::new(
                            &message_for_write,
                            "foundation:whatsappMessageConversation",
                            crate::owl::Object::Iri(conversation_for_write.clone()),
                        ),
                        crate::owl::Triple::new(
                            &conversation_for_write,
                            "foundation:whatsappConversationMessages",
                            crate::owl::Object::Iri(message_for_write),
                        ),
                    ],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
                remove_redundant_conversation_message_links(conn)?;
                Ok("cleanup complete".to_string())
            })
            .await
            .expect("remove legacy duplicate link");

        let conversation_for_read = conversation.to_string();
        let message_for_read = message.to_string();
        let (canonical_count, redundant_count) = executor
            .read(move |conn| {
                let canonical_count = crate::owl::query_by_entity_predicate(
                    conn,
                    &message_for_read,
                    "foundation:whatsappMessageConversation",
                )
                .map_err(|error| error.to_string())?
                .triples
                .len();
                let redundant_count = crate::owl::query_by_entity_predicate(
                    conn,
                    &conversation_for_read,
                    "foundation:whatsappConversationMessages",
                )
                .map_err(|error| error.to_string())?
                .triples
                .len();
                Ok((canonical_count, redundant_count))
            })
            .await
            .expect("read relation counts");
        assert_eq!(canonical_count, 1);
        assert_eq!(redundant_count, 0);
    }

    #[tokio::test]
    async fn legacy_conversations_do_not_infer_recovery_checkpoints() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let make_message =
            |conversation: &str, message_id: &str, timestamp: i64| IncomingWhatsAppMessage {
                conversation_key: conversation.into(),
                conversation_name: None,
                message_key: format!("{message_id}|15551234567@s.whatsapp.net|false"),
                sender: "15551234567@s.whatsapp.net".into(),
                sender_identity: "15551234567@s.whatsapp.net".into(),
                sender_name: Some("Pessoa de teste".into()),
                sender_is_self: false,
                recipient_identity: "self".into(),
                recipient_name: None,
                recipient_is_self: true,
                recipient_is_conversation: false,
                content: message_id.into(),
                payload_type: "conversation".into(),
                extraction_status: "available".into(),
                raw_payload: None,
                timestamp_seconds: timestamp,
                media_type: None,
                media: None,
                origin: "history",
            };
        persist_received_messages(
            &executor,
            vec![
                make_message("111@s.whatsapp.net", "older-1", 1_800_000_001),
                make_message("111@s.whatsapp.net", "older-2", 1_800_000_002),
                make_message("222@s.whatsapp.net", "newer-1", 1_800_000_010),
            ],
        )
        .await
        .expect("persist history cursor fixtures");

        let points = whatsapp_history_recovery_points(&executor)
            .await
            .expect("read history recovery cursors");
        assert!(points.is_empty());
        let coverage = whatsapp_history_coverage_summary(&executor).await.unwrap();
        assert!(!coverage.is_complete());
    }

    fn fixture_path() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("isolated WhatsApp ontology fixture");
        let path = directory.path().join("whatsapp-fixture.sqlite");
        (directory, path)
    }

    #[tokio::test]
    async fn history_client_enables_history_and_rejects_duplicate_subscriber() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let bot = whatsapp_rust::prelude::Bot::builder()
            .with_backend_arc(Arc::new(OntologyWhatsAppBackend::new(executor)))
            .build().await.unwrap();
        let client = bot.client();
        client.set_skip_history_sync(false);
        assert!(!client.skip_history_sync_enabled());
        let receiver = client.subscribe_history_sync(8).await.unwrap();
        assert!(client.subscribe_history_sync(8).await.is_err());
        drop(receiver);
        assert!(client.subscribe_history_sync(8).await.is_ok());
    }

    #[tokio::test]
    async fn checkpoint_survives_partial_page_restart_and_replay() {
        let (_directory, path) = fixture_path();
        let key = "fixture-checkpoint@s.whatsapp.net";
        let iri = stable_iri("WhatsAppConversation", key);
        let executor = fixture_executor(&path);
        executor.write(|conn| {
            crate::owl::assert_raw_triples_with_tx(conn, &[Triple::new("foundation:CheckpointPartialFixture", RECOVERY_CHECKPOINT_PROPERTIES[0], Object::Literal { value: "partial".into(), datatype: Some("xsd:string".into()), language: None })], ORIGIN).map_err(|e| e.to_string())?;
            Ok("partial".into())
        }).await.unwrap();
        assert!(executor.read(|conn| read_recovery_checkpoint(conn, "foundation:CheckpointPartialFixture")).await.is_err());
        executor.write(|conn| {
            let triples: Vec<_> = ["one", "two"].into_iter().map(|id| Triple::new("foundation:CheckpointMultipleFixture", RECOVERY_CHECKPOINT_PROPERTIES[0], Object::Literal { value: id.into(), datatype: Some("xsd:string".into()), language: None })).collect();
            crate::owl::assert_raw_triples_with_tx(conn, &triples, ORIGIN).map_err(|e| e.to_string())?;
            Ok("multiple".into())
        }).await.unwrap();
        assert!(executor.read(|conn| read_recovery_checkpoint(conn, "foundation:CheckpointMultipleFixture")).await.is_err());
        let make_message = |id: usize| IncomingWhatsAppMessage {
            conversation_key: key.into(), conversation_name: None,
            message_key: format!("{id}|15551234567@s.whatsapp.net|false"),
            sender: "15551234567@s.whatsapp.net".into(), sender_identity: "15551234567@s.whatsapp.net".into(), sender_name: None,
            sender_is_self: false, recipient_identity: "self".into(), recipient_name: None,
            recipient_is_self: true, recipient_is_conversation: false, content: id.to_string(),
            payload_type: "conversation".into(), extraction_status: "available".into(), raw_payload: None,
            timestamp_seconds: 1_800_000_000 + id as i64, media_type: None, media: None, origin: "history",
        };
        persist_received_messages(&executor, vec![make_message(200)]).await.unwrap();
        let seed_iri = iri.clone();
        executor.write(move |conn| {
            let values = [Object::Literal { value: "200".into(), datatype: Some("xsd:string".into()), language: None }, Object::Integer(1_800_000_200_000), Object::Boolean(false), Object::Literal { value: "confirmed".into(), datatype: Some("xsd:string".into()), language: None }];
            let triples: Vec<_> = RECOVERY_CHECKPOINT_PROPERTIES.into_iter().zip(values).map(|(p,v)| Triple::new(&seed_iri, p, v)).collect();
            crate::owl::assert_raw_triples_with_tx(conn, &triples, ORIGIN).map_err(|e| e.to_string())?;
            Ok("seed".into())
        }).await.unwrap();
        let confirmed = WhatsAppRecoveryCheckpoint { message_id: "200".into(), timestamp_ms: 1_800_000_200_000, from_me: false, state: WhatsAppRecoveryCheckpointState::Confirmed };
        let rollback_iri = iri.clone();
        let aborted = executor.write(move |conn| crate::owl::with_transaction(conn, |conn| {
            crate::owl::Individual::new(&rollback_iri).add_property(conn, RECOVERY_CHECKPOINT_PROPERTIES[0], vec![Object::Literal { value: "incomplete".into(), datatype: Some("xsd:string".into()), language: None }], ORIGIN).map_err(|e| e.to_string())?;
            Err::<String, String>("synthetic crash".into())
        })).await;
        assert!(aborted.is_err());
        let read_iri = iri.clone();
        assert_eq!(executor.read(move |conn| read_recovery_checkpoint(conn, &read_iri)).await.unwrap(), Some(confirmed.clone()));
        let mut pending = confirmed.clone(); pending.state = WhatsAppRecoveryCheckpointState::Pending;
        update_recovery_checkpoint(&executor, key.into(), confirmed, pending.clone()).await.unwrap();
        persist_received_messages(&executor, (100..109).map(make_message).collect()).await.unwrap();
        drop(executor);
        let reopened = fixture_executor(&path);
        let check_iri = iri.clone();
        assert_eq!(reopened.read(move |conn| read_recovery_checkpoint(conn, &check_iri)).await.unwrap(), Some(pending.clone()));
        assert_eq!(whatsapp_history_recovery_points(&reopened).await.unwrap()[0].oldest_message_id, "200");
        persist_received_messages(&reopened, (100..150).map(make_message).collect()).await.unwrap();
        assert_eq!(reopened.read(|conn| crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage").map(|items| items.len()).map_err(|e| e.to_string())).await.unwrap(), 51);
        let next = WhatsAppRecoveryCheckpoint { message_id: "100".into(), timestamp_ms: 1_800_000_100_000, from_me: false, state: WhatsAppRecoveryCheckpointState::Confirmed };
        let (first, second) = tokio::join!(
            update_recovery_checkpoint(&reopened, key.into(), pending.clone(), next.clone()),
            update_recovery_checkpoint(&reopened, key.into(), pending.clone(), next.clone()),
        );
        assert_ne!(first.is_ok(), second.is_ok());
        assert!(update_recovery_checkpoint(&reopened, key.into(), pending, next.clone()).await.is_err());
        drop(reopened);
        let reopened = fixture_executor(&path);
        assert_eq!(reopened.read(move |conn| read_recovery_checkpoint(conn, &iri)).await.unwrap(), Some(next));
        let bootstrap_key = "bootstrap-fixture@s.whatsapp.net";
        let mut bootstrap_message = make_message(250);
        bootstrap_message.conversation_key = bootstrap_key.into();
        persist_received_messages(&reopened, vec![bootstrap_message]).await.unwrap();
        let bootstrap = WhatsAppRecoveryCheckpoint { message_id: "250".into(), timestamp_ms: 1_800_000_250_000, from_me: false, state: WhatsAppRecoveryCheckpointState::BootstrapPending };
        assert!(begin_bootstrap_checkpoint(&reopened, bootstrap_key.into(), bootstrap.clone()).await.unwrap());
        let send_failure = crate::commands::whatsapp::settle_history_page(true, || async { Err("simulated transport failure".into()) }, || async { Ok(()) }).await;
        assert!(send_failure.is_err());
        drop(reopened);
        let reopened = fixture_executor(&path);
        assert!(!whatsapp_history_recovery_points(&reopened).await.unwrap().iter().any(|point| point.conversation_key == bootstrap_key));
        assert!(!begin_bootstrap_checkpoint(&reopened, bootstrap_key.into(), bootstrap.clone()).await.unwrap());
        let bootstrap_iri = stable_iri("WhatsAppConversation", bootstrap_key);
        assert_eq!(reopened.read(move |conn| read_recovery_checkpoint(conn, &bootstrap_iri)).await.unwrap(), Some(bootstrap));
        let confirmed_key = "bootstrap-confirmed-fixture@s.whatsapp.net";
        let mut confirmed_message = make_message(251);
        confirmed_message.conversation_key = confirmed_key.into();
        persist_received_messages(&reopened, vec![confirmed_message]).await.unwrap();
        let bootstrap_confirmed = WhatsAppRecoveryCheckpoint { message_id: "251".into(), timestamp_ms: 1_800_000_251_000, from_me: false, state: WhatsAppRecoveryCheckpointState::BootstrapPending };
        assert!(begin_bootstrap_checkpoint(&reopened, confirmed_key.into(), bootstrap_confirmed.clone()).await.unwrap());
        confirm_bootstrap_checkpoint(&reopened, confirmed_key.into(), bootstrap_confirmed).await.unwrap();
        assert!(whatsapp_history_recovery_points(&reopened).await.unwrap().iter().any(|point| point.conversation_key == confirmed_key));
    }

    fn fixture_executor(path: &std::path::Path) -> DbExecutor {
        let mut conn = foundation_core::eavto::initialize_db(path)
            .expect("initialize isolated ontology database");
        foundation_core::owl::seed_icon_library(&mut conn);
        if crate::core_ontology::status::resolve_active_status(&conn).is_err() {
            crate::owl::Individual::new("foundation:TestActiveStatus")
                .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
                .expect("seed active status for isolated ontology fixture");
        }
        if crate::owl::Class::get_instances(&conn, "foundation:Status")
            .expect("read status fixture")
            .into_iter()
            .all(|iri| {
                crate::owl::get_literal_property(&conn, &iri, "rdfs:label")
                    .ok()
                    .flatten()
                    .as_deref()
                    != Some("Vivo")
            })
        {
            crate::owl::Individual::new("foundation:TestLivingStatus")
                .assert_without_icon(&mut conn, "foundation:Status", "Vivo", "whatsapp-test")
                .expect("seed living status for isolated ontology fixture");
        }
        if crate::owl::Individual::get(&conn, "foundation:ThisUser")
            .expect("read current user fixture")
            .is_none()
        {
            crate::owl::Individual::new("foundation:ThisUser")
                .assert_without_icon(
                    &mut conn,
                    "foundation:Person",
                    "Usuário de teste",
                    "whatsapp-test",
                )
                .expect("seed current user for isolated ontology fixture");
        }
        crate::core_ontology::ingestion::sync_schema(&mut conn)
            .expect("install ingestion schema in isolated fixture");
        crate::core_ontology::whatsapp::sync_schema(&mut conn)
            .expect("install WhatsApp schema in isolated fixture");
        DbExecutor::new(conn, path.to_path_buf())
    }

    #[tokio::test]
    async fn protocol_state_round_trips_after_reopening_ontology_database() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let backend = OntologyWhatsAppBackend::new(executor.clone());

        backend
            .put_sessions_batch(&[
                (Arc::from("chat-a"), bytes::Bytes::from_static(b"session-a")),
                (Arc::from("chat-b"), bytes::Bytes::from_static(b"session-b")),
            ])
            .await
            .expect("persist protocol session batch");
        backend
            .put_identity("contact@wa", [31; 32])
            .await
            .expect("persist identity");
        backend
            .store_prekey(7, b"pre-key", false)
            .await
            .expect("persist pre-key");
        backend
            .store_sent_message("chat-a", "msg-1", b"payload")
            .await
            .expect("persist sent-message retry payload");
        drop(backend);
        drop(executor);

        let reopened = fixture_executor(&path);
        let backend = OntologyWhatsAppBackend::new(reopened.clone());
        assert_eq!(
            backend
                .get_session("chat-a")
                .await
                .expect("read session")
                .unwrap()
                .as_ref(),
            b"session-a"
        );
        assert_eq!(
            backend
                .load_identity("contact@wa")
                .await
                .expect("read identity"),
            Some([31; 32])
        );
        assert_eq!(
            backend
                .load_prekey(7)
                .await
                .expect("read pre-key")
                .unwrap()
                .as_ref(),
            b"pre-key"
        );
        assert_eq!(
            backend
                .take_sent_message("chat-a", "msg-1")
                .await
                .expect("atomic take"),
            Some(b"payload".to_vec())
        );
        assert_eq!(
            backend
                .take_sent_message("chat-a", "msg-1")
                .await
                .expect("take is idempotent"),
            None
        );
    }

    #[tokio::test]
    async fn prekey_mark_uploaded_does_not_resurrect_a_removed_key() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let backend = OntologyWhatsAppBackend::new(executor);
        backend
            .store_prekey(9, b"one-time", false)
            .await
            .expect("persist key");
        backend.remove_prekey(9).await.expect("consume key");
        backend
            .mark_prekeys_uploaded(&[9])
            .await
            .expect("mark uploaded snapshot");
        assert_eq!(backend.load_prekey(9).await.expect("check key"), None);
    }

    #[tokio::test]
    async fn history_import_persists_before_explicit_ingestion_enqueue() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let history = IncomingWhatsAppMessage {
            conversation_key: "conversation-42".into(),
            conversation_name: Some("Budget planning".into()),
            message_key: "wamid-1|person-7|false".into(),
            sender: "person-7".into(),
            sender_identity: "person-7".into(),
            sender_name: Some("João".into()),
            sender_is_self: false,
            recipient_identity: "self".into(),
            recipient_name: None,
            recipient_is_self: true,
            recipient_is_conversation: false,
            content: "[Conteúdo WhatsApp: audio]".into(),
            payload_type: "legacy_unknown".into(),
            extraction_status: "reimport_pending".into(),
            raw_payload: None,
            timestamp_seconds: 1_800_000_000,
            media_type: None,
            media: None,
            origin: "history",
        };
        let live_duplicate = IncomingWhatsAppMessage {
            message_key: "wamid-1|person-alt|false".into(),
            content: "Replayed payload".into(),
            payload_type: "audioMessage".into(),
            extraction_status: "available".into(),
            timestamp_seconds: 1_800_000_001,
            origin: "history",
            ..history.clone()
        };

        assert_eq!(
            persist_whatsapp_batch(
                &executor,
                vec![IncomingWhatsAppConversation {
                    key: "conversation-42".into(),
                    name: Some("Budget planning".into()),
                    history_end_type: None,
                }],
                vec![history.clone()],
            )
            .await
            .expect("persist history item"),
            1
        );
        let legacy_source_iri =
            stable_iri("WhatsAppMessage", "conversation-42|wamid-1|person-7|false");
        let legacy_stable_key = format!("conversation-42|{}", history.message_key);
        let legacy_source_for_seed = legacy_source_iri.clone();
        let legacy_stable_key_for_seed = legacy_stable_key.clone();
        executor
            .write(move |conn| {
                foundation_core::eavto::with_transaction(conn, |conn| {
                    let prior_items = crate::owl::query_by_predicate_object(
                        conn,
                        "foundation:ingestionSourceEntity",
                        &legacy_source_for_seed,
                    )
                    .map_err(|error| error.to_string())?
                    .triples;
                    for item in prior_items {
                        let existing = crate::owl::query_by_entity(conn, &item.subject)
                            .map_err(|error| error.to_string())?
                            .triples;
                        crate::owl::retract_raw_triples(conn, &existing, "whatsapp_test")
                            .map_err(|error| error.to_string())?;
                    }
                    let conversation_iri = stable_iri("WhatsAppConversation", "conversation-42");
                    crate::core_ontology::ingestion::enqueue_source_item_with_context(
                        conn,
                        "whatsapp",
                        "conversation-42",
                        &legacy_source_for_seed,
                        &legacy_stable_key_for_seed,
                        Some((&conversation_iri, "Budget planning")),
                    )?;
                    Ok(String::new())
                })
            })
            .await
            .expect("seed legacy stable-key item from pre-upgrade state");
        let legacy_source_for_read = legacy_source_iri.clone();
        let seeded_legacy_item_iri = executor
            .read(move |conn| {
                crate::owl::query_by_predicate_object(
                    conn,
                    "foundation:ingestionSourceEntity",
                    &legacy_source_for_read,
                )
                .map(|result| result.triples.first().map(|triple| triple.subject.clone()))
                .map_err(|error| error.to_string())
            })
            .await
            .expect("read seeded legacy item")
            .expect("seeded source item exists");
        assert_eq!(
            persist_whatsapp_batch(
                &executor,
                vec![IncomingWhatsAppConversation {
                    key: "conversation-42".into(),
                    name: Some("Budget planning".into()),
                    history_end_type: None,
                }],
                vec![live_duplicate],
            )
            .await
            .expect("replay same item as live"),
            0
        );
        assert_eq!(
            whatsapp_history_message_count(&executor)
                .await
                .expect("count persisted history messages"),
            1
        );

        let expected_iri = stable_iri("WhatsAppMessage", "conversation-42|wamid-1|person-7|false");
        let expected_iri_for_read = expected_iri.clone();
        let alternate_iri = stable_iri(
            "WhatsAppMessage",
            "conversation-42|wamid-1|person-alt|false",
        );
        let entity = executor
            .read(move |conn| {
                crate::owl::Individual::get(conn, &expected_iri_for_read)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "WhatsApp message entity was not persisted".to_string())
            })
            .await
            .expect("read persisted entity");
        assert!(entity
            .types
            .iter()
            .any(|kind| kind.iri == "foundation:WhatsAppMessage"));
        assert!(entity.properties.iter().any(|(property, value)| property
            == "foundation:whatsappMessageContent"
            && value.as_literal().as_deref() == Some("Replayed payload")));
        assert!(entity.properties.iter().any(|(property, value)| property
            == "foundation:whatsappMessageKey"
            && value.as_literal().as_deref() == Some("wamid-1|person-alt|false")));
        assert!(entity.properties.iter().any(|(property, value)| property
            == "foundation:whatsappMessageTimestamp"
            && value.as_literal().as_deref()
                == Some(
                    chrono::DateTime::from_timestamp(1_800_000_001, 0)
                        .unwrap()
                        .to_rfc3339()
                        .as_str()
                )));
        assert!(executor
            .read(move |conn| {
                crate::owl::Individual::get(conn, &alternate_iri)
                    .map(|entity| entity.is_none())
                    .map_err(|error| error.to_string())
            })
            .await
            .expect("check no duplicate entity"));
        assert!(entity
            .properties
            .iter()
            .any(|(property, _)| property == "foundation:whatsappMessageConversation"));
        let conversation_iri = stable_iri("WhatsAppConversation", "conversation-42");
        let has_reverse_message_link = executor
            .read(move |conn| {
                crate::owl::query_by_entity_predicate(
                    conn,
                    &conversation_iri,
                    "foundation:whatsappConversationMessages",
                )
                .map(|result| {
                    result
                        .triples
                        .iter()
                        .any(|triple| triple.object.as_iri() == Some(expected_iri.as_str()))
                })
                .map_err(|error| error.to_string())
            })
            .await
            .expect("read conversation message collection");
        assert!(!has_reverse_message_link);

        let queue_after_persistence = executor
            .read(|conn| {
                foundation_core::eavto::query::get_by_predicate(conn, "foundation:ingestionSession")
                    .map(|result| result.triples.len())
                    .map_err(|error| error.to_string())
            })
            .await
            .expect("read queue linkage committed with source message");
        assert_eq!(queue_after_persistence, 1);
        let expected_legacy_item = seeded_legacy_item_iri;
        let reused_item_iri = executor
            .read(move |conn| {
                crate::owl::query_by_predicate_object(
                    conn,
                    "foundation:ingestionSourceEntity",
                    &legacy_source_iri,
                )
                .map(|result| result.triples.first().map(|triple| triple.subject.clone()))
                .map_err(|error| error.to_string())
            })
            .await
            .expect("read reused legacy item");
        assert_eq!(
            reused_item_iri.as_deref(),
            Some(expected_legacy_item.as_str()),
            "replaying the source message must reuse the exact item IRI created by the ingestion schema"
        );
    }

    #[tokio::test]
    async fn whatsapp_source_and_ingestion_item_commit_together_and_replay_after_restart() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversation_key = "atomic-restart.whatsapp.net";
        let make_message = |index: usize| IncomingWhatsAppMessage {
            conversation_key: conversation_key.into(),
            conversation_name: Some("Atomic restart fixture".into()),
            message_key: format!("message-{index}|15551234567.whatsapp.net|false"),
            sender: "15551234567.whatsapp.net".into(),
            sender_identity: "15551234567.whatsapp.net".into(),
            sender_name: Some("Fixture sender".into()),
            sender_is_self: false,
            recipient_identity: "self".into(),
            recipient_name: None,
            recipient_is_self: true,
            recipient_is_conversation: false,
            content: format!("Persisted source content {index}"),
            payload_type: "conversation".into(),
            extraction_status: "available".into(),
            raw_payload: None,
            timestamp_seconds: 1_800_000_000 + index as i64,
            media_type: None,
            media: None,
            origin: "history",
        };
        let messages = (0..101).map(make_message).collect::<Vec<_>>();
        let mut committed_chunks = 0usize;
        let interrupted =
            persist_whatsapp_batch_with_boundary(&executor, Vec::new(), messages.clone(), || {
                committed_chunks += 1;
                if committed_chunks == 1 {
                    Err("simulated process interruption after first durable chunk".into())
                } else {
                    Ok(())
                }
            })
            .await;
        assert_eq!(
            interrupted.unwrap_err(),
            "simulated process interruption after first durable chunk"
        );
        let partial_counts = executor
            .read(|conn| {
                let messages = crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                    .map_err(|error| error.to_string())?;
                let items = crate::owl::Class::get_instances(conn, "foundation:IngestionItem")
                    .map_err(|error| error.to_string())?;
                Ok((messages.len(), items.len()))
            })
            .await
            .expect("read atomically persisted first chunk");
        assert_eq!(partial_counts, (100, 100));

        drop(executor);
        let executor = fixture_executor(&path);
        let mut replay_writes = 0usize;
        assert_eq!(
            persist_whatsapp_batch_with_boundary(&executor, Vec::new(), messages.clone(), || {
                replay_writes += 1;
                Ok(())
            },)
            .await
            .expect("replay whole source page after reopening database"),
            1
        );
        assert_eq!(replay_writes, 1, "only the missing message is dispatched");
        let mut duplicate_writes = 0usize;
        assert_eq!(
            persist_whatsapp_batch_with_boundary(&executor, Vec::new(), messages, || {
                duplicate_writes += 1;
                Ok(())
            },)
            .await
            .expect("replay already committed source page"),
            0
        );
        assert_eq!(
            duplicate_writes, 0,
            "confirmed messages are not dispatched again"
        );
        let final_counts = executor
            .read(|conn| {
                let messages = crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                    .map_err(|error| error.to_string())?;
                let items = crate::owl::Class::get_instances(conn, "foundation:IngestionItem")
                    .map_err(|error| error.to_string())?;
                Ok((messages.len(), items.len()))
            })
            .await
            .expect("verify replay did not duplicate source or queue entities");
        assert_eq!(final_counts, (101, 101));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn history_page_retries_only_failed_message_after_reopen() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let messages = (1..=100)
            .map(|index| IncomingWhatsAppMessage {
                conversation_key: "retry-fixture@s.whatsapp.net".into(),
                conversation_name: Some("Retry fixture".into()),
                message_key: format!("message-{index}|15551234567@s.whatsapp.net|false"),
                sender: "15551234567@s.whatsapp.net".into(),
                sender_identity: "15551234567@s.whatsapp.net".into(),
                sender_name: Some("Fixture sender".into()),
                sender_is_self: false,
                recipient_identity: "self".into(),
                recipient_name: None,
                recipient_is_self: true,
                recipient_is_conversation: false,
                content: format!("Fixture {index}"),
                payload_type: "conversation".into(),
                extraction_status: "available".into(),
                raw_payload: None,
                timestamp_seconds: 1_800_000_000 + index as i64,
                media_type: None,
                media: None,
                origin: "history",
            })
            .collect::<Vec<_>>();
        let failed_key = messages[36].message_key.clone();
        let failed_iri = stable_iri(
            "WhatsAppMessage",
            &format!("{}|{}", messages[36].conversation_key, failed_key),
        );
        let mut commits = 0;
        let progress_reader = executor.clone();
        let result = persist_whatsapp_batch_with_failure(
            &executor,
            Vec::new(),
            messages.clone(),
            || {
                commits += 1;
                let durable_count = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(progress_reader.read(|conn| {
                        crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                            .map(|entities| entities.len())
                            .map_err(|error| error.to_string())
                    }))
                })?;
                if durable_count < commits {
                    return Err(format!(
                        "progress {commits} exceeds {durable_count} committed messages"
                    ));
                }
                Ok(())
            },
            Some(&failed_key),
            None,
        )
        .await;
        let ack_count = std::sync::atomic::AtomicUsize::new(0);
        let reject_count = std::sync::atomic::AtomicUsize::new(0);
        let settled = crate::commands::whatsapp::settle_history_page(
            result.is_ok(),
            || async {
                ack_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(!settled);
        assert_eq!(ack_count.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(reject_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(result.unwrap_err(), "simulated message write failure");
        assert_eq!(commits, 99);
        let missing = executor
            .read(move |conn| {
                crate::owl::Individual::get(conn, &failed_iri)
                    .map(|entity| entity.is_none())
                    .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert!(missing);
        drop(executor);
        let executor = fixture_executor(&path);
        let mut replay_commits = 0;
        let inserted =
            persist_whatsapp_batch_with_boundary(&executor, Vec::new(), messages.clone(), || {
                replay_commits += 1;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!((inserted, replay_commits), (1, 1));
        let settled = crate::commands::whatsapp::settle_history_page(
            true,
            || async {
                ack_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(settled);
        assert_eq!(ack_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            persist_received_messages(&executor, messages)
                .await
                .unwrap(),
            0
        );
        let count = executor
            .read(|conn| {
                crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                    .map(|entities| entities.len())
                    .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(count, 100);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coverage_commit_partial_failure_is_retryable_before_ack() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversations = (0..101)
            .map(|index| IncomingWhatsAppConversation {
                key: format!("coverage-{index}@s.whatsapp.net"),
                name: Some(format!("Coverage {index}")),
                history_end_type: Some(1),
            })
            .collect::<Vec<_>>();
        let pending = conversations
            .iter()
            .cloned()
            .map(|mut item| {
                item.history_end_type = None;
                item
            })
            .collect();
        persist_whatsapp_batch(&executor, pending, Vec::new())
            .await
            .unwrap();
        let result = persist_whatsapp_batch_with_boundary(
            &executor,
            conversations.clone(),
            Vec::new(),
            || Err("stop after coverage batch".into()),
        )
        .await;
        assert!(result.is_err());
        let ack = AtomicUsize::new(0);
        let reject = AtomicUsize::new(0);
        let settled = crate::commands::whatsapp::settle_history_page(
            result.is_ok(),
            || async {
                ack.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(!settled);
        assert_eq!(ack.load(Ordering::SeqCst), 0);
        assert_eq!(reject.load(Ordering::SeqCst), 1);
        let partial = whatsapp_history_coverage_summary(&executor).await.unwrap();
        let terminal = executor.read(|conn| Ok(crate::owl::query_by_predicate_literal_value(conn, "foundation:whatsappHistoryCoverageState", "exhausted").map_err(|e| e.to_string())?.triples.len())).await.unwrap();
        assert_eq!((partial.discovered, partial.exhausted, terminal), (101, 0, 100));
        assert!(!partial.is_complete());
        drop(executor);
        let executor = fixture_executor(&path);
        persist_whatsapp_batch(&executor, conversations.clone(), Vec::new())
            .await
            .unwrap();
        let completed = whatsapp_history_coverage_summary(&executor).await.unwrap();
        let terminal = executor.read(|conn| Ok(crate::owl::query_by_predicate_literal_value(conn, "foundation:whatsappHistoryCoverageState", "exhausted").map_err(|e| e.to_string())?.triples.len())).await.unwrap();
        assert_eq!((completed.discovered, completed.exhausted, terminal), (101, 0, 101));
        assert!(!completed.is_complete());
        persist_whatsapp_batch(&executor, conversations, Vec::new())
            .await
            .unwrap();
        assert_eq!(
            whatsapp_history_coverage_summary(&executor).await.unwrap(),
            completed
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn synthetic_history_page_rejects_failed_message_then_acks_replay() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use whatsapp_rust::waproto::{buffa::Message as _, buffa::MessageField, whatsapp as wa};

        async fn coverage(executor: &DbExecutor, key: &str) -> Option<String> {
            let iri = stable_iri("WhatsAppConversation", key);
            executor.read(move |conn| crate::owl::get_literal_property(conn, &iri, "foundation:whatsappHistoryCoverageState").map_err(|e| e.to_string())).await.unwrap()
        }

        fn stored_zlib(data: &[u8]) -> Vec<u8> {
            let mut output = vec![0x78, 0x01];
            let total_chunks = data.len().div_ceil(65535);
            for (index, chunk) in data.chunks(65535).enumerate() {
                output.push(u8::from(index + 1 == total_chunks));
                let len = chunk.len() as u16;
                output.extend_from_slice(&len.to_le_bytes());
                output.extend_from_slice(&(!len).to_le_bytes());
                output.extend_from_slice(chunk);
            }
            let (mut a, mut b) = (1u32, 0u32);
            for byte in data {
                a = (a + u32::from(*byte)) % 65521;
                b = (b + a) % 65521;
            }
            output.extend_from_slice(&((b << 16) | a).to_be_bytes());
            output
        }

        let chat = "synthetic-page@s.whatsapp.net";
        let participant = "15551234567@s.whatsapp.net";
        let sync = wa::HistorySync {
            conversations: vec![wa::Conversation {
                id: chat.to_owned(),
                end_of_history_transfer_type: Some(wa::conversation::EndOfHistoryTransferType::COMPLETE_AND_NO_MORE_MESSAGE_REMAIN_ON_PRIMARY),
                messages: (1..=100)
                    .map(|index| wa::HistorySyncMsg {
                        message: MessageField::some(wa::WebMessageInfo {
                            key: MessageField::some(wa::MessageKey {
                                remote_jid: Some(chat.to_owned()),
                                from_me: Some(false),
                                id: Some(format!("message-{index}")),
                                participant: Some(participant.to_owned()),
                            }),
                            message: MessageField::some(wa::Message {
                                conversation: Some(format!("Synthetic {index}")),
                                ..Default::default()
                            }),
                            message_timestamp: Some(1_800_000_000 + index),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let encoded = sync.encode_to_vec();
        let compressed = stored_zlib(&encoded);
        let payload = || {
            Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
                bytes::Bytes::copy_from_slice(&compressed),
                encoded.len(),
                0,
                None,
                None,
            ))
        };
        let (_directory, path) = fixture_path();
        let attachments = tempfile::tempdir().unwrap();
        let ack = AtomicUsize::new(0);
        let reject = AtomicUsize::new(0);
        let failed_key = format!("message-87|{participant}|false");
        let start = std::time::Instant::now();
        let executor = fixture_executor(&path);
        let failed_coverage = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let failed = crate::commands::whatsapp::process_history_page(
            payload(),
            crate::commands::whatsapp::HistoryPageTelemetry::default(),
            async |mut receiver| {
                while let Some((mut conversation, messages, statuses)) = receiver.recv().await {
                    assert!(statuses.is_empty());
                    crate::commands::whatsapp::defer_history_coverage(
                        &mut conversation,
                        &failed_coverage,
                    )
                    .unwrap();
                    if let Err(error) = persist_whatsapp_batch_with_failure(
                        &executor,
                        vec![conversation],
                        messages,
                        || Ok(()),
                        Some(&failed_key),
                        Some(attachments.path()),
                    )
                    .await
                    {
                        return Some(error);
                    }
                }
                None
            },
            || async { Err("should not finalize failed page".into()) },
            || {},
            || async {
                assert_eq!(coverage(&executor, chat).await.as_deref(), Some("exhausted"));
                ack.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(!failed);
        assert_eq!(ack.load(Ordering::SeqCst), 0);
        assert_eq!(reject.load(Ordering::SeqCst), 1);
        let failed_conversation = stable_iri("WhatsAppConversation", chat);
        assert_eq!(executor.read(move |conn| read_recovery_checkpoint(conn, &failed_conversation)).await.unwrap(), None);
        assert!(!whatsapp_history_coverage_summary(&executor)
            .await
            .unwrap()
            .is_complete());
        drop(executor);
        let executor = fixture_executor(&path);
        let coverage_error_deferred = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let mut coverage_error_inserted = 0usize;
        let coverage_failure = crate::commands::whatsapp::process_history_page(
            payload(),
            crate::commands::whatsapp::HistoryPageTelemetry::default(),
            async |mut receiver| {
                while let Some((mut conversation, messages, statuses)) = receiver.recv().await {
                    assert!(statuses.is_empty());
                    crate::commands::whatsapp::defer_history_coverage(
                        &mut conversation,
                        &coverage_error_deferred,
                    )
                    .unwrap();
                    match persist_whatsapp_batch_with_failure(
                        &executor,
                        vec![conversation],
                        messages,
                        || Ok(()),
                        None,
                        Some(attachments.path()),
                    )
                    .await
                    {
                        Ok(count) => coverage_error_inserted += count,
                        Err(error) => return Some(error),
                    }
                }
                None
            },
            || async { Err("simulated coverage failure".into()) },
            || {},
            || async {
                ack.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(!coverage_failure);
        assert_eq!(coverage_error_inserted, 1);
        assert_eq!(ack.load(Ordering::SeqCst), 0);
        assert!(!whatsapp_history_coverage_summary(&executor)
            .await
            .unwrap()
            .is_complete());
        drop(executor);
        let executor = fixture_executor(&path);
        let mut replayed = 0usize;
        let deferred = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let bootstrap = WhatsAppRecoveryCheckpoint { message_id: "message-0".into(), timestamp_ms: 1_800_000_000_000, from_me: false, state: WhatsAppRecoveryCheckpointState::BootstrapPending };
        let acknowledged = crate::commands::whatsapp::process_history_page(
            payload(),
            crate::commands::whatsapp::HistoryPageTelemetry::default(),
            async |mut receiver| {
                while let Some((mut conversation, messages, statuses)) = receiver.recv().await {
                    assert!(statuses.is_empty());
                    crate::commands::whatsapp::defer_history_coverage(&mut conversation, &deferred)
                        .unwrap();
                    match persist_whatsapp_batch_with_failure(
                        &executor,
                        vec![conversation],
                        messages,
                        || Ok(()),
                        None,
                        Some(attachments.path()),
                    )
                    .await
                    {
                        Ok(count) => replayed += count,
                        Err(error) => return Some(error),
                    }
                }
                None
            },
            || async {
                let conversations = std::mem::take(&mut *deferred.lock().unwrap())
                    .into_values()
                    .collect();
                persist_whatsapp_batch(&executor, conversations, Vec::new())
                    .await?;
                assert!(begin_bootstrap_checkpoint(&executor, chat.into(), bootstrap.clone()).await?);
                Ok(())
            },
            || {},
            || async {
                assert_eq!(coverage(&executor, chat).await.as_deref(), Some("exhausted"));
                let iri = stable_iri("WhatsAppConversation", chat);
                assert_eq!(executor.read(move |conn| read_recovery_checkpoint(conn, &iri)).await.unwrap(), Some(bootstrap.clone()));
                ack.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(acknowledged);
        confirm_bootstrap_checkpoint(&executor, chat.into(), bootstrap).await.unwrap();
        assert_eq!(ack.load(Ordering::SeqCst), 1);
        assert_eq!(coverage(&executor, chat).await.as_deref(), Some("exhausted"));
        assert!(whatsapp_history_coverage_summary(&executor).await.unwrap().is_complete());
        assert_eq!(replayed, 0);
        let total = executor
            .read(|conn| {
                crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                    .map(|items| items.len())
                    .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(total, 100);
        eprintln!(
            "synthetic_history_ack elapsed_ms={} replayed={replayed}",
            start.elapsed().as_millis()
        );
        let invalid_payload = Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
            bytes::Bytes::from_static(b"invalid zlib"),
            32,
            0,
            None,
            None,
        ));
        let invalid = crate::commands::whatsapp::process_history_page(
            invalid_payload,
            crate::commands::whatsapp::HistoryPageTelemetry::default(),
            async |mut receiver| {
                while receiver.recv().await.is_some() {}
                None
            },
            || async { Ok(()) },
            || {},
            || async {
                ack.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(!invalid);
        assert_eq!(ack.load(Ordering::SeqCst), 1);
        assert_eq!(reject.load(Ordering::SeqCst), 3);

        let mut corrupted = encoded.clone();
        corrupted.extend_from_slice(&[0x12, 0x01, 0xff]);
        let corrupt_compressed = stored_zlib(&corrupted);
        let (_late_dir, late_path) = fixture_path();
        let late_executor = fixture_executor(&late_path);
        let late_coverage = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let mut batches = 0usize;
        let late_result = crate::commands::whatsapp::process_history_page(
            Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
                bytes::Bytes::from(corrupt_compressed),
                corrupted.len(),
                0,
                None,
                None,
            )),
            crate::commands::whatsapp::HistoryPageTelemetry::default(),
            async |mut receiver| {
                while let Some((mut conversation, messages, statuses)) = receiver.recv().await {
                    assert!(statuses.is_empty());
                    batches += 1;
                    crate::commands::whatsapp::defer_history_coverage(
                        &mut conversation,
                        &late_coverage,
                    )
                    .unwrap();
                    if let Err(error) = persist_whatsapp_batch_with_failure(
                        &late_executor,
                        vec![conversation],
                        messages,
                        || Ok(()),
                        None,
                        Some(attachments.path()),
                    )
                    .await
                    {
                        return Some(error);
                    }
                }
                None
            },
            || async { Err("must not finalize after skipped conversation".into()) },
            || {},
            || async {
                ack.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(!late_result);
        assert!(batches >= 2);
        assert!(!whatsapp_history_coverage_summary(&late_executor)
            .await
            .unwrap()
            .is_complete());
        assert_eq!(ack.load(Ordering::SeqCst), 1);
        assert_eq!(reject.load(Ordering::SeqCst), 4);

        let empty_sync = wa::HistorySync { conversations: vec![wa::Conversation {
            id: "empty-terminal@s.whatsapp.net".into(),
            end_of_history_transfer_type: Some(wa::conversation::EndOfHistoryTransferType::COMPLETE_AND_NO_MORE_MESSAGE_REMAIN_ON_PRIMARY),
            ..Default::default()
        }, wa::Conversation {
            id: "status@broadcast".into(),
            end_of_history_transfer_type: Some(wa::conversation::EndOfHistoryTransferType::COMPLETE_AND_NO_MORE_MESSAGE_REMAIN_ON_PRIMARY),
            ..Default::default()
        }], ..Default::default() };
        let empty_encoded = empty_sync.encode_to_vec();
        let empty_compressed = stored_zlib(&empty_encoded);
        let (_empty_dir, empty_path) = fixture_path();
        let empty_executor = fixture_executor(&empty_path);
        let empty_coverage = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let empty_result = crate::commands::whatsapp::process_history_page(
            Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
                bytes::Bytes::from(empty_compressed),
                empty_encoded.len(),
                0,
                None,
                None,
            )),
            crate::commands::whatsapp::HistoryPageTelemetry::default(),
            async |mut receiver| {
                while let Some((mut conversation, messages, statuses)) = receiver.recv().await {
                    assert!(messages.is_empty() && statuses.is_empty());
                    assert_ne!(conversation.key, "status@broadcast");
                    crate::commands::whatsapp::defer_history_coverage(
                        &mut conversation,
                        &empty_coverage,
                    )
                    .unwrap();
                    persist_whatsapp_batch(&empty_executor, vec![conversation], Vec::new())
                        .await
                        .unwrap();
                }
                None
            },
            || async {
                let conversations = std::mem::take(&mut *empty_coverage.lock().unwrap())
                    .into_values()
                    .collect();
                persist_whatsapp_batch(&empty_executor, conversations, Vec::new())
                    .await
                    .map(|_| ())
            },
            || {},
            || async {
                ack.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || async {
                reject.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(empty_result);
        let summary = whatsapp_history_coverage_summary(&empty_executor)
            .await
            .unwrap();
        assert_eq!(summary.discovered, 1);
        assert!(!summary.is_complete());
    }

    #[tokio::test]
    async fn history_coverage_requires_explicit_terminal_end_type() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let conversations = vec![
            IncomingWhatsAppConversation {
                key: "chat-complete".into(),
                name: Some("Complete".into()),
                history_end_type: Some(1),
            },
            IncomingWhatsAppConversation {
                key: "chat-no-access".into(),
                name: Some("No access".into()),
                history_end_type: Some(3),
            },
            IncomingWhatsAppConversation {
                key: "chat-pending".into(),
                name: Some("Pending".into()),
                history_end_type: Some(2),
            },
        ];
        persist_whatsapp_batch(&executor, conversations, Vec::new())
            .await
            .expect("persist coverage signals");

        let summary = whatsapp_history_coverage_summary(&executor)
            .await
            .expect("summarize coverage");
        assert_eq!(summary.discovered, 3);
        assert_eq!(summary.exhausted, 0);
        assert_eq!(summary.no_access, 0);
        assert_eq!(summary.pending_without_anchor, 3);
        assert!(!summary.is_complete());
        assert!(!summary.is_terminal_with_gaps());
    }

    #[tokio::test]
    async fn linked_device_is_restored_from_ontology_without_exposing_credentials() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let backend = OntologyWhatsAppBackend::new(executor.clone());
        assert!(!backend
            .has_paired_device()
            .await
            .expect("check empty store"));

        let mut device = whatsapp_rust::wacore::store::Device::new();
        device.pn = Some(
            "15551234567@s.whatsapp.net"
                .parse()
                .expect("valid fixture JID"),
        );
        whatsapp_rust::wacore::store::traits::DeviceStore::save(&backend, &device)
            .await
            .expect("persist linked device in isolated ontology");
        assert!(backend
            .has_paired_device()
            .await
            .expect("detect linked device"));
        drop(backend);
        drop(executor);

        let reopened = OntologyWhatsAppBackend::new(fixture_executor(&path));
        assert!(reopened
            .has_paired_device()
            .await
            .expect("restore linked device"));
        let restored = whatsapp_rust::wacore::store::traits::DeviceStore::load(&reopened)
            .await
            .expect("read persisted device")
            .expect("device exists");
        assert!(restored.pn.is_some());
    }

    #[tokio::test]
    async fn clearing_protocol_session_keeps_imported_messages_and_allows_repair() {
        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let backend = OntologyWhatsAppBackend::new(executor.clone());
        let mut device = whatsapp_rust::wacore::store::Device::new();
        device.pn = Some(
            "15551234567@s.whatsapp.net"
                .parse()
                .expect("valid fixture JID"),
        );
        whatsapp_rust::wacore::store::traits::DeviceStore::save(&backend, &device)
            .await
            .expect("persist linked device in isolated ontology");
        persist_received_messages(
            &executor,
            vec![IncomingWhatsAppMessage {
                conversation_key: "conversation-keep".into(),
                conversation_name: Some("Keep this history".into()),
                message_key: "message-keep|person-1|false".into(),
                sender: "person-1".into(),
                sender_identity: "person-1".into(),
                sender_name: None,
                sender_is_self: false,
                recipient_identity: "self".into(),
                recipient_name: None,
                recipient_is_self: true,
                recipient_is_conversation: false,
                content: "Imported content remains available".into(),
                payload_type: "conversation".into(),
                extraction_status: "available".into(),
                raw_payload: None,
                timestamp_seconds: 1_800_000_000,
                media_type: None,
                media: None,
                origin: "history",
            }],
        )
        .await
        .expect("persist imported message");

        backend
            .clear_protocol_state()
            .await
            .expect("clear only protocol credentials");

        assert!(!backend
            .has_paired_device()
            .await
            .expect("session can be paired again"));
        let message_iri = stable_iri(
            "WhatsAppMessage",
            "conversation-keep|message-keep|person-1|false",
        );
        let message = executor
            .read(move |conn| {
                crate::owl::Individual::get(conn, &message_iri)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "imported message was removed with protocol state".to_string())
            })
            .await
            .expect("imported message remains persisted");
        assert!(message.properties.iter().any(|(property, value)| {
            property == "foundation:whatsappMessageContent"
                && value.as_literal().as_deref() == Some("Imported content remains available")
        }));
    }

    #[tokio::test]
    #[ignore = "manual isolated WhatsApp import performance baseline"]
    async fn benchmark_synthetic_whatsapp_import_baseline() {
        use std::time::{Duration, Instant};

        const ROUNDS: usize = 3;
        const CONVERSATIONS: usize = 20;
        const MESSAGES_PER_CONVERSATION: usize = 20;

        fn synthetic_messages(round: usize, conversation: usize) -> Vec<IncomingWhatsAppMessage> {
            (0..MESSAGES_PER_CONVERSATION)
                .map(|message| IncomingWhatsAppMessage {
                    conversation_key: format!("benchmark-{round}-{conversation}@s.whatsapp.net"),
                    conversation_name: Some(format!("Benchmark conversation {conversation}")),
                    message_key: format!(
                        "benchmark-{round}-{conversation}-{message}|15551234567@s.whatsapp.net|false"
                    ),
                    sender: "15551234567@s.whatsapp.net".into(),
                    sender_identity: "15551234567@s.whatsapp.net".into(),
                    sender_name: Some("Pessoa de benchmark".into()),
                    sender_is_self: false,
                    recipient_identity: "self".into(),
                    recipient_name: None,
                    recipient_is_self: true,
                    recipient_is_conversation: false,
                    content: format!("Mensagem sintética {round}-{conversation}-{message}"),
                    payload_type: "conversation".into(),
                    extraction_status: "available".into(),
                    raw_payload: None,
                    timestamp_seconds: 1_800_000_000 + (conversation * 100 + message) as i64,
                    media_type: None,
                    media: None,
                    origin: "history",
                })
                .collect()
        }

        fn percentile_95(samples: &mut [Duration]) -> Duration {
            samples.sort_unstable();
            samples[((samples.len() * 95).div_ceil(100)).saturating_sub(1)]
        }

        let mut rates = Vec::with_capacity(ROUNDS);
        for round in 0..ROUNDS {
            let (_directory, path) = fixture_path();
            let executor = fixture_executor(&path);
            let mut write_latencies = Vec::with_capacity(CONVERSATIONS);
            let started = Instant::now();
            let mut committed_unique = 0usize;
            let mut replay_duplicates = 0usize;
            let mut latest_message_iri = String::new();
            let mut batches = Vec::with_capacity(CONVERSATIONS);

            for conversation in 0..CONVERSATIONS {
                let batch = synthetic_messages(round, conversation);
                latest_message_iri = stable_iri(
                    "WhatsAppMessage",
                    &format!(
                        "benchmark-{round}-{conversation}@s.whatsapp.net|benchmark-{round}-{conversation}-{}|15551234567@s.whatsapp.net|false",
                        MESSAGES_PER_CONVERSATION - 1
                    ),
                );
                let write_started = Instant::now();
                committed_unique += persist_received_messages(&executor, batch.clone())
                    .await
                    .expect("persist synthetic conversation batch");
                write_latencies.push(write_started.elapsed());
                batches.push(batch);
            }
            let import_elapsed = started.elapsed();
            let expected = CONVERSATIONS * MESSAGES_PER_CONVERSATION;
            assert_eq!(
                committed_unique, expected,
                "round {round} unique commit count"
            );

            // Measure retry/idempotency separately so duplicate upserts do not
            // contaminate the unique-import throughput measurement.
            for batch in batches {
                replay_duplicates += persist_received_messages(&executor, batch)
                    .await
                    .expect("replay synthetic conversation batch");
            }
            assert_eq!(replay_duplicates, 0, "round {round} duplicate replay count");
            let rate = committed_unique as f64 / import_elapsed.as_secs_f64() * 60.0;
            rates.push(rate);
            let write_p95 = percentile_95(&mut write_latencies);

            let mut read_latencies = Vec::with_capacity(100);
            for _ in 0..100 {
                let iri = latest_message_iri.clone();
                let read_started = Instant::now();
                executor
                    .read(move |conn| {
                        crate::owl::Individual::get(conn, &iri)
                            .map_err(|error| error.to_string())?
                            .ok_or_else(|| "benchmark message not found".to_string())
                    })
                    .await
                    .expect("read persisted synthetic message");
                read_latencies.push(read_started.elapsed());
            }
            let read_p95 = percentile_95(&mut read_latencies);

            eprintln!(
                "WHATSAPP_IMPORT_BASELINE round={round} unique_committed={committed_unique} replay_duplicates={replay_duplicates} elapsed_ms={} unique_per_min={rate:.2} write_batch_p95_ms={:.2} point_read_p95_ms={:.2}",
                import_elapsed.as_millis(),
                write_p95.as_secs_f64() * 1000.0,
                read_p95.as_secs_f64() * 1000.0,
            );
        }

        rates.sort_by(f64::total_cmp);
        eprintln!(
            "WHATSAPP_IMPORT_BASELINE median_unique_per_min={:.2} rounds={ROUNDS} conversations_per_round={CONVERSATIONS} messages_per_conversation={MESSAGES_PER_CONVERSATION}",
            rates[rates.len() / 2]
        );
    }

    #[test]
    #[ignore = "manual isolated WhatsApp import and active search rebuild benchmark"]
    fn benchmark_whatsapp_during_search_rebuild() {
        use std::time::{Duration, Instant};

        const MODE: &str = "FOUNDATION_WHATSAPP_PERF_MODE";
        const DB: &str = "FOUNDATION_WHATSAPP_PERF_DB";
        const INDEX: &str = "FOUNDATION_WHATSAPP_PERF_INDEX";
        const TEST: &str = "whatsapp_store::tests::benchmark_whatsapp_during_search_rebuild";
        const SEED_LABELS: usize = 8_000;
        const IMPORT_COUNT: usize = 1_000;
        const INTERACTIONS: usize = 100;
        const INTERACTION_INTERVAL: Duration = Duration::from_secs(1);

        fn messages(prefix: &str, count: usize) -> Vec<IncomingWhatsAppMessage> {
            (0..count)
                .map(|index| IncomingWhatsAppMessage {
                    conversation_key: format!("benchmark-{}@s.whatsapp.net", index % 20),
                    conversation_name: Some(format!("Benchmark {}", index % 20)),
                    message_key: format!("{prefix}-{index}|15551234567@s.whatsapp.net|false"),
                    sender: "15551234567@s.whatsapp.net".into(),
                    sender_identity: "15551234567@s.whatsapp.net".into(),
                    sender_name: Some("Synthetic sender".into()),
                    sender_is_self: false,
                    recipient_identity: "self".into(),
                    recipient_name: None,
                    recipient_is_self: true,
                    recipient_is_conversation: false,
                    content: format!("Synthetic {prefix} {index}"),
                    payload_type: "conversation".into(),
                    extraction_status: "available".into(),
                    raw_payload: None,
                    timestamp_seconds: 1_800_000_000 + index as i64,
                    media_type: None,
                    media: None,
                    origin: "history",
                })
                .collect()
        }

        fn p95(mut samples: Vec<Duration>) -> f64 {
            samples.sort_unstable();
            samples[(samples.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1000.0
        }

        let mode = std::env::var(MODE).ok();
        if mode.is_none() {
            let dir = tempfile::tempdir().expect("isolated benchmark directory");
            let supplied_seed = std::env::var_os("FOUNDATION_WHATSAPP_PERF_SEED");
            let seed = supplied_seed
                .as_ref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| dir.path().join("seed.sqlite"));
            let exe = std::env::current_exe().expect("test binary");
            if supplied_seed.is_none() {
                let seed_output = std::process::Command::new(&exe)
                    .args(["--exact", TEST, "--ignored", "--nocapture"])
                    .env(MODE, "seed")
                    .env(DB, &seed)
                    .output()
                    .expect("seed subprocess");
                assert!(
                    seed_output.status.success(),
                    "seed failed: {} {}",
                    String::from_utf8_lossy(&seed_output.stdout),
                    String::from_utf8_lossy(&seed_output.stderr)
                );
            }
            let temp_root = std::fs::canonicalize(std::env::temp_dir()).expect("temporary root");
            let seed_path = std::fs::canonicalize(&seed).expect("closed synthetic seed");
            assert!(
                seed_path.starts_with(&temp_root),
                "benchmark seed must be inside the temporary directory"
            );
            let seed_hash = hex::encode(sha2::Sha256::digest(
                std::fs::read(&seed_path).expect("read closed synthetic seed"),
            ));
            let rounds = std::env::var("FOUNDATION_WHATSAPP_PERF_ROUNDS")
                .ok()
                .map(|value| value.parse::<usize>().expect("valid round count"))
                .unwrap_or(3);
            assert!((1..=20).contains(&rounds), "round count out of range");
            eprintln!(
                "WHATSAPP_REBUILD_BENCH seed_sha256={} rounds={} seed_labels={} import_count={} interactions={} interval_ms={}",
                seed_hash, rounds, SEED_LABELS, IMPORT_COUNT, INTERACTIONS, INTERACTION_INTERVAL.as_millis()
            );
            for round in 0..rounds {
                let db = dir.path().join(format!("round-{round}.sqlite"));
                std::fs::copy(&seed, &db).expect("copy closed seed database");
                let index = dir.path().join(format!("index-{round}"));
                let output = std::process::Command::new(&exe)
                    .args(["--exact", TEST, "--ignored", "--nocapture"])
                    .env(MODE, "run")
                    .env(DB, &db)
                    .env(INDEX, &index)
                    .output()
                    .expect("benchmark subprocess");
                print!("{}", String::from_utf8_lossy(&output.stdout));
                eprint!("{}", String::from_utf8_lossy(&output.stderr));
                assert!(output.status.success(), "benchmark round {round} failed");
            }
            return;
        }

        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let path = std::path::PathBuf::from(std::env::var_os(DB).expect("fixture path"));
                let temp_root = std::fs::canonicalize(std::env::temp_dir()).expect("temporary root");
                let parent = std::fs::canonicalize(path.parent().expect("fixture parent"))
                    .expect("fixture directory");
                assert!(parent.starts_with(&temp_root), "fixture must be temporary");
                let log_dir = parent.join("benchmark-logs");
                foundation_core::paths::configure(
                    "FoundationSyntheticBenchmark",
                    "synthetic.sqlite",
                    log_dir.to_str().expect("temporary log path"),
                );
                foundation_core::paths::set_foundation_dir(parent.join("benchmark-files"));
                let working = parent.join(format!("benchmark-seed-{}.sqlite", Uuid::new_v4()));
                let executor = if mode.as_deref() == Some("seed") {
                    fixture_executor(&working)
                } else {
                    foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path)
                        .expect("open initialized fixture without application startup")
                };
                if mode.as_deref() == Some("seed") {
                    executor
                        .write(|conn| {
                            let triples = (0..SEED_LABELS)
                                .map(|index| {
                                    Triple::new(
                                        &format!("test:benchmark-label-{index}"),
                                        "rdfs:label",
                                        Object::Literal {
                                            value: format!("Synthetic benchmark entity {index}"),
                                            datatype: Some("xsd:string".into()),
                                            language: None,
                                        },
                                    )
                                })
                                .collect::<Vec<_>>();
                            crate::owl::assert_raw_triples_with_tx(
                                conn,
                                &triples,
                                "isolated-benchmark",
                            )
                            .map_err(|error| error.to_string())?;
                            crate::owl::Individual::new("foundation:BenchmarkBlackboard")
                                .assert_without_icon(
                                    conn,
                                    "foundation:Blackboard",
                                    "Synthetic benchmark board",
                                    "isolated-benchmark",
                                )
                                .map_err(|error| error.to_string())?;
                            crate::owl::Individual::new("foundation:BenchmarkWriteBlackboard")
                                .assert_without_icon(conn, "foundation:Blackboard", "Synthetic write board", "isolated-benchmark")
                                .map_err(|error| error.to_string())?;
                            for index in 0..10 {
                                crate::commands::widget::owl_insert_widget(
                                    conn,
                                    &crate::commands::widget::Widget {
                                        id: format!("foundation:BenchmarkWidgetSeed{index}"),
                                        widget_type: "whatsapp_hub".into(),
                                        entity_id: format!("test:benchmark-label-{index}"),
                                        position: crate::commands::widget::Position {
                                            x: index as f64 * 10.0,
                                            y: index as f64 * 10.0,
                                        },
                                        width: 400.0,
                                        window_state: crate::commands::widget::WindowState::Normal,
                                        blackboard_iri: "foundation:BenchmarkBlackboard".into(),
                                        system_managed: false,
                                        spec_template_iri: None,
                                    },
                                )?;
                            }
                            Ok(String::new())
                        })
                        .await
                        .expect("seed labeled synthetic entities");
                    executor.read(|conn| {
                        let widgets = crate::commands::widget::owl_get_widgets_for_blackboard_bounded(conn, "foundation:BenchmarkBlackboard", 500, 0)?;
                        if widgets.len() != 10 {
                            return Err(format!("synthetic seed board has {} widgets", widgets.len()));
                        }
                        Ok(String::new())
                    }).await.expect("validate synthetic seed board");
                    let seeded = persist_received_messages(&executor, messages("seed", 100))
                        .await
                        .expect("seed conversations");
                    assert_eq!(seeded, 100);
                    assert!(
                        tokio::task::spawn_blocking(foundation_core::search::is_initialized)
                            .await
                            .expect("wait for fixture seed index"),
                        "fixture seed index failed to initialize"
                    );
                    foundation_core::eavto::test_helpers::snapshot_isolated_fixture(
                        &executor, &working, &path,
                    )
                    .await
                    .expect("checkpoint and snapshot seeded fixture");
                    return;
                }
                executor.read(|conn| {
                    crate::commands::whatsapp::whatsapp_hub_conversations_page_read(conn, None, None, Some(20), "synthetic-benchmark-warmup")?;
                    crate::commands::widget::owl_get_widgets_for_blackboard_bounded(conn, "foundation:BenchmarkBlackboard", 500, 0)?;
                    let iri = stable_iri("WhatsAppConversation", "benchmark-0@s.whatsapp.net");
                    crate::owl::Individual::get(conn, &iri).map_err(|error| error.to_string())?.ok_or_else(|| "synthetic conversation missing".to_string())?;
                    Ok(String::new())
                }).await.expect("warm synthetic reads");
                executor.write_with_priority(crate::write_priority::USER_ACTION, |conn| {
                    crate::commands::widget::owl_insert_widget(conn, &crate::commands::widget::Widget {
                        id: "foundation:BenchmarkWidgetWarmup".into(), widget_type: "inspector".into(),
                        entity_id: "test:benchmark-label-0".into(),
                        position: crate::commands::widget::Position { x: 0.0, y: 0.0 },
                        width: 400.0, window_state: crate::commands::widget::WindowState::Normal,
                        blackboard_iri: "foundation:BenchmarkWriteBlackboard".into(), system_managed: false,
                        spec_template_iri: None,
                    })?;
                    Ok(String::new())
                }).await.expect("warm synthetic writer");
                let index = std::path::PathBuf::from(std::env::var_os(INDEX).expect("index path"));
                let rebuild_executor = executor.clone();
                let index_for_task = index.clone();
                let rebuild_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
                let rebuild_active_task = rebuild_active.clone();
                let mut rebuild = tokio::spawn(async move {
                    let rebuild_started = Instant::now();
                    let result = rebuild_executor
                        .read(move |conn| {
                            foundation_core::search::init(&index_for_task, conn);
                            Ok(String::new())
                        })
                        .await;
                    rebuild_active_task.store(false, std::sync::atomic::Ordering::SeqCst);
                    eprintln!("WHATSAPP_REBUILD_DURATION elapsed_ms={:.3}", rebuild_started.elapsed().as_secs_f64() * 1000.0);
                    result
                });
                tokio::time::timeout(Duration::from_secs(60), async {
                    while !index.exists() {
                        if rebuild.is_finished() {
                            let result = (&mut rebuild).await;
                            let log_path = foundation_core::diagnostics::get_log_file_path().unwrap();
                            let log = std::fs::read_to_string(log_path).unwrap_or_default();
                            panic!("index initialization ended before observation: {result:?}; {log}");
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("index initialization did not start");
                let attempts = foundation_core::search::test_helpers::initialization_lock_attempts();
                let search_executor = executor.clone();
                let call = crate::ai::functions::ToolCall {
                    name: "search".into(),
                    arguments: serde_json::json!({"query": "Synthetic benchmark entity", "limit": 5}),
                };
                let read_call = call.clone();
                let probe = tokio::spawn(async move {
                    crate::process_automation::tool_loop::dispatch_sync_db_tool(
                        &search_executor,
                        "search",
                        move |conn| serde_json::to_string(
                            &crate::ai::functions::execute_read_only_tool(conn, &read_call)
                        ).map_err(|error| error.to_string()),
                        move |conn| serde_json::to_string(
                            &crate::ai::functions::execute_tool(conn, &call, None, None)
                        ).map_err(|error| error.to_string()),
                    ).await
                });
                tokio::time::timeout(Duration::from_secs(60), async {
                    while foundation_core::search::test_helpers::initialization_lock_attempts() == attempts {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("search did not reach index mutex");
                assert!(!probe.is_finished() && !rebuild.is_finished(), "rebuild completed before the workload");

                let import_executor = executor.clone();
                let import_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
                let import_active_task = import_active.clone();
                let import = tokio::spawn(async move {
                    let started = Instant::now();
                    let committed = persist_received_messages(&import_executor, messages("run", IMPORT_COUNT)).await;
                    let elapsed = started.elapsed();
                    import_active_task.store(false, std::sync::atomic::Ordering::SeqCst);
                    (committed, elapsed)
                });
                let workload_started = Instant::now();
                let mut interactions = tokio::task::JoinSet::new();
                for kind in ["hub", "board", "conversation", "p0"] {
                    let executor = executor.clone();
                    let rebuild_active = rebuild_active.clone();
                    let import_active = import_active.clone();
                    interactions.spawn(async move {
                        let mut samples = Vec::with_capacity(INTERACTIONS);
                        for index in 0..INTERACTIONS {
                            assert!(import_active.load(std::sync::atomic::Ordering::SeqCst), "import ended before all interaction samples started");
                            let started = Instant::now();
                            let start_offset = workload_started.elapsed();
                            let rebuild_at_start = rebuild_active.load(std::sync::atomic::Ordering::SeqCst);
                            let import_at_start = import_active.load(std::sync::atomic::Ordering::SeqCst);
                            let timings = std::sync::Arc::new(std::sync::Mutex::new(None));
                            match kind {
                                "hub" | "board" | "conversation" => {
                                    let timings_in_read = timings.clone();
                                    executor.read(move |conn| {
                                        let closure_started = Instant::now();
                                        let admission_spawn = started.elapsed();
                                        let result = match kind {
                                            "hub" => crate::commands::whatsapp::whatsapp_hub_conversations_page_read(
                                                conn, None, None, Some(20), "synthetic-benchmark",
                                            ),
                                            "board" => {
                                                let widgets = crate::commands::widget::owl_get_widgets_for_blackboard_bounded(
                                                    conn, "foundation:BenchmarkBlackboard", 500, 0,
                                                )?;
                                                if widgets.len() != 10 {
                                                    return Err(format!("synthetic measured board changed: {} widgets", widgets.len()));
                                                }
                                                Ok(String::new())
                                            },
                                            "conversation" => {
                                                let iri = stable_iri("WhatsAppConversation", "benchmark-0@s.whatsapp.net");
                                                crate::owl::Individual::get(conn, &iri)
                                                    .map_err(|error| error.to_string())?
                                                    .ok_or_else(|| "synthetic conversation missing".to_string())?;
                                                Ok(String::new())
                                            },
                                            _ => unreachable!(),
                                        };
                                        *timings_in_read.lock().unwrap() = Some((admission_spawn, closure_started.elapsed()));
                                        result
                                    }).await.expect("read synthetic interaction")
                                },
                                "p0" => {
                                    let timings_in_write = timings.clone();
                                    executor.write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
                                        let closure_started = Instant::now();
                                        let queue_wait = started.elapsed();
                                        crate::commands::widget::owl_insert_widget(conn, &crate::commands::widget::Widget {
                                            id: format!("foundation:BenchmarkWidgetInteraction{index}"),
                                            widget_type: "inspector".into(),
                                            entity_id: format!("test:benchmark-label-{index}"),
                                            position: crate::commands::widget::Position { x: index as f64 * 10.0, y: index as f64 * 10.0 },
                                            width: 400.0,
                                            window_state: crate::commands::widget::WindowState::Normal,
                                            blackboard_iri: "foundation:BenchmarkWriteBlackboard".into(),
                                            system_managed: false,
                                            spec_template_iri: None,
                                        })?;
                                        *timings_in_write.lock().unwrap() = Some((queue_wait, closure_started.elapsed()));
                                        Ok(String::new())
                                    }).await.expect("commit synthetic user write")
                                },
                                _ => unreachable!(),
                            };
                            let elapsed = started.elapsed();
                            let rebuild_at_end = rebuild_active.load(std::sync::atomic::Ordering::SeqCst);
                            let import_at_end = import_active.load(std::sync::atomic::Ordering::SeqCst);
                            let write_timing = *timings.lock().unwrap();
                            samples.push((kind, index, start_offset, elapsed, rebuild_at_start, rebuild_at_end, import_at_start, import_at_end, write_timing));
                            tokio::time::sleep_until(tokio::time::Instant::from_std(started + INTERACTION_INTERVAL)).await;
                        }
                        samples
                    });
                }
                let mut hub_times = Vec::new();
                let mut board_times = Vec::new();
                let mut conversation_times = Vec::new();
                let mut write_times = Vec::new();
                let mut writes_during_rebuild = 0;
                while let Some(samples) = interactions.join_next().await {
                    for (kind, index, start, elapsed, rebuild_start, rebuild_end, import_start, import_end, timing) in samples.expect("interaction task") {
                    let (queue_ms, closure_ms) = timing.map(|(queue, closure)| (queue.as_secs_f64() * 1000.0, closure.as_secs_f64() * 1000.0)).unwrap_or((-1.0, -1.0));
                    eprintln!("WHATSAPP_REBUILD_SAMPLE kind={kind} index={index} start_ms={:.3} duration_ms={:.3} rebuild_start={rebuild_start} rebuild_end={rebuild_end} import_start={import_start} import_end={import_end} admission_spawn_or_queue_ms={queue_ms:.3} closure_ms={closure_ms:.3}", start.as_secs_f64() * 1000.0, elapsed.as_secs_f64() * 1000.0);
                    match kind {
                        "hub" => hub_times.push(elapsed),
                        "board" => board_times.push(elapsed),
                        "conversation" => conversation_times.push(elapsed),
                        "p0" => { write_times.push(elapsed); if rebuild_end { writes_during_rebuild += 1; } },
                        _ => unreachable!(),
                    }
                    }
                }
                let (committed, elapsed) = import.await.unwrap();
                let committed = committed.expect("import synthetic messages");
                assert_eq!(committed, IMPORT_COUNT);
                if std::env::var_os("FOUNDATION_BENCH_ALLOW_BLOCKED").is_none() {
                    assert!(writes_during_rebuild > 0, "no write completed during index rebuild");
                }
                rebuild.await.unwrap().expect("index task");
                let search_json = probe.await.unwrap().expect("search call");
                assert!(
                    foundation_core::search::is_initialized(),
                    "Tantivy index failed to initialize"
                );
                let search_result: crate::ai::functions::ToolResult =
                    serde_json::from_str(&search_json).expect("search result JSON");
                assert!(search_result.success, "search failed after rebuild");
                let replayed = persist_received_messages(&executor, messages("run", IMPORT_COUNT))
                    .await
                    .expect("replay synthetic messages");
                assert_eq!(replayed, 0);
                eprintln!(
                    "WHATSAPP_REBUILD_BENCH unique={} elapsed_ms={} unique_per_min={:.2} hub_p95_ms={:.2} board_p95_ms={:.2} conversation_read_p95_ms={:.2} p0_p95_ms={:.2} interactions={} writes_during_rebuild={} replay={} hub_max_ms={:.2} board_max_ms={:.2} conversation_max_ms={:.2} p0_max_ms={:.2}",
                    committed, elapsed.as_millis(), committed as f64 * 60.0 / elapsed.as_secs_f64(),
                    p95(hub_times.clone()), p95(board_times.clone()), p95(conversation_times.clone()), p95(write_times.clone()), INTERACTIONS,
                    writes_during_rebuild, replayed,
                    hub_times.iter().max().unwrap().as_secs_f64() * 1000.0,
                    board_times.iter().max().unwrap().as_secs_f64() * 1000.0,
                    conversation_times.iter().max().unwrap().as_secs_f64() * 1000.0,
                    write_times.iter().max().unwrap().as_secs_f64() * 1000.0,
                );
            });
    }

    #[tokio::test]
    #[ignore = "temporary isolated benchmark for atomic WhatsApp persistence"]
    async fn benchmark_atomic_whatsapp_persistence_with_competing_writes() {
        use std::time::{Duration, Instant};

        const MESSAGE_COUNT: usize = 5_000;
        const COMPETING_WRITES: usize = 20;

        fn percentile_95(samples: &mut [Duration]) -> Duration {
            samples.sort_unstable();
            samples[((samples.len() * 95).div_ceil(100)).saturating_sub(1)]
        }

        fn message(conversation: usize, index: usize) -> IncomingWhatsAppMessage {
            IncomingWhatsAppMessage {
                conversation_key: format!("atomic-bench-{conversation}@s.whatsapp.net"),
                conversation_name: Some(format!("Atomic benchmark {conversation}")),
                message_key: format!(
                    "atomic-bench-{conversation}-{index}|15551234567@s.whatsapp.net|false"
                ),
                sender: "15551234567@s.whatsapp.net".into(),
                sender_identity: "15551234567@s.whatsapp.net".into(),
                sender_name: Some("Benchmark sender".into()),
                sender_is_self: false,
                recipient_identity: "self".into(),
                recipient_name: None,
                recipient_is_self: true,
                recipient_is_conversation: false,
                content: format!("Atomic benchmark content {conversation}-{index}"),
                payload_type: "conversation".into(),
                extraction_status: "available".into(),
                raw_payload: None,
                timestamp_seconds: 1_800_000_000 + index as i64,
                media_type: None,
                media: None,
                origin: "history",
            }
        }

        let (_directory, path) = fixture_path();
        let executor = fixture_executor(&path);
        let messages = (0..MESSAGE_COUNT)
            .map(|index| message(index / 100, index % 100))
            .collect::<Vec<_>>();
        let competing_executor = executor.clone();
        let import_executor = executor.clone();
        let import_started = Instant::now();
        let import = tokio::spawn(async move {
            persist_received_messages(&import_executor, messages)
                .await
                .expect("persist atomic benchmark messages")
        });
        let competing_writes = tokio::spawn(async move {
            let mut latencies = Vec::with_capacity(COMPETING_WRITES);
            for index in 0..COMPETING_WRITES {
                let started = Instant::now();
                let inserted =
                    persist_received_messages(&competing_executor, vec![message(100, index)])
                        .await
                        .expect("persist competing benchmark message");
                assert_eq!(inserted, 1);
                latencies.push(started.elapsed());
            }
            latencies
        });

        let committed = import.await.expect("import benchmark task");
        let import_elapsed = import_started.elapsed();
        let mut write_latencies = competing_writes.await.expect("competing benchmark task");
        assert_eq!(committed, MESSAGE_COUNT);
        let rate = committed as f64 / import_elapsed.as_secs_f64() * 60.0;
        let competing_write_p95 = percentile_95(&mut write_latencies);
        let replayed = persist_received_messages(
            &executor,
            (0..MESSAGE_COUNT)
                .map(|index| message(index / 100, index % 100))
                .collect(),
        )
        .await
        .expect("verify atomic benchmark replay is idempotent");
        assert_eq!(replayed, 0);
        let (message_count, item_count) = executor
            .read(|conn| {
                let messages = crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                    .map_err(|error| error.to_string())?;
                let items = crate::owl::Class::get_instances(conn, "foundation:IngestionItem")
                    .map_err(|error| error.to_string())?;
                Ok((messages.len(), items.len()))
            })
            .await
            .expect("verify source and ingestion item totals");
        assert_eq!(message_count, MESSAGE_COUNT + COMPETING_WRITES);
        assert_eq!(item_count, message_count);
        eprintln!(
            "WHATSAPP_ATOMIC_BENCH messages={committed} chunks={} elapsed_ms={} unique_per_min={rate:.2} competing_writes={COMPETING_WRITES} competing_write_p95_ms={:.2} replay_inserted={replayed} final_sources={message_count} final_items={item_count}",
            MESSAGE_COUNT.div_ceil(100),
            import_elapsed.as_millis(),
            competing_write_p95.as_secs_f64() * 1000.0,
        );
    }
}
