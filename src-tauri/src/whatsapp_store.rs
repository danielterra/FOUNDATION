use crate::owl::{DbExecutor, Object, Triple};
use async_trait::async_trait;
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use whatsapp_rust::download::Downloadable;
use whatsapp_rust::wacore::store::error::Result as WaResult;
use whatsapp_rust::wacore::store::traits::{
    self, AppStateSyncKey, AppSyncStore, DeviceStore, LidPnMappingEntry, MsgSecretEntry,
    MsgSecretStore, PendingInboundKey, PendingInboundRow, ProtocolStore, SignalStore, TcTokenEntry,
};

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
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WhatsAppHistoryCoverageSummary {
    pub discovered: usize,
    pub exhausted: usize,
    pub no_access: usize,
    pub pending_with_anchor: usize,
    pub pending_without_anchor: usize,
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
            if statuses.is_empty() {
                return Ok(None);
            }
            if immediate {
                return Ok(Some(std::time::Duration::ZERO));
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
                if coverage_states
                    .get(&conversation_iri)
                    .is_some_and(|state| matches!(state.as_str(), "exhausted" | "no_access"))
                {
                    continue;
                }
                let Some(conversation_key) = conversation_key_by_iri.get(&conversation_iri) else {
                    continue;
                };
                let Some((oldest_message_timestamp_ms, oldest_message_id, oldest_message_from_me)) =
                    oldest
                else {
                    continue;
                };
                points.push(WhatsAppHistoryRecoveryPoint {
                    conversation_key: conversation_key.clone(),
                    conversation_name: whatsapp_recovery_conversation_name(
                        conversation_key,
                        conversation_name_by_iri
                            .get(&conversation_iri)
                            .map(String::as_str),
                    ),
                    latest_message_timestamp,
                    oldest_message_id,
                    oldest_message_from_me,
                    oldest_message_timestamp_ms,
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
    executor
        .read(|conn| {
            crate::owl::Individual::find_by_class_and_properties(
                conn,
                "foundation:WhatsAppMessage",
                &[("foundation:whatsappMessageOrigin", "history")],
            )
            .map(|messages| messages.len())
            .map_err(|error| error.to_string())
        })
        .await
}

fn parse_history_message_key(message_key: &str) -> Option<(String, bool)> {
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
    let interrupted = crate::owl::query_by_predicate(conn, "foundation:whatsappMessageMediaStatus")
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .filter(|triple| triple.object.as_literal().as_deref() == Some("media_attempting"))
        .collect::<Vec<_>>();
    for triple in &interrupted {
        let entity = crate::owl::Individual::new(&triple.subject);
        entity
            .add_property(
                conn,
                "foundation:whatsappMessageMediaStatus",
                vec![Object::Literal {
                    value: "retry_pending_interrupted".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        let attempts = crate::owl::get_literal_property(
            conn,
            &triple.subject,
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
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        let retry_after = chrono::Utc::now() + media_retry_backoff(attempts);
        entity
            .add_property(
                conn,
                "foundation:whatsappMessageMediaRetryAfter",
                vec![Object::DateTime(retry_after.to_rfc3339())],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(interrupted.len())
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
    if messages.is_empty() && conversations.is_empty() {
        return Ok(0);
    }
    let mut raw_payload_files = std::collections::HashMap::new();
    for message in &messages {
        let Some(bytes) = message.raw_payload.as_deref() else {
            continue;
        };
        let identity = format!("{}|{}", message.conversation_key, message.message_key);
        let digest = crate::files::sha256_hex(bytes);
        let file_name = format!("whatsapp_message_{digest}.pb");
        let absolute_path = crate::paths::attachments_dir().join(&file_name);
        tokio::fs::create_dir_all(crate::paths::attachments_dir())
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
    let written = executor
        .write(move |conn| {
            foundation_core::eavto::with_transaction(conn, |conn| {
                let status = crate::core_ontology::status::resolve_active_status(conn)?;
                let phone_index = build_person_phone_index(conn)?;
                let existing_message_by_source_id =
                    existing_whatsapp_messages_for_batch(conn, &messages)?;
                let mut persisted = 0usize;
                let mut ensured_conversations = std::collections::HashSet::new();
                let mut named_conversations = std::collections::HashSet::new();
                for conversation in conversations {
                    if ensured_conversations.insert(conversation.key.clone()) {
                        ensure_conversation(
                            conn,
                            &conversation.key,
                            conversation.name.as_deref(),
                            &status,
                        )?;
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
                        ensure_conversation(
                            conn,
                            &message.conversation_key,
                            message.conversation_name.as_deref(),
                            &status,
                        )?;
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
                            ensure_conversation(
                                conn,
                                &message.recipient_identity,
                                message.recipient_name.as_deref(),
                                &status,
                            )?;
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
                    ensure_message_content(conn, &message_iri, &message.content)?;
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
                    if latest_label.as_deref() != Some(label.as_str()) {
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
                }
                Ok(persisted.to_string())
            })
        })
        .await?;
    written
        .parse()
        .map_err(|error| format!("Invalid persisted WhatsApp count: {error}"))
}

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
    executor
        .write(move |conn| {
            foundation_core::eavto::with_transaction(conn, |conn| {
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
                Ok(String::new())
            })?;
            Ok(String::new())
        })
        .await?;
    Ok(stored_path)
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
            foundation_core::eavto::with_transaction(conn, |conn| {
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
            foundation_core::eavto::with_transaction(conn, |conn| {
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
    let exponent = attempts.saturating_sub(1).min(10);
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
            foundation_core::eavto::with_transaction(conn, |conn| {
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
            foundation_core::eavto::with_transaction(conn, |conn| {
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
            foundation_core::eavto::with_transaction(conn, |conn| {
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
            foundation_core::eavto::with_transaction(conn, |conn| {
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

pub async fn enqueue_whatsapp_messages(
    executor: &DbExecutor,
    messages: Vec<IncomingWhatsAppMessage>,
) -> Result<usize, String> {
    if messages.is_empty() {
        return Ok(0);
    }
    let encoded = executor
        .write(move |conn| {
            foundation_core::eavto::with_transaction(conn, |conn| {
                let mut queued = 0usize;
                for message in messages {
                    let message_iri = stable_iri(
                        "WhatsAppMessage",
                        &format!("{}|{}", message.conversation_key, message.message_key),
                    );
                    let stable_key =
                        format!("{}|{}", message.conversation_key, message.message_key);
                    let conversation_iri =
                        stable_iri("WhatsAppConversation", &message.conversation_key);
                    let conversation_label =
                        crate::owl::get_literal_property(conn, &conversation_iri, "rdfs:label")
                            .map_err(|error| error.to_string())?
                            .unwrap_or_else(|| "Conversa do WhatsApp".to_string());
                    if crate::core_ontology::ingestion::enqueue_source_item_with_context(
                        conn,
                        "whatsapp",
                        &message.conversation_key,
                        &message_iri,
                        &stable_key,
                        Some((&conversation_iri, &conversation_label)),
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
        .map_err(|error| format!("Invalid queued WhatsApp count: {error}"))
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
    let iri = stable_iri("WhatsAppConversation", key);
    let existing = crate::owl::Individual::get(conn, &iri)
        .map_err(|error| error.to_string())?
        .is_some();
    let fallback_label = if key.ends_with("@g.us") {
        "Grupo do WhatsApp"
    } else {
        "Conversa do WhatsApp"
    };
    let supplied_name = name.map(str::trim).filter(|name| !name.is_empty());
    if existing {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
                foundation_core::eavto::with_transaction(conn, |conn| {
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
    async fn recovery_points_use_oldest_message_and_prioritize_recent_conversations() {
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
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].conversation_key, "222@s.whatsapp.net");
        assert_eq!(points[1].conversation_key, "111@s.whatsapp.net");
        assert_eq!(points[1].oldest_message_id, "older-1");
        assert_eq!(points[1].oldest_message_timestamp_ms, 1_800_000_001_000);
        assert!(!points[1].oldest_message_from_me);
    }

    fn fixture_path() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("isolated WhatsApp ontology fixture");
        let path = directory.path().join("whatsapp-fixture.sqlite");
        (directory, path)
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

        let queue_before_ingestion = executor
            .read(|conn| {
                foundation_core::eavto::query::get_by_predicate(conn, "foundation:ingestionSession")
                    .map(|result| result.triples.len())
                    .map_err(|error| error.to_string())
            })
            .await
            .expect("read queue linkage");
        assert_eq!(queue_before_ingestion, 0);

        assert_eq!(
            enqueue_whatsapp_messages(&executor, vec![history])
                .await
                .expect("enqueue after source persistence"),
            1
        );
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
        assert_eq!(summary.exhausted, 1);
        assert_eq!(summary.no_access, 1);
        assert_eq!(summary.pending_without_anchor, 1);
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
}
