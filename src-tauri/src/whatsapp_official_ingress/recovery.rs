use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use super::*;
use crate::core_ontology::data_sync::{inspect_raw_record, STATUS_PENDING};
use crate::data_sync::checkpoint::{
    advance_checkpoint_in_transaction, read_checkpoint_in_connection,
};

mod identity;
pub(crate) mod progress;
pub(crate) use identity::HistoryIdentity;
pub(crate) const RECOVERY_RAW_SOURCE: &str = "explicit-transform:whatsapp-history-message";

fn request_partition(request: &str) -> String {
    format!("whatsapp-explicit-request:{request}")
}

/// Record the selected conversation before the SDK can deliver a response.
pub(crate) async fn register_explicit_history_request(
    executor: &DbExecutor,
    source: &str,
    request: &str,
    conversation: &str,
) -> Result<(), String> {
    if request.is_empty() || conversation.is_empty() {
        return Err("Explicit recovery requires a request and conversation".into());
    }
    advance_checkpoint_after_staged_page(
        executor,
        source,
        &request_partition(request),
        None,
        conversation,
        &[],
    )
    .await
    .map(|_| ())
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ExplicitHistoryDispatch {
    pub(crate) data_source: String,
    pub(crate) conversation_key: String,
    pub(crate) request_id: String,
    raw_iris: Vec<String>,
}

impl ExplicitHistoryDispatch {
    fn partition(request_id: &str) -> String {
        format!("whatsapp-recovery-dispatch:{request_id}")
    }

    fn persist_in_transaction(&self, conn: &mut crate::owl::Connection) -> Result<String, String> {
        let owner = read_checkpoint_in_connection(
            conn,
            &self.data_source,
            &request_partition(&self.request_id),
        )?;
        if owner.as_deref() != Some(self.conversation_key.as_str()) {
            return Err("Recovery dispatch has no matching request ownership".into());
        }
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        for iri in &self.raw_iris {
            let raw = inspect_raw_record(conn, iri)?;
            let payload: serde_json::Value = serde_json::from_str(
                raw.raw_payload
                    .as_deref()
                    .ok_or("Missing history payload")?,
            )
            .map_err(|_| "Invalid history payload")?;
            let identity = HistoryIdentity::from_envelope(&payload)?;
            if !seen.insert(iri)
                || raw.data_source_iri.as_deref() != Some(self.data_source.as_str())
                || raw.raw_source_ref.as_deref() != Some(RECOVERY_RAW_SOURCE)
                || payload["recovery_request_id"] != self.request_id
                || payload["conversation"]["id"] != self.conversation_key
                || identity.chat != self.conversation_key
            {
                return Err("Recovery dispatch contains a RAW outside the correlated page".into());
            }
            let author = if identity.from_me {
                "whatsapp-account".into()
            } else {
                identity.sender
            };
            keys.push((identity.id, author, identity.from_me));
        }
        // A replacement page can arrive in a different order, but must cover
        // the same identities. Matching the oldest timestamp alone is unsafe.
        keys.sort_unstable();
        let fingerprint =
            crate::files::sha256_hex(&serde_json::to_vec(&keys).map_err(|e| e.to_string())?);
        let cursor = serde_json::to_string(self).map_err(|error| error.to_string())?;
        advance_checkpoint_in_transaction(
            conn,
            &self.data_source,
            &Self::partition(&self.request_id),
            None,
            &cursor,
            &self.raw_iris,
        )?;
        Ok(fingerprint)
    }

    fn read(
        conn: &crate::owl::Connection,
        source: &str,
        request: &str,
    ) -> Result<Option<Self>, String> {
        let Some(cursor) = read_checkpoint_in_connection(conn, source, &Self::partition(request))?
        else {
            return Ok(None);
        };
        let parsed: Self = serde_json::from_str(&cursor).map_err(|error| error.to_string())?;
        if parsed.data_source != source || parsed.request_id != request {
            return Err("Recovery dispatch identity does not match its checkpoint".into());
        }
        if read_checkpoint_in_connection(conn, source, &request_partition(request))?.as_deref()
            != Some(parsed.conversation_key.as_str())
        {
            return Err("Missing or mismatched recovery request owner".into());
        }
        Ok(Some(parsed))
    }
}

fn recovery_identity(payload: Option<&str>) -> Result<Option<(String, String)>, String> {
    let Some(payload) = payload else {
        return Ok(None);
    };
    let row: serde_json::Value =
        serde_json::from_str(payload).map_err(|error| error.to_string())?;
    Ok(row["recovery_request_id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .zip(
            row["conversation"]["id"]
                .as_str()
                .filter(|value| !value.is_empty()),
        )
        .map(|(request, conversation)| (request.to_string(), conversation.to_string())))
}

// Recovery starts from a DataSync receipt, never a rawSourceRef prefix alone.
// A retry of a single item is admissible only inside its original page.
pub(crate) fn authorized_chat(
    conn: &crate::owl::Connection,
    source: &str,
    iri: &str,
) -> Result<String, String> {
    let raw = inspect_raw_record(conn, iri)?;
    if raw.data_source_iri.as_deref() != Some(source)
        || raw.raw_source_ref.as_deref() != Some(RECOVERY_RAW_SOURCE)
    {
        return Err("History RAW is outside its source".into());
    }
    let (request, chat) =
        recovery_identity(raw.raw_payload.as_deref())?.ok_or("Missing history RAW identity")?;
    let receipt = ExplicitHistoryDispatch::read(conn, source, &request)?
        .ok_or("History page is not committed")?;
    if receipt.conversation_key != chat || !receipt.raw_iris.iter().any(|item| item == iri) {
        return Err("RAW is not in the authorized history page".into());
    }
    Ok(chat)
}

// Rediscover the committed work even if the process died before the wake-up,
// or just after the last Message commit. Never generalize to all source RAWs.
pub(crate) async fn resume_pages(
    executor: &DbExecutor,
    source: &str,
) -> Result<Vec<Vec<String>>, String> {
    let ds = source.to_owned();
    let (chats, pages) = executor
        .read(move |conn| {
            use crate::owl;
            let mut chats = BTreeSet::new();
            let mut pages = Vec::new();
            // Start from committed manifests only. Never scan or parse the source's
            // entire RAW history or wake an uncommitted or unrelated item.
            for checkpoint in owl::Class::get_instances(conn, "foundation:DataSyncCheckpoint")
                .map_err(|e| e.to_string())?
            {
                let Some(key) = owl::get_literal_property(
                    conn,
                    &checkpoint,
                    "foundation:checkpointPartitionKey",
                )
                .map_err(|e| e.to_string())?
                else {
                    continue;
                };
                let Some(request) = key.strip_prefix("whatsapp-recovery-dispatch:") else {
                    continue;
                };
                if crate::data_sync::checkpoint::checkpoint_iri(&ds, &key) != checkpoint {
                    continue;
                }
                let Some(dispatch) = ExplicitHistoryDispatch::read(conn, &ds, request)? else {
                    continue;
                };
                let mut pending = Vec::new();
                for iri in dispatch.raw_iris {
                    if owl::get_iri_property(conn, &iri, "foundation:hasStatus")
                        .map_err(|e| e.to_string())?
                        .as_deref()
                        != Some(STATUS_PENDING)
                    {
                        continue;
                    }
                    let raw = inspect_raw_record(conn, &iri)?;
                    if raw.data_source_iri.as_deref() == Some(&ds)
                        && raw.raw_source_ref.as_deref() == Some(RECOVERY_RAW_SOURCE)
                        && recovery_identity(raw.raw_payload.as_deref())?.is_some_and(
                            |(r, chat)| r == request && chat == dispatch.conversation_key,
                        )
                    {
                        pending.push(iri);
                    }
                }
                chats.insert(dispatch.conversation_key);
                if !pending.is_empty() {
                    pages.push(pending);
                }
            }
            Ok((chats, pages))
        })
        .await?;
    for chat in chats {
        progress::refresh(executor, source, &chat).await?;
    }
    Ok(pages)
}

pub(crate) async fn finish_page(
    executor: &DbExecutor,
    source: &str,
    first: &str,
) -> Result<(), String> {
    let ds = source.to_owned();
    let iri = first.to_owned();
    let chat = executor
        .read(move |conn| authorized_chat(conn, &ds, &iri))
        .await?;
    progress::refresh(executor, source, &chat).await
}

fn selected_conversation(history: &wa::HistorySync) -> Option<wa::Conversation> {
    let (first, following) = history.conversations.split_first()?;
    if first.id.is_empty() || !history.status_v3_messages.is_empty() {
        return None;
    }
    let mut selected = first.clone();
    for section in following {
        if section.id != selected.id {
            return None;
        }
        if let Some(end) = section.end_of_history_transfer_type {
            if selected
                .end_of_history_transfer_type
                .is_some_and(|state| state != end)
            {
                return None;
            }
            selected.end_of_history_transfer_type = Some(end);
        }
        selected.messages.extend(section.messages.iter().cloned());
    }
    selected
        .messages
        .iter()
        .all(|item| {
            item.message.as_option().is_some_and(|message| {
                message.message_timestamp.is_some_and(|time| time > 0)
                    && message.key.as_option().is_some_and(|key| {
                        key.id.as_deref().is_some_and(|id| !id.is_empty())
                            && key
                                .remote_jid
                                .as_deref()
                                .is_none_or(|chat| chat.is_empty() || chat == selected.id)
                    })
            })
        })
        .then_some(selected)
}

impl OfficialWhatsAppCapture {
    pub(super) async fn classify_recovery_response(
        &self,
        source: &str,
        request: &str,
        history: &wa::HistorySync,
    ) -> Result<(Option<String>, bool), String> {
        let source = source.to_string();
        let request = request.to_string();
        let conversations: Vec<_> = history
            .conversations
            .iter()
            .filter(|item| !item.id.is_empty())
            .map(|item| item.id.clone())
            .collect();
        self.executor
            .read(move |conn| {
                let owner =
                    read_checkpoint_in_connection(conn, &source, &request_partition(&request))?;
                if owner.is_some() {
                    return Ok((owner, false));
                }
                // An unidentified peer response must not enter ordinary ingestion
                // for a conversation currently undergoing explicit recovery.
                for conversation in conversations {
                    let iri =
                        crate::whatsapp_store::stable_iri("WhatsAppConversation", &conversation);
                    let status = crate::owl::get_iri_property(conn, &iri, "foundation:hasStatus")
                        .map_err(|error| error.to_string())?;
                    if status.as_deref()
                        == Some(
                            crate::core_ontology::whatsapp::CONVERSATION_RECOVERING_MESSAGES_STATUS,
                        )
                    {
                        return Ok((None, true));
                    }
                }
                Ok((None, false))
            })
            .await
    }

    pub(super) async fn confirm_explicit_history_chunk(
        &self,
        source: &str,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        request_id: &str,
        owner: &str,
        history: &wa::HistorySync,
    ) -> Result<(), String> {
        let Some(conversation) = selected_conversation(history) else {
            return complete_staged_notifications_for_key(&self.executor, source, key).await;
        };
        if conversation.id != owner {
            return complete_staged_notifications_for_key(&self.executor, source, key).await;
        }
        let read_source = source.to_string();
        let read_request = request_id.to_string();
        if let Some(dispatch) = self
            .executor
            .read(move |conn| ExplicitHistoryDispatch::read(conn, &read_source, &read_request))
            .await?
        {
            if dispatch.conversation_key == conversation.id {
                self.trigger_selected_raws_after_staging(source, dispatch.raw_iris)
                    .await;
            }
            return complete_staged_notifications_for_key(&self.executor, source, key).await;
        }
        let conversation_key = conversation.id.clone();
        if !crate::whatsapp_store::history_response_is_candidate(
            &self.executor,
            request_id.to_string(),
            conversation_key.clone(),
        )
        .await?
        {
            return complete_staged_notifications_for_key(&self.executor, source, key).await;
        }
        let Some(expected) = crate::whatsapp_store::load_recovery_checkpoint(
            &self.executor,
            conversation_key.clone(),
        )
        .await?
        else {
            return Err("Correlated recovery page has no checkpoint".into());
        };
        let anchor = conversation_anchor(&conversation);
        let end_type = conversation
            .end_of_history_transfer_type
            .map(|value| value as i32);
        if anchor.as_ref().is_some_and(|(time, id, _)| {
            *time >= expected.timestamp_ms || id == &expected.message_id
        }) || (anchor.is_none() && !matches!(end_type, Some(1 | 3)))
        {
            return complete_staged_notifications_for_key(&self.executor, source, key).await;
        }
        let mut raw_iris = Vec::with_capacity(conversation.messages.len());
        let mut seen_raw_iris = HashSet::new();
        let mut conversation_metadata = conversation.clone();
        conversation_metadata.messages.clear();
        for (index, item) in conversation.messages.iter().enumerate() {
            let payload = serde_json::to_string(&serde_json::json!({
                "kind": "history_message",
                "sync_type": metadata.sync_type,
                "chunk_order": metadata.chunk_order,
                "progress": metadata.progress,
                "conversation": conversation_metadata,
                "history_message": item,
                "recovery_request_id": request_id,
            }))
            .map_err(|error| error.to_string())?;
            let identity =
                history_message_external_id(&conversation_key, item, key, metadata, 0, index);
            let revision = hex::encode(Sha256::digest(payload.as_bytes()));
            let raw_iri = stage_structured_event(
                &self.executor,
                StructuredEventInput {
                    data_source_iri: source,
                    structured_payload: payload,
                    external_id: Some(format!("explicit-history:{request_id}:{identity}")),
                    revision: Some(revision),
                    source_ref: RECOVERY_RAW_SOURCE.to_string(),
                },
            )
            .await?;
            if seen_raw_iris.insert(raw_iri.clone()) {
                raw_iris.push(raw_iri);
            }
        }
        let dispatch = ExplicitHistoryDispatch {
            data_source: source.to_string(),
            conversation_key: conversation_key.clone(),
            request_id: request_id.to_string(),
            raw_iris: raw_iris.clone(),
        };
        let committed = crate::whatsapp_store::confirm_staged_history_page(
            &self.executor,
            conversation_key.clone(),
            request_id.to_string(),
            expected,
            anchor.clone(),
            Some(dispatch),
            end_type,
        )
        .await?;
        if committed {
            // Fault injection before any worker, broadcast, or notification acknowledgement.
            #[cfg(test)]
            if self.stop_after_page_commit {
                return Err("fixture: stopped immediately after DataSync commit".into());
            }
            self.trigger_selected_raws_after_staging(source, raw_iris)
                .await;
            if let Some(events) = &self.history_sync_events {
                let _ = events.send(crate::commands::whatsapp::HistorySyncPageResult {
                    request_id: Some(request_id.to_string()),
                    processed: true,
                    message_count: conversation.messages.len(),
                    inserted_count: 0,
                    succeeded: true,
                    oldest_message_anchor: anchor,
                    anchor_conversation: Some(conversation_key),
                    multiple_conversations: false,
                    end_of_history_transfer_type: end_type,
                });
            }
        }
        // Acknowledge the SDK notification only after the selected RAW set and
        // continuation have committed, so a crash during staging can replay it.
        complete_staged_notifications_for_key(&self.executor, source, key).await
    }
}

#[cfg(test)]
mod tests;
