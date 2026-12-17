macro_rules! wa_struct {
    ($ty:path { $($field:ident : $value:expr,)* ..Default::default() $(,)? }) => {{
        let mut value = <$ty>::default();
        $(value.$field = $value;)*
        value
    }};
}

use crate::owl::DbExecutor;
use crate::whatsapp_store::{
    begin_bootstrap_checkpoint, claim_whatsapp_media_download,
    claim_whatsapp_status_media_download, confirm_bootstrap_checkpoint, enqueue_whatsapp_statuses,
    load_whatsapp_message_for_media_retry, load_whatsapp_status_for_media_retry,
    migrate_legacy_status_page, parse_history_message_key, pending_whatsapp_group_titles,
    pending_whatsapp_profile_images, pending_whatsapp_status_media_retries,
    persist_whatsapp_audio_sticker_part, persist_whatsapp_batch, persist_whatsapp_group_title,
    persist_whatsapp_media_attachment, persist_whatsapp_profile_image,
    persist_whatsapp_status_media_attachment, persist_whatsapp_statuses,
    prepare_whatsapp_media_reimport, reconcile_whatsapp_audio_sticker_status,
    resolve_whatsapp_profile_targets, set_whatsapp_audio_sticker_part_failure,
    set_whatsapp_extraction_status, set_whatsapp_media_status, set_whatsapp_media_status_by_iri,
    set_whatsapp_status_media_status, settle_whatsapp_media_reimport_page,
    stage_whatsapp_contact_aliases, stage_whatsapp_contact_names, update_recovery_checkpoint,
    whatsapp_audio_sticker_pending_parts, whatsapp_history_coverage_summary,
    whatsapp_history_message_count, whatsapp_history_recovery_page,
    whatsapp_next_media_retry_delay, whatsapp_profile_image_needed, whatsapp_reimport_points,
    whatsapp_reimport_target_state, IncomingWhatsAppConversation, IncomingWhatsAppMedia,
    IncomingWhatsAppMessage, IncomingWhatsAppStatus, OntologyWhatsAppBackend,
    WhatsAppHistoryCoverageSummary, WhatsAppRecoveryCheckpoint, WhatsAppRecoveryCheckpointState,
};
use futures_util::StreamExt;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Listener, Manager, State};
use uuid::Uuid;

pub(crate) trait WhatsAppClientExt {
    fn is_connected(&self) -> bool;
    fn history_processing_paused(&self) -> bool;
}

impl WhatsAppClientExt for whatsapp_rust::Client {
    fn is_connected(&self) -> bool {
        self.reachability() == whatsapp_rust::Reachability::Reachable
    }

    fn history_processing_paused(&self) -> bool {
        self.is_paused()
    }
}

pub(crate) mod capture_metrics;
pub(crate) mod history_transform;
pub(crate) mod live_transform;

#[cfg(any())]
#[derive(Clone)]
struct LiveRawReceiptGuard {
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    account: String,
    evidence: crate::whatsapp_store::VerifiedLiveRawSet,
    wake: Arc<tokio::sync::Notify>,
}

#[cfg(any())]
impl Drop for LiveRawReceiptGuard {
    fn drop(&mut self) {
        self.wake.notify_one();
    }
}

#[cfg(any())]
#[async_trait::async_trait]
impl crate::whatsapp_store::RawHistoryReceiptGuard for LiveRawReceiptGuard {
    async fn validate(&self) -> Result<(), String> {
        if !self.client.is_connected()
            || self
                .client
                .pn()
                .and_then(normalized_phone_from_pn_jid)
                .as_deref()
                != Some(self.account.as_str())
        {
            return Err("WhatsApp account changed before RAW receipt".into());
        }
        let revisions = self.evidence.revision_snapshot();
        self.executor
            .read(move |conn| {
                crate::owl::with_read_snapshot(conn, |conn, _| {
                    for (iri, expected) in revisions {
                        if crate::owl::entity_last_tx(conn, &iri).map_err(|e| e.to_string())?
                            != expected
                        {
                            return Err("Inbound RAW receipt evidence changed".into());
                        }
                    }
                    Ok(())
                })
            })
            .await
    }
}

#[cfg(any())]
#[derive(Clone)]
pub(crate) struct WhatsAppInboundPersistence {
    pub(crate) executor: DbExecutor,
    pub(crate) service: WhatsAppService,
    pub(crate) store: Arc<dyn whatsapp_rust::store::signal_overlay::SignalAtomicStore>,
    pub(crate) secret_policy: whatsapp_rust::cache_config::MsgSecretPolicy,
    #[cfg(test)]
    pub(crate) attachments_override: Option<std::path::PathBuf>,
}

fn can_persist_inbound_content(extraction_status: &str) -> bool {
    matches!(extraction_status, "available" | "pending_extraction")
}

fn inbound_media_has_recovery_metadata(media: &IncomingWhatsAppMedia) -> bool {
    let item = media.downloadable();
    item.media_key().is_some_and(|value| value.len() == 32)
        && item.file_sha256().is_some_and(|value| value.len() == 32)
        && item
            .file_enc_sha256()
            .is_some_and(|value| value.len() == 32)
        && item.file_length().is_some()
}

fn is_exact_supported_inbound(
    raw: &[u8],
    message: &whatsapp_rust::waproto::whatsapp::Message,
) -> bool {
    use whatsapp_rust::waproto::protobuf::Message;
    let mut only = whatsapp_rust::waproto::whatsapp::Message::default();
    if let Some(text) = &message.conversation {
        only.conversation = Some(text.clone());
    } else if let Some(text) = message.extended_text_message.as_option() {
        let mut supported =
            whatsapp_rust::waproto::whatsapp::message::ExtendedTextMessage::default();
        supported.text = text.text.clone();
        supported.context_info = text.context_info.clone();
        if supported.encode_to_vec() != text.encode_to_vec() {
            return false;
        }
        only.extended_text_message = message.extended_text_message.clone();
    } else if message.image_message.is_set() {
        only.image_message = message.image_message.clone();
    } else if message.video_message.is_set() {
        only.video_message = message.video_message.clone();
    } else if message.audio_message.is_set() {
        only.audio_message = message.audio_message.clone();
    } else if message.location_message.is_set() {
        only.location_message = message.location_message.clone();
    } else if message.live_location_message.is_set() {
        only.live_location_message = message.live_location_message.clone();
    } else if message.poll_creation_message.is_set() {
        only.poll_creation_message = message.poll_creation_message.clone();
    } else if message.poll_creation_message_v2.is_set() {
        only.poll_creation_message_v2 = message.poll_creation_message_v2.clone();
    } else if message.poll_creation_message_v3.is_set() {
        only.poll_creation_message_v3 = message.poll_creation_message_v3.clone();
    } else if message.poll_creation_message_v5.is_set() {
        only.poll_creation_message_v5 = message.poll_creation_message_v5.clone();
    } else if message.poll_creation_message_v6.is_set() {
        only.poll_creation_message_v6 = message.poll_creation_message_v6.clone();
    } else if message.document_message.is_set() {
        only.document_message = message.document_message.clone();
    } else if let Some(wrapper) = message.document_with_caption_message.as_option() {
        let Some(inner) = wrapper.message.as_option() else {
            return false;
        };
        if !inner.document_message.is_set()
            || !is_exact_supported_inbound(&inner.encode_to_vec(), inner)
        {
            return false;
        }
        only.document_with_caption_message = message.document_with_caption_message.clone();
    } else if let Some(wrapper) = message.device_sent_message.as_option() {
        let Some(inner) = wrapper.message.as_option() else {
            return false;
        };
        if !is_exact_supported_inbound(&inner.encode_to_vec(), inner) {
            return false;
        }
        only.device_sent_message = message.device_sent_message.clone();
    } else if let Some(wrapper) = message.ephemeral_message.as_option() {
        let Some(inner) = wrapper.message.as_option() else {
            return false;
        };
        if !is_exact_supported_inbound(&inner.encode_to_vec(), inner) {
            return false;
        }
        only.ephemeral_message = message.ephemeral_message.clone();
    } else if let Some(wrapper) = message.view_once_message.as_option() {
        let Some(inner) = wrapper.message.as_option() else {
            return false;
        };
        if !is_exact_supported_inbound(&inner.encode_to_vec(), inner) {
            return false;
        }
        only.view_once_message = message.view_once_message.clone();
    } else if let Some(wrapper) = message.view_once_message_v2.as_option() {
        let Some(inner) = wrapper.message.as_option() else {
            return false;
        };
        if !is_exact_supported_inbound(&inner.encode_to_vec(), inner) {
            return false;
        }
        only.view_once_message_v2 = message.view_once_message_v2.clone();
    } else if let Some(wrapper) = message.view_once_message_v2_extension.as_option() {
        let Some(inner) = wrapper.message.as_option() else {
            return false;
        };
        if !is_exact_supported_inbound(&inner.encode_to_vec(), inner) {
            return false;
        }
        only.view_once_message_v2_extension = message.view_once_message_v2_extension.clone();
    } else if message.sticker_message.is_set() {
        only.sticker_message = message.sticker_message.clone();
    } else if audio_sticker_parts(message).is_some() {
        only.audio_sticker_message = message.audio_sticker_message.clone();
    } else if let Some(skdm) = message.sender_key_distribution_message.as_option() {
        if skdm.group_id.as_deref().is_none_or(str::is_empty)
            || skdm
                .axolotl_sender_key_distribution_message
                .as_deref()
                .is_none_or(<[u8]>::is_empty)
        {
            return false;
        }
        only.sender_key_distribution_message = message.sender_key_distribution_message.clone();
    } else if let Some(protocol) = message.protocol_message.as_option() {
        use whatsapp_rust::waproto::protobuf::MessageField;
        use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type;
        let mut supported = whatsapp_rust::waproto::whatsapp::message::ProtocolMessage::default();
        supported.r#type = protocol.r#type;
        supported.key = protocol.key.clone();
        match protocol.r#type {
            Some(Type::REVOKE) => {}
            Some(Type::GROUP_MEMBER_LABEL_CHANGE) => {
                supported.member_label = protocol.member_label.clone()
            }
            Some(Type::MESSAGE_EDIT) => {
                supported.edited_message = protocol.edited_message.clone();
                supported.timestamp_ms = protocol.timestamp_ms;
            }
            _ => return false,
        }
        only.protocol_message = MessageField::some(supported);
    } else {
        return false;
    }
    only.encode_to_vec() == raw
}

fn valid_group_label_control(
    protocol: &whatsapp_rust::waproto::whatsapp::message::ProtocolMessage,
    chat: &str,
) -> bool {
    protocol.key.as_option().is_some_and(|key| {
        key.remote_jid
            .as_deref()
            .is_some_and(|group| group.ends_with("@g.us") && group == chat)
            && key
                .participant
                .as_deref()
                .is_some_and(|participant| !participant.is_empty())
    }) && protocol
        .member_label
        .as_option()
        .and_then(|label| label.label.as_ref())
        .is_some()
}

fn supported_inbound_gate_content(
    raw: &[u8],
    message: &whatsapp_rust::waproto::whatsapp::Message,
    status: bool,
) -> bool {
    if !is_exact_supported_inbound(raw, message)
        || crate::whatsapp_store::supported_message_context(message).is_err()
    {
        return false;
    }
    let base = message.get_base_message();
    if base.protocol_message.is_set() || base.sender_key_distribution_message.is_set() {
        return false;
    }
    if status
        && (crate::whatsapp_store::supported_message_context(message)
            .ok()
            .flatten()
            .is_some()
            || message.ephemeral_message.is_set()
            || message.view_once_message.is_set()
            || message.view_once_message_v2.is_set()
            || message.view_once_message_v2_extension.is_set()
            || message.device_sent_message.is_set())
    {
        return false;
    }
    if let Some(media) = media_source(base) {
        if !inbound_media_has_recovery_metadata(&media) {
            return false;
        }
    }
    if let Some((_, audio)) = audio_sticker_parts(message) {
        if !inbound_media_has_recovery_metadata(&IncomingWhatsAppMedia::Audio(audio.clone())) {
            return false;
        }
    }
    let poll = base
        .poll_creation_message
        .as_option()
        .or_else(|| base.poll_creation_message_v2.as_option())
        .or_else(|| base.poll_creation_message_v3.as_option())
        .or_else(|| base.poll_creation_message_v5.as_option())
        .or_else(|| base.poll_creation_message_v6.as_option());
    if poll.is_some_and(|poll| poll.enc_key.is_some() || poll.options.len() > 1000) {
        return false;
    }
    true
}

// Aggregate verified RAW identities in memory only, with bounded cardinality.
#[cfg(test)]
#[derive(Default)]
struct RawIngressCounts {
    attempts: u64,
    verified_sets: u64,
    events: std::collections::HashSet<String>,
    saturated: bool,
}

#[cfg(test)]
impl RawIngressCounts {
    fn record(&mut self, events: Option<&[String]>) {
        self.attempts += 1;
        if let Some(events) = events {
            self.verified_sets += 1;
            for event in events {
                if self.events.len() < 4096 {
                    self.events.insert(event.clone());
                } else if !self.events.contains(event) {
                    self.saturated = true;
                }
            }
        }
    }
}

#[cfg(test)]
fn record_raw_ingress_result(events: Option<&[String]>) {
    static COUNTS: std::sync::Mutex<Option<(i64, RawIngressCounts)>> = std::sync::Mutex::new(None);
    let window = chrono::Utc::now().timestamp().div_euclid(60);
    let mut guard = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|(previous, _)| *previous != window) {
        if let Some((minute, counts)) = guard.take() {
            crate::diagnostics::log_backend("info", &format!(
                "[whatsapp] RAW ingress minute_utc={} attempts={} verified_sets={} failed={} distinct_raw={} lower_bound={}",
                minute * 60, counts.attempts, counts.verified_sets,
                counts.attempts - counts.verified_sets, counts.events.len(), counts.saturated
            ));
        }
    }
    guard.get_or_insert_with(|| (window, RawIngressCounts::default())).1.record(events);
}

#[cfg(test)]
mod raw_ingress_count_tests {
    use super::RawIngressCounts;

    #[test]
    fn verified_events_are_distinct_and_bounded() {
        let mut counts = RawIngressCounts::default();
        let events = vec!["a".to_owned(), "b".to_owned()];
        counts.record(Some(&events));
        counts.record(Some(&events));
        counts.record(None);
        assert_eq!((counts.attempts, counts.verified_sets, counts.events.len()), (3, 2, 2));
        let many: Vec<_> = (0..4096).map(|n| format!("event-{n}")).collect();
        counts.record(Some(&many));
        assert_eq!(counts.events.len(), 4096);
        assert!(counts.saturated);
    }
}

// This adapter depends on fork-only replay callbacks; public 0.8 uses the
// official capture hooks instead.
#[cfg(any())]
#[async_trait::async_trait]
impl whatsapp_rust::types::durability_hook::InboundDurabilityHook for WhatsAppInboundPersistence {
    fn atomic_raw_ingress_enabled(&self) -> bool {
        true
    }
    fn wake_pending_raw(
        &self,
        stanza: &whatsapp_rust::store::signal_overlay::SignalStanzaEnvelope,
        account: &whatsapp_rust::Jid,
    ) {
        if let Some(record) = crate::whatsapp_store::protocol_attention_record(stanza, account) {
            enqueue_protocol_attention(&self.service, record);
        }
        self.service.raw_wake.notify_one();
        self.service.raw_transform_wake.notify_one();
    }

    async fn on_atomic_raw_bot_stanza(
        &self,
        client: Arc<whatsapp_rust::Client>,
        lease: &whatsapp_rust::store::signal_overlay::UninterpretedStanzaLease,
        jobs: &[String],
        evidence: &whatsapp_rust::types::durability_hook::AtomicRawStanzaEvidence,
        bot_outputs: &[whatsapp_rust::types::durability_hook::AtomicRawBotOutput],
    ) -> Result<
        Box<dyn crate::whatsapp_store::RawHistoryReceiptGuard>,
        whatsapp_rust::types::durability_hook::InboundDurabilityError,
    > {
        let mut verified_events = None;
        let result: Result<Box<dyn whatsapp_rust::history_sync::RawHistoryReceiptGuard>, whatsapp_rust::types::durability_hook::InboundDurabilityError> = async {
        let held = lease
            .store_for(lease.identity())
            .map_err(std::io::Error::other)?;
        if !Arc::ptr_eq(&held, &self.store) {
            return Err(std::io::Error::other("Inbound RAW bot store mismatch").into());
        }
        let account = client
            .pn()
            .and_then(normalized_phone_from_pn_jid)
            .ok_or_else(|| std::io::Error::other("Inbound RAW bot account unavailable"))?;
        let scope = crate::whatsapp_store::ensure_whatsapp_import_scope(&self.executor, &account)
            .await
            .map_err(std::io::Error::other)?;
        let expected_jobs: std::collections::BTreeSet<_> = jobs.iter().cloned().collect();
        let actual_jobs: std::collections::BTreeSet<_> = evidence
            .outputs
            .iter()
            .filter_map(|output| output.signal_job_iri.clone())
            .collect();
        if expected_jobs.len() != jobs.len()
            || actual_jobs.len()
                != evidence
                    .outputs
                    .iter()
                    .filter(|output| !output.is_bot)
                    .count()
            || expected_jobs != actual_jobs
        {
            return Err(std::io::Error::other("Inbound RAW bot jobs conflict").into());
        }
        if !client.is_connected()
            || client
                .pn()
                .and_then(normalized_phone_from_pn_jid)
                .as_deref()
                != Some(account.as_str())
        {
            return Err(std::io::Error::other("Inbound RAW bot account changed").into());
        }
        let events = crate::whatsapp_store::persist_raw_bot_stanza(
            &self.executor,
            lease.envelope(),
            evidence,
            bot_outputs,
            scope.clone(),
        )
        .await
        .map_err(std::io::Error::other)?;
        let proof = crate::whatsapp_store::verify_live_raw_set(
            &self.executor,
            { verified_events = Some(events.clone()); events },
            scope,
            Some(evidence.stanza_record_iri.clone()),
        )
        .await
        .map_err(std::io::Error::other)?;
        Ok(Box::new(LiveRawReceiptGuard {
            executor: self.executor.clone(),
            client,
            account,
            evidence: proof,
            wake: self.service.raw_wake.clone(),
        }) as Box<dyn whatsapp_rust::history_sync::RawHistoryReceiptGuard>)
        }.await;
        record_raw_ingress_result(if result.is_ok() { verified_events.as_deref() } else { None });
        result
    }

    async fn on_atomic_raw_stanza(
        &self,
        client: Arc<whatsapp_rust::Client>,
        lease: &whatsapp_rust::store::signal_overlay::UninterpretedStanzaLease,
        jobs: &[String],
    ) -> Result<
        Box<dyn crate::whatsapp_store::RawHistoryReceiptGuard>,
        whatsapp_rust::types::durability_hook::InboundDurabilityError,
    > {
        let mut verified_events = None;
        let result: Result<Box<dyn whatsapp_rust::history_sync::RawHistoryReceiptGuard>, whatsapp_rust::types::durability_hook::InboundDurabilityError> = async {
        let held = lease
            .store_for(lease.identity())
            .map_err(std::io::Error::other)?;
        if !Arc::ptr_eq(&held, &self.store) {
            return Err(std::io::Error::other("Inbound RAW store mismatch").into());
        }
        let account = client
            .pn()
            .and_then(normalized_phone_from_pn_jid)
            .ok_or_else(|| std::io::Error::other("Inbound RAW account unavailable"))?;
        let scope = crate::whatsapp_store::ensure_whatsapp_import_scope(&self.executor, &account)
            .await
            .map_err(std::io::Error::other)?;
        if jobs.is_empty() {
            return Err(std::io::Error::other("Inbound RAW outputs missing").into());
        }
        if jobs.iter().collect::<std::collections::BTreeSet<_>>().len() != jobs.len() {
            return Err(std::io::Error::other("Inbound RAW duplicate job").into());
        }
        let backend = OntologyWhatsAppBackend::new(self.executor.clone());
        let mut events = Vec::with_capacity(jobs.len());
        for job in jobs {
            if !client.is_connected()
                || client
                    .pn()
                    .and_then(normalized_phone_from_pn_jid)
                    .as_deref()
                    != Some(account.as_str())
            {
                return Err(std::io::Error::other("Inbound RAW account changed").into());
            }
            if backend
                .inbound_job_stanza_identity(job.clone())
                .await
                .map_err(std::io::Error::other)?
                != *lease.identity()
            {
                return Err(std::io::Error::other("Inbound RAW stanza mismatch").into());
            }
            events.push(
                crate::whatsapp_store::persist_live_raw_event(
                    &self.executor,
                    job.clone(),
                    scope.clone(),
                )
                .await
                .map_err(std::io::Error::other)?,
            );
        }
        let proof = crate::whatsapp_store::verify_live_raw_set(&self.executor, { verified_events = Some(events.clone()); events }, scope, None)
            .await
            .map_err(std::io::Error::other)?;
        Ok(Box::new(LiveRawReceiptGuard {
            executor: self.executor.clone(),
            client,
            account,
            evidence: proof,
            wake: self.service.raw_wake.clone(),
        }) as Box<dyn whatsapp_rust::history_sync::RawHistoryReceiptGuard>)
        }.await;
        record_raw_ingress_result(if result.is_ok() { verified_events.as_deref() } else { None });
        result
    }

    async fn on_replay_bot_message(
        &self,
        client: Arc<whatsapp_rust::Client>,
        inbound: &whatsapp_rust::types::durability_hook::InboundMessage,
        plaintext: &[u8],
        padding_version: u8,
        preflight: &whatsapp_rust::types::durability_hook::ReplayBotPreflight<'_>,
    ) -> Result<(), whatsapp_rust::types::durability_hook::InboundDurabilityError> {
        use whatsapp_rust::waproto::protobuf::Message;
        let held = preflight
            .lease()
            .store_for(preflight.lease().identity())
            .map_err(std::io::Error::other)?;
        if !Arc::ptr_eq(&held, &self.store) {
            return Err(std::io::Error::other("Inbound bot store mismatch").into());
        }
        if self.secret_policy != client.msg_secret_policy()
            || !preflight.matches_plaintext(plaintext)
        {
            return Err(std::io::Error::other("Inbound bot preflight mismatch").into());
        }
        let raw = whatsapp_rust::wacore::messages::MessageUtils::unpad_message_ref(
            plaintext,
            padding_version,
        )
        .map_err(|_| std::io::Error::other("Invalid inbound padding"))?;
        let limits = crate::whatsapp_wire_validator::Limits {
            max_bytes: 16 * 1024 * 1024,
            max_depth: 64,
            max_fields: 100_000,
        };
        let status = is_whatsapp_status_feed(&inbound.info.source.chat.to_string());
        crate::whatsapp_store::inbound_manifest_structure(
            &preflight.lease().envelope().node_bytes,
            preflight.outputs(),
        )
        .map_err(std::io::Error::other)?;
        let current = preflight.current_output();
        if !current.is_bot
            || !preflight.outputs().contains(current)
            || !matches!(
                current.kind,
                Some(
                    whatsapp_rust::types::durability_hook::ReplayOutputKind::MessageCandidate
                        | whatsapp_rust::types::durability_hook::ReplayOutputKind::Replica { .. }
                )
            )
        {
            return Err(std::io::Error::other("Inbound bot output identity invalid").into());
        }
        crate::whatsapp_wire_validator::validate_message_payload(raw, limits)
            .map_err(|_| std::io::Error::other("Invalid or unknown inbound fields"))?;
        if matches!(
            self.secret_policy,
            whatsapp_rust::cache_config::MsgSecretPolicy::Disabled
                | whatsapp_rust::cache_config::MsgSecretPolicy::BotOnly
        ) {
            crate::whatsapp_wire_validator::validate_message_without_secret(raw, limits).map_err(
                |_| std::io::Error::other("Inbound plaintext requires secret-safe interpretation"),
            )?;
        }
        if !supported_inbound_gate_content(raw, &inbound.message, status) {
            return Err(std::io::Error::other("Inbound semantics require interpretation").into());
        }
        for related in preflight.related_stanzas() {
            if related.envelope().identity != *preflight.lease().identity() {
                return Err(std::io::Error::other("Related bot identity mismatch").into());
            }
            for output in related.outputs() {
                let original = output.plaintext();
                crate::whatsapp_wire_validator::validate_message_payload(original, limits)
                    .map_err(|_| {
                        std::io::Error::other("Related bot fields require interpretation")
                    })?;
                if matches!(
                    self.secret_policy,
                    whatsapp_rust::cache_config::MsgSecretPolicy::Disabled
                        | whatsapp_rust::cache_config::MsgSecretPolicy::BotOnly
                ) {
                    crate::whatsapp_wire_validator::validate_message_without_secret(
                        original, limits,
                    )
                    .map_err(|_| {
                        std::io::Error::other(
                            "Related plaintext requires secret-safe interpretation",
                        )
                    })?;
                }
                let decoded =
                    whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(original)
                        .map_err(|_| std::io::Error::other("Related bot plaintext invalid"))?;
                if !supported_inbound_gate_content(original, &decoded, status)
                    || decoded != *inbound.message
                {
                    return Err(std::io::Error::other("Related bot semantic conflict").into());
                }
            }
        }
        let related = preflight
            .related_stanzas()
            .iter()
            .map(|stanza| stanza.record_iri().to_string())
            .collect();
        let (attempts, _file_guards) = OntologyWhatsAppBackend::new(self.executor.clone())
            .verify_bot_signal_preflight(
                &client,
                preflight.lease(),
                plaintext,
                padding_version,
                &related,
                supported_inbound_gate_content,
            )
            .await
            .map_err(std::io::Error::other)?;
        crate::whatsapp_store::prepare_bot_manifest(&self.executor, preflight)
            .await
            .map_err(std::io::Error::other)?;
        if status {
            let item = normalize_live_status(inbound)
                .ok_or_else(|| std::io::Error::other("Inbound status cannot be normalized"))?;
            if item.payload_type == "unknown" {
                return Err(std::io::Error::other("Unsupported inbound status").into());
            }
            let subject = crate::whatsapp_store::bot_status_subject(&item);
            let (context, _baseline_guards) = crate::whatsapp_store::capture_bot_domain_context(
                &self.executor,
                &client,
                preflight,
                plaintext,
                padding_version,
                subject,
                true,
                attempts,
            )
            .await
            .map_err(std::io::Error::other)?;
            crate::whatsapp_store::persist_whatsapp_status_with_bot_baseline(
                &self.executor,
                item.clone(),
                context,
                #[cfg(test)]
                self.attachments_override.as_deref(),
            )
            .await
            .map_err(std::io::Error::other)?;
            enqueue_whatsapp_statuses(&self.executor, vec![item])
                .await
                .map_err(std::io::Error::other)?;
        } else {
            let item = normalize_live_message(inbound)
                .ok_or_else(|| std::io::Error::other("Inbound message cannot be normalized"))?;
            if !can_persist_inbound_content(&item.extraction_status) {
                return Err(std::io::Error::other(
                    "Inbound content is not classified for durable persistence",
                )
                .into());
            }
            let subject = crate::whatsapp_store::bot_message_subject(&item);
            let (context, _baseline_guards) = crate::whatsapp_store::capture_bot_domain_context(
                &self.executor,
                &client,
                preflight,
                plaintext,
                padding_version,
                subject,
                false,
                attempts,
            )
            .await
            .map_err(std::io::Error::other)?;
            persist_and_queue_whatsapp_batch_inner(
                &self.executor,
                &client,
                Vec::new(),
                vec![item],
                None,
                self.service.clone(),
                Some(GuardedInboundContext::Bot(context)),
                #[cfg(test)]
                self.attachments_override.as_deref(),
            )
            .await
            .map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    async fn on_replay_message(
        &self,
        client: Arc<whatsapp_rust::Client>,
        inbound: &whatsapp_rust::types::durability_hook::InboundMessage,
        plaintext: &[u8],
        padding_version: u8,
        context: &whatsapp_rust::types::durability_hook::ReplayDomainContext,
    ) -> Result<(), whatsapp_rust::types::durability_hook::InboundDurabilityError> {
        if self.secret_policy != client.msg_secret_policy() {
            return Err(std::io::Error::other("Inbound secret policy mismatch").into());
        }
        let raw = whatsapp_rust::wacore::messages::MessageUtils::unpad_message_ref(
            plaintext,
            padding_version,
        )
        .map_err(|_| std::io::Error::other("Invalid inbound padding"))?;
        if matches!(
            self.secret_policy,
            whatsapp_rust::cache_config::MsgSecretPolicy::Disabled
                | whatsapp_rust::cache_config::MsgSecretPolicy::BotOnly
        ) {
            crate::whatsapp_wire_validator::validate_message_without_secret(
                raw,
                crate::whatsapp_wire_validator::Limits {
                    max_bytes: 16 * 1024 * 1024,
                    max_depth: 64,
                    max_fields: 100_000,
                },
            )
            .map_err(|_| {
                std::io::Error::other("Inbound plaintext requires secret-safe interpretation")
            })?;
        }
        crate::whatsapp_wire_validator::validate_message_payload(
            raw,
            crate::whatsapp_wire_validator::Limits {
                max_bytes: 16 * 1024 * 1024,
                max_depth: 64,
                max_fields: 100_000,
            },
        )
        .map_err(|_| std::io::Error::other("Invalid or unknown inbound fields"))?;
        if !supported_inbound_gate_content(
            raw,
            &inbound.message,
            is_whatsapp_status_feed(&inbound.info.source.chat.to_string()),
        ) {
            return Err(std::io::Error::other("Inbound semantics require interpretation").into());
        }
        if is_whatsapp_status_feed(&inbound.info.source.chat.to_string()) {
            let status = normalize_live_status(inbound)
                .ok_or_else(|| std::io::Error::other("Inbound status cannot be normalized"))?;
            if status.payload_type == "unknown" {
                return Err(std::io::Error::other("Unsupported inbound status").into());
            }
            crate::whatsapp_store::persist_whatsapp_status_with_inbound_baseline(
                &self.executor,
                status.clone(),
                context.clone(),
                #[cfg(test)]
                self.attachments_override.as_deref(),
            )
            .await
            .map_err(std::io::Error::other)?;
            enqueue_whatsapp_statuses(&self.executor, vec![status])
                .await
                .map_err(std::io::Error::other)?;
            return Ok(());
        }
        let message = normalize_live_message(inbound)
            .ok_or_else(|| std::io::Error::other("Inbound message cannot be normalized"))?;
        if !can_persist_inbound_content(&message.extraction_status) {
            return Err(std::io::Error::other(
                "Inbound content is not classified for durable persistence",
            )
            .into());
        }
        persist_and_queue_whatsapp_batch_inner(
            &self.executor,
            &client,
            Vec::new(),
            vec![message],
            None,
            self.service.clone(),
            Some(GuardedInboundContext::Signal(context.clone())),
            #[cfg(test)]
            self.attachments_override.as_deref(),
        )
        .await
        .map_err(std::io::Error::other)?;
        Ok(())
    }

    async fn on_raw_message(
        &self,
        client: Arc<whatsapp_rust::Client>,
        inbound: &whatsapp_rust::types::durability_hook::InboundMessage,
        plaintext: &[u8],
        padding_version: u8,
    ) -> Result<(), whatsapp_rust::types::durability_hook::InboundDurabilityError> {
        if self.secret_policy != client.msg_secret_policy() {
            return Err(std::io::Error::other("Inbound secret policy mismatch").into());
        }
        let raw = whatsapp_rust::wacore::messages::MessageUtils::unpad_message_ref(
            plaintext,
            padding_version,
        )
        .map_err(|_| std::io::Error::other("Invalid inbound padding"))?;
        if matches!(
            self.secret_policy,
            whatsapp_rust::cache_config::MsgSecretPolicy::Disabled
                | whatsapp_rust::cache_config::MsgSecretPolicy::BotOnly
        ) {
            crate::whatsapp_wire_validator::validate_message_without_secret(
                raw,
                crate::whatsapp_wire_validator::Limits {
                    max_bytes: 16 * 1024 * 1024,
                    max_depth: 64,
                    max_fields: 100_000,
                },
            )
            .map_err(|_| {
                std::io::Error::other("Inbound plaintext requires secret-safe interpretation")
            })?;
        }
        crate::whatsapp_wire_validator::validate_message_payload(
            raw,
            crate::whatsapp_wire_validator::Limits {
                max_bytes: 16 * 1024 * 1024,
                max_depth: 64,
                max_fields: 100_000,
            },
        )
        .map_err(|_| std::io::Error::other("Invalid or unknown inbound fields"))?;
        if !is_exact_supported_inbound(raw, &inbound.message) {
            return Err(std::io::Error::other("Inbound semantics require interpretation").into());
        }
        let context = crate::whatsapp_store::supported_message_context(&inbound.message)
            .map_err(std::io::Error::other)?;
        if is_whatsapp_status_feed(&inbound.info.source.chat.to_string())
            && (context.is_some()
                || inbound.message.ephemeral_message.is_set()
                || inbound.message.view_once_message.is_set()
                || inbound.message.view_once_message_v2.is_set()
                || inbound.message.view_once_message_v2_extension.is_set()
                || inbound.message.device_sent_message.is_set())
        {
            return Err(
                std::io::Error::other("Status context requires separate interpretation").into(),
            );
        }
        if inbound
            .message
            .sender_key_distribution_message
            .as_option()
            .is_some()
        {
            return Ok(());
        }
        if let Some(media) = media_source(inbound.message.get_base_message()) {
            if !inbound_media_has_recovery_metadata(&media) {
                return Err(
                    std::io::Error::other("Inbound media recovery metadata missing").into(),
                );
            }
        }
        if let Some((_, audio)) = audio_sticker_parts(&inbound.message) {
            if !inbound_media_has_recovery_metadata(&IncomingWhatsAppMedia::Audio(audio.clone())) {
                return Err(std::io::Error::other(
                    "Inbound sticker audio recovery metadata missing",
                )
                .into());
            }
        }
        if inbound
            .message
            .protocol_message
            .as_option()
            .is_some_and(|p| {
                p.r#type
                    == Some(
                        whatsapp_rust::waproto::whatsapp::message::protocol_message::Type::REVOKE,
                    )
            })
        {
            return Ok(());
        }
        if let Some(protocol) = inbound.message.protocol_message.as_option().filter(|p| p.r#type == Some(whatsapp_rust::waproto::whatsapp::message::protocol_message::Type::GROUP_MEMBER_LABEL_CHANGE)) {
            if !valid_group_label_control(protocol, &inbound.info.source.chat.to_string()) { return Err(std::io::Error::other("Group member control is incomplete").into()); }
            let control = normalize_live_message(inbound).ok_or_else(|| std::io::Error::other("Group member control cannot be normalized"))?;
            persist_and_queue_whatsapp_batch(&self.executor, &client, Vec::new(), vec![control], None, self.service.clone(), #[cfg(test)] self.attachments_override.as_deref()).await.map_err(std::io::Error::other)?;
            return Ok(());
        }
        if let Some(protocol) = inbound.message.protocol_message.as_option().filter(|p| {
            p.r#type
                == Some(
                    whatsapp_rust::waproto::whatsapp::message::protocol_message::Type::MESSAGE_EDIT,
                )
        }) {
            let edited = protocol
                .edited_message
                .as_option()
                .ok_or_else(|| std::io::Error::other("Edit has no content"))?;
            use whatsapp_rust::waproto::protobuf::Message;
            if edited
                .conversation
                .as_ref()
                .is_none_or(|text| text.trim().is_empty())
                || !is_exact_supported_inbound(&edited.encode_to_vec(), edited)
            {
                return Err(std::io::Error::other("Edit content requires interpretation").into());
            }
            crate::whatsapp_store::persist_strict_replay_edit(&self.executor, protocol.clone())
                .await
                .map_err(std::io::Error::other)?;
            return Ok(());
        }
        self.on_messages(client, std::slice::from_ref(inbound))
            .await
    }

    async fn on_messages(
        &self,
        client: Arc<whatsapp_rust::Client>,
        batch: &[whatsapp_rust::types::durability_hook::InboundMessage],
    ) -> Result<(), whatsapp_rust::types::durability_hook::InboundDurabilityError> {
        for inbound in batch {
            if let Some(status) = normalize_live_status(inbound) {
                if status.payload_type == "unknown" {
                    return Err(std::io::Error::other("Unsupported inbound status").into());
                }
                persist_and_queue_whatsapp_statuses(&self.executor, &client, vec![status])
                    .await
                    .map_err(std::io::Error::other)?;
            } else {
                let message = normalize_live_message(inbound)
                    .ok_or_else(|| std::io::Error::other("Inbound message cannot be normalized"))?;
                if !can_persist_inbound_content(&message.extraction_status) {
                    return Err(std::io::Error::other(
                        "Inbound content is not classified for durable persistence",
                    )
                    .into());
                }
                persist_and_queue_whatsapp_batch(
                    &self.executor,
                    &client,
                    Vec::new(),
                    vec![message],
                    None,
                    self.service.clone(),
                    #[cfg(test)]
                    self.attachments_override.as_deref(),
                )
                .await
                .map_err(std::io::Error::other)?;
            }
        }
        Ok(())
    }
}

async fn stage_history_before_account<T>(
    stage: impl std::future::Future<Output = Result<T, String>>,
    account: Option<String>,
) -> Result<Option<(T, String)>, String> {
    let proof = stage.await?;
    Ok(account.map(|account| (proof, account)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawDerivationState {
    Acknowledged,
    Queued,
    Done,
}

fn raw_recovery_failure_class(error: &str) -> &'static str {
    match error {
        "history processing is paused" => "paused",
        "WhatsApp account changed" => "account_changed",
        "History stanza is busy" => "stanza_busy",
        "History stanza id missing" | "History stanza invalid" => "stanza_invalid",
        "RAW history notification remains pending" => "receipt_deferred",
        "history notification hook unavailable" | "RAW history replay unavailable" => {
            "replay_unavailable"
        }
        _ if error.contains("no available capacity") => "capacity",
        _ => "other",
    }
}

fn enqueue_raw_derivation(
    states: &Mutex<std::collections::HashMap<(String, String), RawDerivationState>>,
    sender: &tokio::sync::mpsc::Sender<(String, String, String)>,
    job: String,
    scope: String,
    account: String,
) -> bool {
    let mut states = states.lock().unwrap_or_else(|error| error.into_inner());
    let key = (scope.clone(), job.clone());
    if states.get(&key) != Some(&RawDerivationState::Acknowledged) {
        return true;
    }
    states.insert(key.clone(), RawDerivationState::Queued);
    if sender.try_send((job, scope, account)).is_err() {
        states.insert(key, RawDerivationState::Acknowledged);
        return false;
    }
    true
}

fn settle_raw_derivation(
    states: &Mutex<std::collections::HashMap<(String, String), RawDerivationState>>,
    key: (String, String),
    retry: bool,
) {
    states
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(
            key,
            if retry {
                RawDerivationState::Acknowledged
            } else {
                RawDerivationState::Done
            },
        );
}

struct HistoryNotificationWorkerGuard(Arc<AtomicBool>);

impl Drop for HistoryNotificationWorkerGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) async fn reconcile_history_provenance_page(
    executor: &DbExecutor,
    cursor: Option<String>,
) -> Result<Option<String>, String> {
    let (records, next, inconclusive) =
        crate::whatsapp_store::pending_history_provenance(executor, cursor).await?;
    if inconclusive != 0 {
        crate::commands::log_backend(
            "warn",
            &format!("[whatsapp] history provenance records inconclusive: {inconclusive}"),
        );
    }
    for proof in records {
        let result = async {
            let (raw, _lease, _file) =
                crate::whatsapp_store::load_history_provenance_block(&proof).await?;
            let sync_type = history_sync_type_from_wire(&raw)
                .ok_or("History provenance sync type unavailable")?;
            let metadata = history_page_metadata_from_wire(&raw)
                .ok_or("History provenance metadata unavailable")?;
            let raw_copy = raw.clone();
            let paths = tokio::task::spawn_blocking(move || -> Result<_, String> {
                use crate::whatsapp_wire_validator::{self as wire, Limits};
                let extracted = wire::extract_history_occurrences_bound(
                    &raw_copy,
                    raw_copy.len(),
                    Limits {
                        max_bytes: 64 * 1024 * 1024,
                        max_depth: 64,
                        max_fields: 1_000_000,
                    },
                    wire::HISTORY_TEXT_WANTED,
                    100_000,
                    crate::core_ontology::whatsapp::SESSION_IRI,
                )
                .map_err(|_| "History provenance extraction inconclusive")?;
                let mut paths = std::collections::BTreeMap::<(String, String), Vec<String>>::new();
                for text in extracted.verified_received_texts() {
                    let sender = text
                        .participant()
                        .filter(|value| !value.is_empty())
                        .ok_or("History provenance sender unavailable")?;
                    let key = format!("{}|{}|false", text.message_id(), sender);
                    let path = text.identity().canonical_path();
                    let envelope = path
                        .strip_suffix("/2:1/1:1")
                        .ok_or("History provenance path invalid")?;
                    paths
                        .entry((text.conversation_id().to_string(), key))
                        .or_default()
                        .push(envelope.to_string());
                }
                Ok(paths)
            })
            .await
            .map_err(|_| "History provenance extraction failed")??;
            let paths = Arc::new(Mutex::new(paths));
            let covered = history_text_coverage_candidate(
                executor,
                raw,
                proof,
                sync_type,
                metadata,
                paths,
                Some(whatsapp_rust::cache_config::CacheConfig::default()),
            )
            .await?;
            if !covered {
                return Err("History provenance remains inconclusive".into());
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = result {
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] history provenance remains pending: {error}"),
            );
        }
    }
    Ok(next)
}

fn start_history_provenance_reconciliation(executor: DbExecutor) {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        struct RunningGuard;
        impl Drop for RunningGuard {
            fn drop(&mut self) {
                RUNNING.store(false, Ordering::Release);
            }
        }
        let _guard = RunningGuard;
        let mut cursor = None;
        loop {
            match reconcile_history_provenance_page(&executor, cursor.take()).await {
                Ok(next) => {
                    cursor = next;
                }
                Err(error) => {
                    crate::commands::log_backend(
                        "warn",
                        &format!("[whatsapp] history provenance scan failed: {error}"),
                    );
                    cursor = None;
                }
            }
            tokio::time::sleep(if cursor.is_some() {
                std::time::Duration::from_millis(100)
            } else {
                std::time::Duration::from_secs(30)
            })
            .await;
        }
    });
}

// Legacy Signal Overlay recovery is intentionally excluded from the official
// 0.8 production path. Its durable rows remain pending for explicit migration.
#[cfg(any())]
fn spawn_raw_history_recovery(
    executor: DbExecutor,
    store: Arc<OntologyWhatsAppBackend>,
    client: Arc<whatsapp_rust::Client>,
    mut finished: tokio::sync::watch::Receiver<bool>,
    running: Arc<AtomicBool>,
    transform_wake: Arc<tokio::sync::Notify>,
) {
    tauri::async_runtime::spawn(async move {
        use whatsapp_rust::store::signal_overlay::{
            SignalAtomicStore, SignalEnvelopeKind, SignalStanzaEnvelope, UninterpretedStanzaLease,
        };
        while running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            if *finished.borrow() {
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {},
                changed = finished.changed() => { if changed.is_err() || *finished.borrow() { return; } },
            }
        }
        let _guard = HistoryNotificationWorkerGuard(running);
        crate::commands::log_backend("info", "[whatsapp] RAW recovery stage=worker class=started");
        let recovery_states = Arc::new(Mutex::new(std::collections::HashMap::<
            (String, String),
            RawDerivationState,
        >::new()));
        let (derive_tx, mut derive_rx) = tokio::sync::mpsc::channel::<(String, String, String)>(16);
        let derive_states = recovery_states.clone();
        let derive_executor = executor.clone();
        let derive_client = client.clone();
        let mut derive_finished = finished.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let (job, scope, account) = tokio::select! {
                    item = derive_rx.recv() => match item { Some(item) => item, None => break },
                    changed = derive_finished.changed() => { if changed.is_err() || *derive_finished.borrow() { break; } else { continue; } },
                };
                let started = Instant::now();
                let mut derive_stage = "account";
                let derive = async {
                    if !derive_client.is_connected()
                        || derive_client
                            .pn()
                            .and_then(normalized_phone_from_pn_jid)
                            .as_deref()
                            != Some(account.as_str())
                    {
                        return Err("WhatsApp account changed".to_string());
                    }
                    derive_stage = "load";
                    let (raw, proof) =
                        crate::whatsapp_store::load_preserved_history_blob_with_proof(
                            &derive_executor,
                            job.clone(),
                            scope.clone(),
                        )
                        .await?
                        .ok_or("RAW history blob unavailable")?;
                    derive_stage = "correlation";
                    crate::whatsapp_raw_recovery::record_correlated_arrival(
                        &derive_executor,
                        scope.clone(),
                        job.clone(),
                        proof.clone(),
                    )
                    .await?;
                    derive_stage = "headers";
                    let result_class = match crate::whatsapp_store::raw_history_extraction_decision(
                        &derive_executor,
                        proof.clone(),
                        scope.clone(),
                    )
                    .await?
                    {
                        crate::whatsapp_store::RawHistoryExtractionDecision::Process => {
                            index_saved_raw_history(
                                &derive_executor,
                                proof.clone(),
                                raw,
                                account.clone(),
                                scope.clone(),
                            )
                            .await?;
                            transform_wake.notify_one();
                            "derived"
                        }
                        crate::whatsapp_store::RawHistoryExtractionDecision::Complete => {
                            "cache_complete"
                        }
                        crate::whatsapp_store::RawHistoryExtractionDecision::Inconclusive => {
                            return Ok("cache_inconclusive");
                        }
                    };
                    derive_stage = "correlation";
                    crate::whatsapp_raw_recovery::record_correlated_delivery(
                        &derive_executor,
                        scope.clone(),
                        job.clone(),
                        proof,
                    )
                    .await?;
                    Ok::<&str, String>(result_class)
                };
                let result = tokio::select! {
                    result = derive => result,
                    _ = derive_finished.changed() => Err("History worker stopped".to_string()),
                };
                if let Err(error) = &result {
                    let class = if error.as_str() == "RAW history structure remains inconclusive" {
                        "inconclusive"
                    } else if error.contains("no available capacity") {
                        "capacity"
                    } else if error.as_str() == "WhatsApp account changed" {
                        "account_changed"
                    } else {
                        "failed"
                    };
                    if class == "inconclusive" {
                        crate::commands::log_backend(
                            "info",
                            "[whatsapp] RAW correlation class=manifest_inconclusive",
                        );
                    }
                    if derive_stage == "correlation" {
                        let reason = if matches!(
                            error.as_str(),
                            "RAW response attempt is ambiguous"
                                | "RAW response attempt changed"
                                | "RAW response belongs to a different account"
                                | "RAW response attempt is not eligible"
                                | "RAW response delivery identity conflict"
                        ) {
                            "candidate_mismatch"
                        } else {
                            "unavailable"
                        };
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] RAW correlation class={reason}"),
                        );
                    }
                    settle_raw_derivation(&derive_states, (scope, job), class != "inconclusive");
                    crate::commands::log_backend(
                        "warn",
                        &format!(
                            "[whatsapp] RAW headers stage={derive_stage} class={class} elapsed_ms={}",
                            started.elapsed().as_millis()
                        ),
                    );
                } else {
                    settle_raw_derivation(&derive_states, (scope, job), false);
                    let class = result.unwrap_or("unavailable");
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] RAW headers stage=derive class={class} elapsed_ms={}",
                            started.elapsed().as_millis()
                        ),
                    );
                }
            }
        });
        loop {
            if *finished.borrow() {
                break;
            }
            crate::commands::log_backend(
                "debug",
                "[whatsapp] RAW recovery stage=tick class=started",
            );
            if !client.is_connected() {
                crate::commands::log_backend(
                    "debug",
                    "[whatsapp] RAW recovery stage=connection class=waiting",
                );
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {},
                    changed = finished.changed() => { if changed.is_err() || *finished.borrow() { break; } },
                }
                continue;
            }
            if let Some(account) = client.pn().and_then(normalized_phone_from_pn_jid) {
                if let Ok(scope) =
                    crate::whatsapp_store::ensure_whatsapp_import_scope(&executor, &account).await
                {
                    let mut cursor = None;
                    loop {
                        let started = Instant::now();
                        let (jobs, next, counts) = match store
                            .pending_history_jobs_in_scope(cursor, scope.clone())
                            .await
                        {
                            Ok(page) => page,
                            Err(error) => {
                                let class = if error.contains("no available capacity") {
                                    "capacity"
                                } else if error.contains("marker") || error.contains("stanza") {
                                    "integrity"
                                } else {
                                    "storage"
                                };
                                crate::commands::log_backend(
                                    "warn",
                                    &format!("[whatsapp] RAW recovery stage=query class={class}"),
                                );
                                break;
                            }
                        };
                        crate::commands::log_backend(
                            "info",
                            &format!(
                                "[whatsapp] RAW recovery stage=query class=page elapsed_ms={} ready={} other_scope={} non_pending={} missing_key={} missing_marker={} invalid_marker={} more={}",
                                started.elapsed().as_millis(),
                                counts[5],
                                counts[0],
                                counts[1],
                                counts[2],
                                counts[3],
                                counts[4],
                                next.is_some()
                            ),
                        );
                        let jobs_started = Instant::now();
                        let (mut receipts, mut skipped, mut failures, mut deferred) =
                            (0usize, 0usize, 0usize, 0usize);
                        let mut first_failure: Option<(String, &'static str, String)> = None;
                        for job in jobs {
                            let key = (scope.clone(), job.clone());
                            let state = recovery_states
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .get(&key)
                                .copied();
                            if matches!(
                                state,
                                Some(RawDerivationState::Queued | RawDerivationState::Done)
                            ) {
                                continue;
                            }
                            if state == Some(RawDerivationState::Acknowledged) {
                                if !enqueue_raw_derivation(
                                    &recovery_states,
                                    &derive_tx,
                                    job,
                                    scope.clone(),
                                    account.clone(),
                                ) {
                                    deferred += 1;
                                }
                                continue;
                            }
                            let mut receipt_sent = false;
                            let mut recovery_stage = "load_envelope";
                            let result = async {
                                let envelope = store.load_signal_notification(&job).await?;
                                if envelope.notification.kind != SignalEnvelopeKind::History {
                                    return Ok::<bool, String>(false);
                                }
                                recovery_stage = "validate_account";
                                if !client.is_connected()
                                    || client
                                        .pn()
                                        .and_then(normalized_phone_from_pn_jid)
                                        .as_deref()
                                        != Some(account.as_str())
                                {
                                    return Err("WhatsApp account changed".into());
                                }
                                recovery_stage = "load_identity";
                                let identity =
                                    store.inbound_job_stanza_identity(job.clone()).await?;
                                let stanza = SignalStanzaEnvelope {
                                    identity,
                                    node_bytes: envelope.node_bytes.clone(),

                                    capture_ref: None,
                                };
                                let Some(_lease) =
                                    UninterpretedStanzaLease::acquire(store.clone(), stanza)
                                else {
                                    recovery_stage = "acquire_lease";
                                    return Err("History stanza is busy".into());
                                };
                                recovery_stage = "decode_stanza";
                                let node = whatsapp_rust::OwnedNodeRef::new(envelope.node_bytes)
                                    .map_err(|_| "History stanza invalid")?;
                                let message_id = node
                                    .get()
                                    .attrs()
                                    .optional_string("id")
                                    .ok_or("History stanza id missing")?
                                    .into_owned();
                                recovery_stage = "replay_raw";
                                if !client
                                    .replay_raw_history_notification(
                                        message_id,
                                        job.clone(),
                                        envelope.notification.plaintext.to_vec(),
                                        envelope.notification.padding_version,
                                    )
                                    .await?
                                {
                                    return Err("RAW history notification remains pending".into());
                                }
                                receipt_sent = true;
                                recovery_stage = "receipt_sent";
                                Ok(true)
                            }
                            .await;
                            if receipt_sent {
                                receipts += 1;
                            }
                            match result {
                                Ok(true) => {
                                    recovery_states
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner())
                                        .insert(key, RawDerivationState::Acknowledged);
                                    if !enqueue_raw_derivation(
                                        &recovery_states,
                                        &derive_tx,
                                        job,
                                        scope.clone(),
                                        account.clone(),
                                    ) {
                                        deferred += 1;
                                    }
                                }
                                Ok(false) => {
                                    skipped += 1;
                                }
                                Err(error) => {
                                    failures += 1;
                                    if first_failure.is_none() {
                                        first_failure = Some((job, recovery_stage, error));
                                    }
                                }
                            }
                        }
                        if let Some((job, stage, error)) = first_failure {
                            crate::commands::log_backend(
                                "warn",
                                &format!(
                                    "[whatsapp] RAW recovery failure sample job={job} stage={stage} class={} error={error}",
                                    raw_recovery_failure_class(&error),
                                ),
                            );
                        }
                        crate::commands::log_backend(
                            "info",
                            &format!(
                                "[whatsapp] RAW recovery stage=jobs elapsed_ms={} receipts={} skipped={} failures={} derive_deferred={}",
                                jobs_started.elapsed().as_millis(),
                                receipts,
                                skipped,
                                failures,
                                deferred
                            ),
                        );
                        cursor = next;
                        if cursor.is_none() {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                } else {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] RAW recovery stage=scope class=failed",
                    );
                }
            } else {
                crate::commands::log_backend(
                    "debug",
                    "[whatsapp] RAW recovery stage=account class=unavailable",
                );
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {},
                changed = finished.changed() => { if changed.is_err() || *finished.borrow() { break; } },
            }
        }
    });
}

fn enqueue_protocol_attention(service: &WhatsAppService, record: (String, String)) {
    let mut queue = service
        .protocol_attention
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !queue.contains(&record) {
        if queue.len() < 128 {
            queue.push_back(record);
        } else {
            service
                .protocol_attention_overflow
                .store(true, Ordering::Release);
        }
    }
}

// The 0.8 SDK no longer exposes the fork-only own-device protocol replay
// candidate API. Keep legacy RAW records pending; new captures are handled by
// the supported durability hooks and are not routed through this worker.
#[cfg(any())]
async fn apply_protocol_record(
    store: &Arc<OntologyWhatsAppBackend>,
    client: &Arc<whatsapp_rust::Client>,
    record: String,
    scope: &str,
) -> Result<(), String> {
    let stanza = store.load_uninterpreted_stanza(record.clone()).await?;
    store
        .verify_uninterpreted_receipt(record, scope.to_string(), &stanza)
        .await?;
    let node =
        whatsapp_rust::OwnedNodeRef::new(stanza.node_bytes).map_err(|_| "RAW stanza invalid")?;
    if let Some((jobs, lease)) = client
        .stage_own_device_protocol_candidate(store.clone(), &node)
        .await?
    {
        for job in jobs {
            if client
                .apply_durable_protocol_key_share(&lease, &job)
                .await?
            {
                store.complete_protocol_key_job(job).await?;
            }
        }
    }
    Ok(())
}

fn retryable_protocol_recovery_error(error: &str) -> bool {
    matches!(
        error,
        "logical message is already being processed"
            | "Signal conflict retry limit reached"
            | "Inbound directory unavailable"
            | "Inbound stanza file unavailable"
            | "Inbound stanza file read failed"
            | "Inbound stanza read task failed"
    ) || error.starts_with("Signal snapshot failed:")
        || error.starts_with("Signal storage failed:")
}

#[cfg(any())]
async fn drain_protocol_attention(
    service: &WhatsAppService,
    store: &Arc<OntologyWhatsAppBackend>,
    client: &Arc<whatsapp_rust::Client>,
    scope: &str,
) -> bool {
    let mut failed = false;
    loop {
        let item = service
            .protocol_attention
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        let Some((record, queued_scope)) = item else {
            break;
        };
        if queued_scope != scope {
            continue;
        }
        match store
            .project_local_sensitive_window(record.clone(), scope.to_string())
            .await
        {
            Ok(true) => {
                if let Err(error) = apply_protocol_record(store, client, record, scope).await {
                    failed |= retryable_protocol_recovery_error(&error);
                }
            }
            Ok(false) => {}
            Err(_) => {
                failed = true;
                if matches!(
                    store
                        .is_pending_scoped_raw_stanza(record.clone(), scope.to_string())
                        .await,
                    Ok(true)
                ) {
                    if let Err(error) = apply_protocol_record(store, client, record, scope).await {
                        failed |= retryable_protocol_recovery_error(&error);
                    }
                }
            }
        }
    }
    failed
}

#[cfg(any())]
pub(crate) async fn test_protocol_attention_drain(
    service: &WhatsAppService,
    store: &Arc<OntologyWhatsAppBackend>,
    client: &Arc<whatsapp_rust::Client>,
    scope: &str,
    item: (String, String),
) -> bool {
    enqueue_protocol_attention(service, item.clone());
    enqueue_protocol_attention(service, item);
    drain_protocol_attention(service, store, client, scope).await
}

/// Recover only own-device app-state key shares from already durable RAW jobs.
fn protocol_recovery_should_continue(
    has_scope: bool,
    progressed: bool,
    recent: bool,
    raw_more: bool,
    jobs_more: bool,
) -> bool {
    has_scope && progressed && (recent || raw_more || jobs_more)
}

#[cfg(any())]
fn spawn_protocol_key_recovery(
    executor: DbExecutor,
    store: Arc<OntologyWhatsAppBackend>,
    client: Arc<whatsapp_rust::Client>,
    wake: Arc<tokio::sync::Notify>,
    mut finished: tokio::sync::watch::Receiver<bool>,
    running: Arc<AtomicBool>,
    service: WhatsAppService,
) {
    tauri::async_runtime::spawn(async move {
        use whatsapp_rust::store::signal_overlay::{
            SignalAtomicStore, SignalStanzaEnvelope, UninterpretedStanzaLease,
        };
        while running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            if *finished.borrow() {
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {},
                changed = finished.changed() => { if changed.is_err() || *finished.borrow() { return; } },
            }
        }
        let _guard = HistoryNotificationWorkerGuard(running);
        let mut raw_cursor = None;
        let mut jobs_cursor = None;
        let mut raw_done = false;
        let mut jobs_done = false;
        let mut recent_cursor = None;
        let mut recent_snapshot = None;
        let mut scan_recent = true;
        let mut retry_recent_at: Option<tokio::time::Instant> = None;
        let mut last_scope: Option<String> = None;
        loop {
            let notified = wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if *finished.borrow() {
                break;
            }
            if retry_recent_at.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
                scan_recent = true;
                recent_cursor = None;
                recent_snapshot = None;
                retry_recent_at = None;
            }
            let mut retry = false;
            let mut progressed = false;
            let mut has_scope = false;
            if let Some(account) = client.pn().and_then(normalized_phone_from_pn_jid) {
                if let Ok(scope) =
                    crate::whatsapp_store::ensure_whatsapp_import_scope(&executor, &account).await
                {
                    has_scope = true;
                    if last_scope.as_deref() != Some(scope.as_str()) {
                        last_scope = Some(scope.clone());
                        raw_cursor = None;
                        jobs_cursor = None;
                        raw_done = false;
                        jobs_done = false;
                        recent_cursor = None;
                        recent_snapshot = None;
                        scan_recent = true;
                    }
                    retry |= drain_protocol_attention(&service, &store, &client, &scope).await;
                    if service
                        .protocol_attention_overflow
                        .swap(false, Ordering::AcqRel)
                    {
                        scan_recent = true;
                        recent_cursor = None;
                        recent_snapshot = None;
                    }
                    if scan_recent {
                        executor.yield_to_wal_maintenance().await;
                        if *finished.borrow() {
                            return;
                        }
                        match store
                            .recent_protocol_stanzas(
                                scope.clone(),
                                recent_snapshot,
                                recent_cursor.take(),
                            )
                            .await
                        {
                            Ok((records, snapshot, next)) => {
                                progressed = true;
                                recent_cursor = next;
                                recent_snapshot = Some(snapshot);
                                for record in records {
                                    retry |=
                                        drain_protocol_attention(&service, &store, &client, &scope)
                                            .await;
                                    if *finished.borrow() {
                                        return;
                                    }
                                    match store
                                        .project_local_sensitive_window(
                                            record.clone(),
                                            scope.clone(),
                                        )
                                        .await
                                    {
                                        Ok(true) => {
                                            if let Err(error) = apply_protocol_record(
                                                &store, &client, record, &scope,
                                            )
                                            .await
                                            {
                                                retry |= retryable_protocol_recovery_error(&error);
                                            }
                                        }
                                        Ok(false) => {}
                                        Err(_) => {
                                            retry = true;
                                            if matches!(
                                                store
                                                    .is_pending_scoped_raw_stanza(
                                                        record.clone(),
                                                        scope.clone()
                                                    )
                                                    .await,
                                                Ok(true)
                                            ) {
                                                if let Err(error) = apply_protocol_record(
                                                    &store, &client, record, &scope,
                                                )
                                                .await
                                                {
                                                    retry |=
                                                        retryable_protocol_recovery_error(&error);
                                                }
                                            }
                                        }
                                    }
                                }
                                if recent_cursor.is_none() {
                                    scan_recent = false;
                                    recent_snapshot = None;
                                }
                            }
                            Err(error) => {
                                retry |= retryable_protocol_recovery_error(&error);
                                scan_recent = false;
                                recent_snapshot = None;
                            }
                        }
                    } else {
                        if !raw_done {
                            match store
                                .pending_uninterpreted_stanzas_in_scope(
                                    raw_cursor.take(),
                                    scope.clone(),
                                )
                                .await
                            {
                                Ok((records, next)) => {
                                    progressed = true;
                                    raw_cursor = next;
                                    raw_done = raw_cursor.is_none();
                                    for record in records {
                                        tokio::select! { _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}, _ = wake.notified() => {} }
                                        if *finished.borrow() {
                                            return;
                                        }
                                        retry |= drain_protocol_attention(
                                            &service, &store, &client, &scope,
                                        )
                                        .await;
                                        if let Err(error) =
                                            apply_protocol_record(&store, &client, record, &scope)
                                                .await
                                        {
                                            retry |= retryable_protocol_recovery_error(&error);
                                        }
                                    }
                                }
                                Err(error) => {
                                    retry |= retryable_protocol_recovery_error(&error);
                                    raw_done = true;
                                }
                            }
                        }
                        if !jobs_done {
                            match store
                                .pending_protocol_jobs_in_scope(jobs_cursor.take(), scope.clone())
                                .await
                            {
                                Ok((jobs, next)) => {
                                    progressed = true;
                                    jobs_cursor = next;
                                    jobs_done = jobs_cursor.is_none();
                                    for job in jobs {
                                        tokio::select! { _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}, _ = wake.notified() => {} }
                                        if *finished.borrow() {
                                            return;
                                        }
                                        retry |= drain_protocol_attention(
                                            &service, &store, &client, &scope,
                                        )
                                        .await;
                                        let result = async {
                                            let envelope =
                                                store.load_signal_notification(&job).await?;
                                            let identity = store
                                                .inbound_job_stanza_identity(job.clone())
                                                .await?;
                                            let stanza = SignalStanzaEnvelope {
                                                identity,
                                                node_bytes: envelope.node_bytes,

                                                capture_ref: None,
                                            };
                                            let Some(lease) = UninterpretedStanzaLease::acquire(
                                                store.clone(),
                                                stanza,
                                            ) else {
                                                return Err(
                                                    "logical message is already being processed"
                                                        .to_string(),
                                                );
                                            };
                                            if client
                                                .apply_durable_protocol_key_share(&lease, &job)
                                                .await?
                                            {
                                                store.complete_protocol_key_job(job).await?;
                                            }
                                            Ok::<(), String>(())
                                        }
                                        .await;
                                        if let Err(error) = result {
                                            retry |= retryable_protocol_recovery_error(&error);
                                        }
                                    }
                                }
                                Err(error) => {
                                    retry |= retryable_protocol_recovery_error(&error);
                                    jobs_done = true;
                                }
                            }
                        }
                    }
                }
            }
            if retry && retry_recent_at.is_none() {
                retry_recent_at =
                    Some(tokio::time::Instant::now() + std::time::Duration::from_secs(60));
            }
            if protocol_recovery_should_continue(
                has_scope,
                progressed,
                scan_recent,
                !raw_done,
                !jobs_done,
            ) {
                tokio::select! {
                    _ = &mut notified => {},
                    _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {},
                    changed = finished.changed() => { if changed.is_err() || *finished.borrow() { break; } },
                }
                continue;
            }
            if has_scope && raw_done && jobs_done {
                raw_done = false;
                jobs_done = false;
            }
            tokio::select! {
                _ = &mut notified => {},
                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {},
                changed = finished.changed() => { if changed.is_err() || *finished.borrow() { break; } },
            }
        }
    });
}

pub(crate) async fn index_saved_raw_history(
    executor: &DbExecutor,
    proof: crate::whatsapp_store::HistoryRawProof,
    raw: bytes::Bytes,
    account: String,
    scope: String,
) -> Result<(), String> {
    crate::whatsapp_store::begin_raw_history_page(executor, proof.clone()).await?;
    let (occurrences, conclusive) =
        tokio::task::spawn_blocking(move || history_raw_occurrences(&raw, &account))
            .await
            .map_err(|_| "RAW indexing task failed")??;
    let window =
        persist_raw_history_window(executor, proof.clone(), occurrences, scope.clone()).await?;
    for (chat, (_, _, event, ambiguous)) in window.anchors {
        if ambiguous {
            continue;
        }
        let lookup = event.clone();
        let expected_source = proof.record.clone();
        let same_source = executor
            .read(move |conn| {
                crate::owl::get_iri_property(
                    conn,
                    &lookup,
                    "foundation:whatsappRawEventSourceRecord",
                )
                .map(|source| source.as_deref() == Some(expected_source.as_str()))
                .map_err(|error| error.to_string())
            })
            .await?;
        if same_source {
            crate::whatsapp_raw_recovery::upsert_anchor(
                executor,
                crate::core_ontology::whatsapp::SESSION_IRI.into(),
                scope.clone(),
                chat,
                event,
            )
            .await?;
        }
    }
    if !conclusive {
        crate::whatsapp_store::mark_raw_history_inconclusive(executor, proof, scope).await?;
        return Err("RAW history structure remains inconclusive".into());
    }
    crate::whatsapp_store::complete_raw_history_page(executor, proof, window.manifest).await?;
    Ok(())
}

#[cfg(any())]
fn start_inbound_recovery(service: WhatsAppService, store: Arc<OntologyWhatsAppBackend>) {
    if service
        .inbound_recovery_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        use whatsapp_rust::store::signal_overlay::{SignalAtomicStore, SignalEnvelopeKind};
        let _guard = HistoryNotificationWorkerGuard(service.inbound_recovery_running.clone());
        let mut cursor = None;
        let mut raw_cursor = None;
        loop {
            let client = {
                let bot = service
                    .bot
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                bot.as_ref()
                    .filter(|bot| bot.is_running())
                    .map(|bot| bot.client.clone())
            };
            let Some(client) = client.filter(|client| client.is_connected()) else {
                cursor = None;
                raw_cursor = None;
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                continue;
            };
            match store.pending_inbound_jobs(cursor.take()).await {
                Ok((jobs, next)) => {
                    cursor = next;
                    for job in jobs {
                        if !client.is_connected() {
                            cursor = None;
                            break;
                        }
                        let result = match store.load_signal_notification(&job).await {
                            Ok(envelope) => {
                                let identity = match store
                                    .inbound_job_stanza_identity(job.clone())
                                    .await
                                {
                                    Ok(identity) => identity,
                                    Err(error) => {
                                        crate::commands::log_backend(
                                            "error",
                                            &format!(
                                                "[whatsapp] inbound recovery remains pending: {error}"
                                            ),
                                        );
                                        continue;
                                    }
                                };
                                let stanza =
                                    whatsapp_rust::store::signal_overlay::SignalStanzaEnvelope {
                                        identity,
                                        node_bytes: envelope.node_bytes.clone(),

                                        capture_ref: None,
                                    };
                                let Some(lease) = whatsapp_rust::store::signal_overlay::UninterpretedStanzaLease::acquire(store.clone(), stanza) else { continue; };
                                let baseline = match store.inbound_job_is_v2(job.clone()).await {
                                    Ok(true) => match store
                                        .gate_inbound_attempts(
                                            &client,
                                            &lease,
                                            supported_inbound_gate_content,
                                        )
                                        .await
                                    {
                                        Ok(baseline) => Some(baseline),
                                        Err(error) => {
                                            crate::commands::log_backend(
                                                "error",
                                                &format!(
                                                    "[whatsapp] inbound gate remains pending: {error}"
                                                ),
                                            );
                                            continue;
                                        }
                                    },
                                    Ok(false) => None,
                                    Err(error) => {
                                        crate::commands::log_backend(
                                            "error",
                                            &format!(
                                                "[whatsapp] inbound recovery remains pending: {error}"
                                            ),
                                        );
                                        continue;
                                    }
                                };
                                match store.inbound_job_has_pending_raw(job.clone()).await {
                                    Ok(true) => continue,
                                    Err(error) => {
                                        crate::commands::log_backend(
                                            "error",
                                            &format!(
                                                "[whatsapp] inbound recovery remains pending: {error}"
                                            ),
                                        );
                                        continue;
                                    }
                                    Ok(false) => {}
                                }
                                match envelope.notification.kind {
                                    SignalEnvelopeKind::Message => match baseline {
                                        Some(baseline) => {
                                            client
                                                .replay_stored_inbound_message_guarded(
                                                    &lease, &job, baseline,
                                                )
                                                .await
                                        }
                                        None => {
                                            Err("Legacy inbound message requires reconciliation"
                                                .into())
                                        }
                                    },
                                    SignalEnvelopeKind::Unknown => {
                                        Err("Unknown RAW content remains pending".into())
                                    }
                                    SignalEnvelopeKind::History => {
                                        let active = service
                                            .history_notification_jobs
                                            .lock()
                                            .unwrap_or_else(|error| error.into_inner())
                                            .contains(&job);
                                        if active {
                                            continue;
                                        }
                                        client
                                            .replay_signal_stanza_jobs(
                                                store.as_ref(),
                                                &[job.clone()],
                                            )
                                            .await
                                    }
                                }
                            }
                            Err(error) => Err(error),
                        };
                        if let Err(error) = result {
                            crate::commands::log_backend(
                                "error",
                                &format!("[whatsapp] inbound recovery remains pending: {error}"),
                            );
                        }
                    }
                }
                Err(error) => {
                    cursor = None;
                    crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] inbound recovery scan failed: {error}"),
                    );
                }
            }
            match store.pending_uninterpreted_stanzas(raw_cursor.take()).await {
                Ok((records, next)) => {
                    raw_cursor = next;
                    for record in records {
                        if !client.is_connected() {
                            raw_cursor = None;
                            break;
                        }
                        let result = async {
                            let stanza = store.load_uninterpreted_stanza(record.clone()).await?;
                            let lease = client
                                .replay_preserved_bot_stanza(
                                    store.clone(),
                                    stanza.node_bytes.clone(),
                                )
                                .await?;
                            store.complete_uninterpreted_stanza(record, &stanza).await?;
                            drop(lease);
                            Ok::<(), String>(())
                        }
                        .await;
                        if let Err(error) = result {
                            crate::commands::log_backend(
                                "error",
                                &format!(
                                    "[whatsapp] uninterpreted stanza remains pending: {error}"
                                ),
                            );
                        }
                    }
                }
                Err(error) => {
                    raw_cursor = None;
                    crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] uninterpreted stanza scan failed: {error}"),
                    );
                }
            }
            if cursor.is_none() && raw_cursor.is_none() {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        }
    });
}

async fn history_notification_fair_step<P, PF, A, S, SF>(
    active: &mut Option<String>,
    pending: P,
    is_active: A,
    settled: S,
) -> (bool, bool)
where
    P: FnOnce() -> PF,
    PF: std::future::Future<Output = bool>,
    A: FnOnce(&str) -> bool,
    S: FnOnce() -> SF,
    SF: std::future::Future<Output = Option<String>>,
{
    let pending_work = pending().await;
    if active.as_deref().is_some_and(is_active) {
        return (pending_work, true);
    }
    *active = None;
    if let Some(job) = settled().await {
        *active = Some(job);
        (true, false)
    } else {
        (pending_work, false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppHubCursor {
    sort_value: String,
    subject: String,
}

#[derive(PartialEq, Eq, Hash)]
struct HubConversationReadKey {
    snapshot_tx: i64,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
}

type HubConversationRead = tokio::sync::OnceCell<Result<String, String>>;

#[derive(Default)]
struct HubConversationReads(Mutex<HashMap<HubConversationReadKey, Weak<HubConversationRead>>>);

impl HubConversationReads {
    fn share(
        &self,
        key: HubConversationReadKey,
    ) -> Result<(Arc<HubConversationRead>, bool), String> {
        let mut reads = self.0.lock().map_err(|error| error.to_string())?;
        reads.retain(|_, read| read.strong_count() != 0);
        if let Some(existing) = reads.get(&key).and_then(Weak::upgrade) {
            return Ok((existing, true));
        }
        // Only overlapping requests hold a result; a later read uses the database again.
        let read = Arc::new(HubConversationRead::new());
        reads.insert(key, Arc::downgrade(&read));
        Ok((read, false))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubPage<T> {
    items: Vec<T>,
    next_cursor: Option<WhatsAppHubCursor>,
    has_more: bool,
    total_count: usize,
    snapshot_tx: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubConversation {
    iri: String,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    imported_message_count: Option<usize>,
    last_activity_at: Option<String>,
    history_coverage_state: Option<String>,
    latest_message: Option<WhatsAppHubMessagePreview>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubProfileImage {
    status: &'static str,
    file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_group: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubMessagePreview {
    sender_label: String,
    preview: String,
    timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubStatus {
    iri: String,
    label: String,
    published_at: Option<String>,
    author_label: Option<String>,
    content: Option<String>,
    image_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubSnapshot {
    snapshot_tx: i64,
    session_iri: &'static str,
    connection_state: String,
    phone_number: Option<String>,
    phone_number_availability: &'static str,
    import_state: String,
    import_phase: String,
    import_scope_iri: Option<String>,
    imported_message_count: Option<usize>,
    oldest_imported_message_at: Option<String>,
    pending_message_count: Option<usize>,
    active_conversation_label: Option<String>,
    active_conversation_discovered_count: usize,
    media_failures: usize,
    ingestion_paused: bool,
}

const WHATSAPP_HUB_PAGE_MAX: usize = 50;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppConversationIdentityView {
    state: &'static str,
    label: Option<String>,
    source: Option<&'static str>,
    person_iri: Option<String>,
    identity_iri: Option<String>,
    is_group: Option<bool>,
    read_tx: i64,
}

fn valid_whatsapp_phone(key: &str) -> Option<String> {
    let digits = key.strip_suffix("@s.whatsapp.net")?;
    (digits.len() >= 7 && digits.len() <= 15 && digits.bytes().all(|c| c.is_ascii_digit()))
        .then(|| format!("+{digits}"))
}

fn usable_identity_name(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()
        && !value.contains('@')
        && value != "Contato do WhatsApp"
        && value != "Remetente não identificado"
        && !value.starts_with("Contato +"))
    .then_some(value)
}

fn literal_set(
    rows: &[(String, String, crate::owl::Object)],
    subject: &str,
    predicate: &str,
) -> HashSet<String> {
    rows.iter()
        .filter(|(s, p, _)| s == subject && p == predicate)
        .filter_map(|(_, _, v)| v.as_literal())
        .collect()
}

fn iri_set(
    rows: &[(String, String, crate::owl::Object)],
    subject: &str,
    predicate: &str,
) -> HashSet<String> {
    rows.iter()
        .filter(|(s, p, _)| s == subject && p == predicate)
        .filter_map(|(_, _, v)| v.as_iri().map(str::to_owned))
        .collect()
}

fn unique(values: &HashSet<String>) -> Option<&str> {
    (values.len() == 1)
        .then(|| values.iter().next().map(String::as_str))
        .flatten()
}

fn observed_identity_name(
    conn: &crate::owl::Connection,
    target: &str,
    target_property: &str,
    source: &str,
    source_key: Option<&str>,
    snapshot_tx: i64,
) -> Result<Result<Option<String>, ()>, String> {
    let all_targets = [
        "foundation:whatsappNameObservationIdentity",
        "foundation:whatsappNameObservationConversation",
        "foundation:whatsappNameObservationSession",
    ];
    let others: Vec<&str> = all_targets
        .into_iter()
        .filter(|property| *property != target_property)
        .collect();
    let result = crate::owl::aggregate_observations_as_of(
        conn,
        &crate::owl::ObservationAggregateQuery {
            target_predicate: target_property,
            other_target_predicates: &others,
            target_iri: target,
            source_predicate: "foundation:whatsappNameObservationSource",
            source,
            value_predicate: "foundation:whatsappNameObservationValue",
            timestamp_predicate: "foundation:whatsappNameObservationTimestamp",
            source_key: source_key.map(|key| ("foundation:whatsappNameObservationSourceKey", key)),
            snapshot_tx,
        },
    )
    .map_err(|e| e.to_string())?;
    let mut values = result.undated_values;
    values.extend(result.values_at_max);
    values.sort();
    values.dedup();
    if values.len() > 1 {
        return Ok(Err(()));
    }
    Ok(Ok(values
        .first()
        .and_then(|value| usable_identity_name(value))
        .map(str::to_owned)))
}

fn observed_conversation_name(
    conn: &crate::owl::Connection,
    facts: &[(String, String, crate::owl::Object)],
    conversation: &str,
    read_tx: i64,
) -> Result<Result<Option<(String, &'static str)>, ()>, String> {
    for source in ["conversation_display", "conversation_name"] {
        match observed_identity_name(
            conn,
            conversation,
            "foundation:whatsappNameObservationConversation",
            source,
            None,
            read_tx,
        )? {
            Ok(Some(value)) => return Ok(Ok(Some((value, source)))),
            Ok(None) => {}
            Err(()) => return Ok(Err(())),
        }
        if source == "conversation_display" {
            let values = literal_set(
                facts,
                conversation,
                "foundation:whatsappConversationDisplayName",
            );
            if values.len() > 1 {
                return Ok(Err(()));
            }
            if let Some(value) = unique(&values).and_then(usable_identity_name) {
                return Ok(Ok(Some((value.to_string(), source))));
            }
        }
    }
    Ok(Ok(None))
}

fn observed_group_name(
    conn: &crate::owl::Connection,
    facts: &[(String, String, crate::owl::Object)],
    conversation: &str,
    read_tx: i64,
) -> Result<Result<Option<(String, &'static str)>, ()>, String> {
    let mut undated_update: Option<String> = None;
    for source in ["group_subject_update", "group_subject_fetch"] {
        let result = crate::owl::aggregate_observations_as_of(
            conn,
            &crate::owl::ObservationAggregateQuery {
                target_predicate: "foundation:whatsappNameObservationConversation",
                other_target_predicates: &[
                    "foundation:whatsappNameObservationIdentity",
                    "foundation:whatsappNameObservationSession",
                ],
                target_iri: conversation,
                source_predicate: "foundation:whatsappNameObservationSource",
                source,
                value_predicate: "foundation:whatsappNameObservationValue",
                timestamp_predicate: "foundation:whatsappNameObservationTimestamp",
                source_key: None,
                snapshot_tx: read_tx,
            },
        )
        .map_err(|e| e.to_string())?;
        let dated = result.max_timestamp.is_some();
        let mut values = result.undated_values;
        values.extend(result.values_at_max);
        values.sort();
        values.dedup();
        if values.len() > 1 {
            return Ok(Err(()));
        }
        if let Some(value) = values.first().and_then(|value| usable_identity_name(value)) {
            if source == "group_subject_update" && !dated {
                undated_update = Some(value.to_string());
                continue;
            }
            if undated_update
                .as_deref()
                .is_some_and(|previous| previous != value)
            {
                return Ok(Err(()));
            }
            return Ok(Ok(Some((value.to_string(), source))));
        }
    }
    if let Some(value) = undated_update {
        return Ok(Ok(Some((value, "group_subject_update"))));
    }
    observed_conversation_name(conn, facts, conversation, read_tx)
}

fn observed_contact_name(
    conn: &crate::owl::Connection,
    identity: Option<&str>,
    source_key: &str,
    source: &str,
    snapshot_tx: i64,
) -> Result<Result<Option<String>, ()>, String> {
    let aggregate = |target, target_property, others: &[&str], source_key_filter| {
        crate::owl::aggregate_observations_as_of(
            conn,
            &crate::owl::ObservationAggregateQuery {
                target_predicate: target_property,
                other_target_predicates: others,
                target_iri: target,
                source_predicate: "foundation:whatsappNameObservationSource",
                source,
                value_predicate: "foundation:whatsappNameObservationValue",
                timestamp_predicate: "foundation:whatsappNameObservationTimestamp",
                source_key: source_key_filter,
                snapshot_tx,
            },
        )
        .map_err(|e| e.to_string())
    };
    let session = aggregate(
        crate::core_ontology::whatsapp::SESSION_IRI,
        "foundation:whatsappNameObservationSession",
        &[
            "foundation:whatsappNameObservationIdentity",
            "foundation:whatsappNameObservationConversation",
        ],
        Some(("foundation:whatsappNameObservationSourceKey", source_key)),
    )?;
    let mut groups = vec![session];
    if let Some(identity) = identity {
        groups.push(aggregate(
            identity,
            "foundation:whatsappNameObservationIdentity",
            &[
                "foundation:whatsappNameObservationSession",
                "foundation:whatsappNameObservationConversation",
            ],
            None,
        )?);
    }
    let newest = groups.iter().filter_map(|group| group.max_timestamp).max();
    let mut values = HashSet::new();
    for group in groups {
        values.extend(group.undated_values);
        if newest.is_some() && group.max_timestamp == newest {
            values.extend(group.values_at_max);
        }
    }
    if values.len() > 1 {
        return Ok(Err(()));
    }
    Ok(Ok(unique(&values)
        .and_then(usable_identity_name)
        .map(str::to_owned)))
}

#[cfg(test)]
mod conversation_identity_tests {
    use super::{
        usable_identity_name, valid_whatsapp_phone, whatsapp_conversation_identities_read,
    };
    use crate::owl::{Object, Triple};

    fn fixture_db(path: &std::path::Path) -> crate::owl::Connection {
        let mut conn = foundation_core::eavto::initialize_db(path).unwrap();
        assert_test_triples(
            &mut conn,
            &[
                iri("test:active", "rdf:type", "foundation:Status"),
                literal("test:active", "rdfs:label", "Ativo"),
            ],
            "test",
        )
        .unwrap();
        crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
        assert_test_triples(
            &mut conn,
            &[iri(
                crate::core_ontology::whatsapp::SESSION_IRI,
                "rdf:type",
                "foundation:WhatsAppSession",
            )],
            "test",
        )
        .unwrap();
        conn
    }

    fn iri(s: &str, p: &str, o: &str) -> Triple {
        Triple::new(s, p, Object::Iri(o.to_owned()))
    }
    fn literal(s: &str, p: &str, v: &str) -> Triple {
        Triple::new(
            s,
            p,
            Object::Literal {
                value: v.into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        )
    }
    fn assert_test_triples(
        conn: &mut crate::owl::Connection,
        triples: &[Triple],
        origin: &str,
    ) -> Result<(), String> {
        let mut rows = triples.to_vec();
        for row in triples.iter().filter(|row| {
            matches!(
                row.predicate.as_str(),
                "foundation:whatsappNameObservationConversation"
                    | "foundation:whatsappNameObservationIdentity"
                    | "foundation:whatsappNameObservationSession"
            )
        }) {
            rows.push(iri(
                &row.subject,
                "rdf:type",
                "foundation:WhatsAppIdentityNameObservation",
            ));
        }
        crate::owl::assert_raw_triples_with_tx(conn, &rows, origin)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[test]
    fn received_sender_fallback_is_qualified_and_conservative() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("sender.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri("test:chat", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:chat", "foundation:whatsappConversationKey", "123@lid"),
                literal("test:chat", "rdfs:label", "Conversa do WhatsApp"),
                iri("test:person", "rdf:type", "foundation:Person"),
                literal(
                    "test:person",
                    "foundation:whatsappParticipantKey",
                    "5511999999999@s.whatsapp.net",
                ),
                iri("test:message", "rdf:type", "foundation:WhatsAppMessage"),
                iri(
                    "test:message",
                    "foundation:whatsappMessageConversation",
                    "test:chat",
                ),
                iri(
                    "test:message",
                    "foundation:whatsappMessageSender",
                    "test:person",
                ),
                literal(
                    "test:message",
                    "foundation:whatsappMessageDirectionState",
                    "received",
                ),
            ],
            "test",
        )
        .unwrap();
        let render = |conn: &crate::owl::Connection| -> serde_json::Value {
            serde_json::from_str(
                &whatsapp_conversation_identities_read(conn, &["test:chat".into()]).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            render(&conn)["test:chat"]["label"],
            "Remetente: +5511999999999"
        );
        assert_eq!(
            crate::owl::get_literal_property(&conn, "test:chat", "rdfs:label")
                .unwrap()
                .as_deref(),
            Some("Conversa do WhatsApp")
        );
        assert_test_triples(
            &mut conn,
            &[literal("test:person", "foundation:name", "Ana")],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:chat"]["label"], "Remetente: Ana");
        crate::owl::retract_raw_triples(
            &mut conn,
            &[literal(
                "test:person",
                "foundation:whatsappParticipantKey",
                "5511999999999@s.whatsapp.net",
            )],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:chat"]["label"], "Remetente: Ana");
        assert_test_triples(
            &mut conn,
            &[literal(
                "test:person",
                "foundation:name",
                "Remetente não identificado",
            )],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:chat"]["state"], "pending");
        assert_test_triples(
            &mut conn,
            &[
                literal("test:person", "foundation:name", "Ana"),
                literal(
                    "test:person",
                    "foundation:whatsappParticipantKey",
                    "5511999999999@s.whatsapp.net",
                ),
            ],
            "test",
        )
        .unwrap();
        assert_test_triples(
            &mut conn,
            &[literal(
                "test:message",
                "foundation:whatsappMessageDirectionState",
                "conflict",
            )],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:chat"]["state"], "pending");
        assert_test_triples(
            &mut conn,
            &[literal(
                "test:message",
                "foundation:whatsappMessageDirectionState",
                "received",
            )],
            "test",
        )
        .unwrap();
        assert_test_triples(
            &mut conn,
            &[iri(
                "test:message",
                "foundation:whatsappMessageSender",
                "foundation:ThisUser",
            )],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:chat"]["state"], "pending");
        assert_test_triples(
            &mut conn,
            &[iri(
                "test:message",
                "foundation:whatsappMessageSender",
                "test:person",
            )],
            "test",
        )
        .unwrap();
        assert_test_triples(
            &mut conn,
            &[
                iri("test:other", "rdf:type", "foundation:Person"),
                literal(
                    "test:other",
                    "foundation:whatsappParticipantKey",
                    "5511999999999@s.whatsapp.net",
                ),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:chat"]["state"], "pending");
        assert_test_triples(
            &mut conn,
            &[
                iri("test:group", "rdf:type", "foundation:WhatsAppConversation"),
                literal(
                    "test:group",
                    "foundation:whatsappConversationKey",
                    "123@g.us",
                ),
                literal("test:group", "rdfs:label", "Grupo do WhatsApp"),
                iri(
                    "test:group-message",
                    "rdf:type",
                    "foundation:WhatsAppMessage",
                ),
                iri(
                    "test:group-message",
                    "foundation:whatsappMessageConversation",
                    "test:group",
                ),
                iri(
                    "test:group-message",
                    "foundation:whatsappMessageSender",
                    "test:person",
                ),
                literal(
                    "test:group-message",
                    "foundation:whatsappMessageDirectionState",
                    "received",
                ),
            ],
            "test",
        )
        .unwrap();
        let group: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:group".into()]).unwrap(),
        )
        .unwrap();
        assert_ne!(group["test:group"]["source"], "received_sender");
        crate::owl::retract_raw_triples(
            &mut conn,
            &[literal(
                "test:other",
                "foundation:whatsappParticipantKey",
                "5511999999999@s.whatsapp.net",
            )],
            "test",
        )
        .unwrap();
        assert_test_triples(
            &mut conn,
            &[
                iri("test:unknown", "rdf:type", "foundation:WhatsAppMessage"),
                iri(
                    "test:unknown",
                    "foundation:whatsappMessageConversation",
                    "test:chat",
                ),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:chat"]["state"], "pending");
    }
    #[test]
    fn received_sender_projection_is_stable_in_wal_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.sqlite");
        let mut conn = fixture_db(&path);
        assert_test_triples(
            &mut conn,
            &[
                iri("test:chat", "rdf:type", "foundation:WhatsAppConversation"),
                iri("test:person", "rdf:type", "foundation:Person"),
                literal(
                    "test:person",
                    "foundation:whatsappParticipantKey",
                    "5511999999999@s.whatsapp.net",
                ),
                iri("test:message", "rdf:type", "foundation:WhatsAppMessage"),
                iri(
                    "test:message",
                    "foundation:whatsappMessageConversation",
                    "test:chat",
                ),
                iri(
                    "test:message",
                    "foundation:whatsappMessageSender",
                    "test:person",
                ),
                literal(
                    "test:message",
                    "foundation:whatsappMessageDirectionState",
                    "received",
                ),
            ],
            "test",
        )
        .unwrap();
        let mut writer = foundation_core::eavto::initialize_db(&path).unwrap();
        crate::owl::with_read_snapshot(&conn, |conn, tx| {
            let read = || super::received_sender_fallbacks(conn, &["test:chat".into()], tx);
            assert!(read()?.contains_key("test:chat"));
            std::thread::spawn(move || {
                assert_test_triples(
                    &mut writer,
                    &[
                        iri("test:unknown", "rdf:type", "foundation:WhatsAppMessage"),
                        iri(
                            "test:unknown",
                            "foundation:whatsappMessageConversation",
                            "test:chat",
                        ),
                    ],
                    "test",
                )
                .unwrap()
            })
            .join()
            .unwrap();
            assert!(read()?.contains_key("test:chat"));
            Ok(())
        })
        .unwrap();
        crate::owl::with_read_snapshot(&conn, |conn, tx| {
            assert!(super::received_sender_fallbacks(conn, &["test:chat".into()], tx)?.is_empty());
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn received_sender_synthetic_batch_timing() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("bench.sqlite"));
        let mut triples = Vec::new();
        let mut chats = Vec::new();
        for i in 0..50 {
            let chat = format!("test:chat-{i}");
            let person = format!("test:person-{i}");
            chats.push(chat.clone());
            triples.extend([
                iri(&chat, "rdf:type", "foundation:WhatsAppConversation"),
                literal(
                    &chat,
                    "foundation:whatsappConversationKey",
                    &format!("{i}@lid"),
                ),
                literal(&chat, "rdfs:label", "Conversa do WhatsApp"),
                iri(&person, "rdf:type", "foundation:Person"),
                literal(&person, "foundation:name", "Fixture"),
            ]);
            for j in 0..100 {
                let message = format!("test:message-{i}-{j}");
                triples.extend([
                    iri(&message, "rdf:type", "foundation:WhatsAppMessage"),
                    iri(&message, "foundation:whatsappMessageConversation", &chat),
                    iri(&message, "foundation:whatsappMessageSender", &person),
                    literal(
                        &message,
                        "foundation:whatsappMessageDirectionState",
                        "received",
                    ),
                ]);
            }
        }
        assert_test_triples(&mut conn, &triples, "test").unwrap();
        let start = std::time::Instant::now();
        let result: serde_json::Value =
            serde_json::from_str(&whatsapp_conversation_identities_read(&conn, &chats).unwrap())
                .unwrap();
        eprintln!(
            "synthetic identity projection: 50 conversations, 5000 messages, {} ms",
            start.elapsed().as_millis()
        );
        assert_eq!(result.as_object().unwrap().len(), 50);
        assert!(chats
            .iter()
            .all(|chat| result[chat]["source"] == "received_sender"));
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn received_sender_snapshot_does_not_block_p0_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p0.sqlite");
        let conn = fixture_db(&path);
        let executor = crate::eavto::DbExecutor::new(conn, path.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let reader = executor.clone();
        let task = tokio::spawn(async move {
            reader
                .read(move |conn| {
                    crate::owl::with_read_snapshot(conn, |conn, tx| {
                        super::received_sender_fallbacks(conn, &["test:empty".into()], tx)?;
                        ready_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(String::new())
                    })
                })
                .await
        });
        tokio::task::spawn_blocking(move || ready_rx.recv().unwrap())
            .await
            .unwrap();
        let start = std::time::Instant::now();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            executor.write_with_priority(crate::write_priority::USER_ACTION, |conn| {
                crate::owl::assert_raw_triples_with_tx(
                    conn,
                    &[literal("test:p0", "rdfs:label", "fixture")],
                    "test",
                )
                .map_err(|e| e.to_string())?;
                Ok(String::new())
            }),
        )
        .await
        .unwrap()
        .unwrap();
        eprintln!(
            "synthetic P0 during held snapshot: {} ms",
            start.elapsed().as_millis()
        );
        release_tx.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
    #[test]
    fn only_real_phone_jids_can_be_displayed_as_numbers() {
        assert_eq!(
            valid_whatsapp_phone("5511999999999@s.whatsapp.net").as_deref(),
            Some("+5511999999999")
        );
        for key in [
            "123456789012345@lid",
            "5511999@g.us",
            "55119@s.whatsapp.net",
            "55x1199999999@s.whatsapp.net",
        ] {
            assert!(valid_whatsapp_phone(key).is_none());
        }
        assert!(usable_identity_name("123456789012345@lid").is_none());
        assert!(usable_identity_name("Contato +5511999999999").is_none());
        assert_eq!(usable_identity_name("  Ana  "), Some("Ana"));
    }
    #[test]
    fn identity_recognizes_person_subclass() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("subclass.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri("test:Employee", "rdf:type", "owl:Class"),
                iri("test:Employee", "rdfs:subClassOf", "foundation:Person"),
                iri(
                    "test:conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:conversation",
                    "foundation:whatsappConversationKey",
                    "123@lid",
                ),
                literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
                iri("test:person", "rdf:type", "test:Employee"),
                literal(
                    "test:person",
                    "foundation:whatsappParticipantKey",
                    "123@lid",
                ),
                literal("test:person", "foundation:name", "Ana"),
            ],
            "test",
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:conversation".into()]).unwrap(),
        )
        .unwrap();
        assert_eq!(result["test:conversation"]["label"], "Ana");
        assert_eq!(result["test:conversation"]["state"], "resolved");
    }
    #[test]
    fn group_observations_are_conservative_and_authored_label_wins() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("group.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri("test:group", "rdf:type", "foundation:WhatsAppConversation"),
                literal(
                    "test:group",
                    "foundation:whatsappConversationKey",
                    "123@g.us",
                ),
                literal("test:group", "rdfs:label", "Grupo do WhatsApp"),
                iri(
                    "test:update",
                    "foundation:whatsappNameObservationConversation",
                    "test:group",
                ),
                literal(
                    "test:update",
                    "foundation:whatsappNameObservationSource",
                    "group_subject_update",
                ),
                literal(
                    "test:update",
                    "foundation:whatsappNameObservationValue",
                    "Família",
                ),
                iri(
                    "test:fetch",
                    "foundation:whatsappNameObservationConversation",
                    "test:group",
                ),
                literal(
                    "test:fetch",
                    "foundation:whatsappNameObservationSource",
                    "group_subject_fetch",
                ),
                literal(
                    "test:fetch",
                    "foundation:whatsappNameObservationValue",
                    "Amigos",
                ),
            ],
            "test",
        )
        .unwrap();
        let render = |conn: &crate::owl::Connection| -> serde_json::Value {
            serde_json::from_str(
                &whatsapp_conversation_identities_read(conn, &["test:group".into()]).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(render(&conn)["test:group"]["state"], "ambiguous");
        crate::owl::replace_all_property_literals(
            &mut conn,
            "test:group",
            "rdfs:label",
            &["Minha escolha"],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:group"]["label"], "Minha escolha");
    }
    #[test]
    fn dated_group_updates_use_source_time_and_ties_are_ambiguous() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("group-dates.sqlite"));
        let observation = |id: &str, value: &str, time: i64| {
            vec![
                iri(
                    id,
                    "foundation:whatsappNameObservationConversation",
                    "test:group",
                ),
                literal(
                    id,
                    "foundation:whatsappNameObservationSource",
                    "group_subject_update",
                ),
                literal(id, "foundation:whatsappNameObservationValue", value),
                Triple::new(
                    id,
                    "foundation:whatsappNameObservationTimestamp",
                    Object::Integer(time),
                ),
            ]
        };
        assert_test_triples(
            &mut conn,
            &[
                iri("test:group", "rdf:type", "foundation:WhatsAppConversation"),
                literal(
                    "test:group",
                    "foundation:whatsappConversationKey",
                    "123@g.us",
                ),
                literal("test:group", "rdfs:label", "Grupo do WhatsApp"),
            ],
            "test",
        )
        .unwrap();
        assert_test_triples(&mut conn, &observation("test:new", "Novo", 2000), "test").unwrap();
        assert_test_triples(&mut conn, &observation("test:old", "Antigo", 1000), "test").unwrap();
        let render = |conn: &crate::owl::Connection| -> serde_json::Value {
            serde_json::from_str(
                &whatsapp_conversation_identities_read(conn, &["test:group".into()]).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(render(&conn)["test:group"]["label"], "Novo");
        assert_test_triples(&mut conn, &observation("test:tie", "Outro", 2000), "test").unwrap();
        assert_eq!(render(&conn)["test:group"]["state"], "ambiguous");
    }
    #[test]
    fn unknown_conversation_kind_is_not_claimed_as_individual() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri(
                    "test:unknown",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:unknown",
                    "foundation:whatsappConversationKey",
                    "broadcast@unknown",
                ),
                literal("test:unknown", "rdfs:label", "Conversa do WhatsApp"),
            ],
            "test",
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:unknown".into()]).unwrap(),
        )
        .unwrap();
        assert!(result["test:unknown"]["isGroup"].is_null());
        assert_eq!(result["test:unknown"]["state"], "pending");
    }
    #[test]
    fn duplicate_key_is_ambiguous_before_filtering_candidate_class() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity-duplicate.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri(
                    "test:conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:conversation",
                    "foundation:whatsappConversationKey",
                    "123@lid",
                ),
                literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
                iri("test:person", "rdf:type", "foundation:Person"),
                literal(
                    "test:person",
                    "foundation:whatsappParticipantKey",
                    "123@lid",
                ),
                literal(
                    "test:invalid",
                    "foundation:whatsappParticipantKey",
                    "123@lid",
                ),
            ],
            "test",
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:conversation".into()]).unwrap(),
        )
        .unwrap();
        assert_eq!(result["test:conversation"]["state"], "ambiguous");
    }
    #[test]
    fn scoped_contact_identity_resolves_duplicate_person_key_only_when_linked() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(&dir.path().join("identity-scoped.sqlite")).unwrap();
        assert_test_triples(&mut conn, &[
            iri("test:active", "rdf:type", "foundation:Status"),
            literal("test:active", "rdfs:label", "Ativo"),
        ], "test").unwrap();
        foundation_core::owl::seed_icon_library(&mut conn);
        crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
        assert_test_triples(&mut conn, &[iri(crate::core_ontology::whatsapp::SESSION_IRI, "rdf:type", "foundation:WhatsAppSession")], "test").unwrap();
        let rows = [
            iri("test:chat", "rdf:type", "foundation:WhatsAppConversation"),
            literal("test:chat", "foundation:whatsappConversationKey", "123@lid"),
            literal("test:chat", "rdfs:label", "Conversa do WhatsApp"),
            iri("test:person", "rdf:type", "foundation:Person"),
            literal("test:person", "foundation:whatsappParticipantKey", "123@lid"),
            literal("test:person", "foundation:name", "Ana"),
            iri("test:duplicate", "rdf:type", "foundation:Person"),
            literal("test:duplicate", "foundation:whatsappParticipantKey", "123@lid"),
            literal("test:duplicate", "foundation:name", "Contato do WhatsApp"),
            iri("test:identity", "rdf:type", "foundation:WhatsAppContactIdentity"),
            iri("test:identity", "foundation:whatsappIdentitySession", crate::core_ontology::whatsapp::SESSION_IRI),
            literal("test:identity", "foundation:whatsappIdentityKey", "123@lid"),
            iri("test:identity", "foundation:whatsappIdentityPerson", "test:person"),
        ];
        assert_test_triples(&mut conn, &rows, "test").unwrap();
        let render = |conn: &crate::owl::Connection| -> serde_json::Value {
            serde_json::from_str(&whatsapp_conversation_identities_read(conn, &["test:chat".into()]).unwrap()).unwrap()
        };
        assert_eq!(render(&conn)["test:chat"]["state"], "resolved");
        assert_eq!(render(&conn)["test:chat"]["label"], "Ana");
        assert_eq!(render(&conn)["test:chat"]["personIri"], "test:person");
        crate::owl::replace_all_property_iris(&mut conn, "test:identity", "foundation:whatsappIdentitySession", &["test:other-session"], "test").unwrap();
        assert_eq!(render(&conn)["test:chat"]["state"], "ambiguous");
    }
    #[test]
    fn legacy_literal_datatype_prevents_identity_guess() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("legacy.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri(
                    "test:conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:conversation",
                    "foundation:whatsappConversationKey",
                    "123@lid",
                ),
                literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
                Triple::new(
                    "test:legacy",
                    "foundation:whatsappParticipantKey",
                    Object::Literal {
                        value: "123@lid".into(),
                        datatype: Some("xsd:token".into()),
                        language: None,
                    },
                ),
            ],
            "test",
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:conversation".into()]).unwrap(),
        )
        .unwrap();
        assert_eq!(result["test:conversation"]["state"], "ambiguous");
    }
    #[test]
    fn orphan_observation_prevents_guess_but_keeps_authored_label() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("orphan.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri(
                    "test:conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:conversation",
                    "foundation:whatsappConversationKey",
                    "5511999999999@s.whatsapp.net",
                ),
                literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
                iri(
                    "test:orphan",
                    "rdf:type",
                    "foundation:WhatsAppIdentityNameObservation",
                ),
                literal(
                    "test:orphan",
                    "foundation:whatsappNameObservationSource",
                    "contact_full",
                ),
                literal(
                    "test:orphan",
                    "foundation:whatsappNameObservationValue",
                    "Nome",
                ),
            ],
            "test",
        )
        .unwrap();
        let render = |conn: &crate::owl::Connection| -> serde_json::Value {
            serde_json::from_str(
                &whatsapp_conversation_identities_read(conn, &["test:conversation".into()])
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(render(&conn)["test:conversation"]["state"], "ambiguous");
        crate::owl::replace_all_property_literals(
            &mut conn,
            "test:conversation",
            "rdfs:label",
            &["Meu nome"],
            "test",
        )
        .unwrap();
        assert_eq!(render(&conn)["test:conversation"]["label"], "Meu nome");
    }
    #[test]
    fn malformed_observation_does_not_hide_other_conversations() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity.sqlite"));
        assert_test_triples(
            &mut conn,
            &[
                iri("test:bad", "rdf:type", "foundation:WhatsAppConversation"),
                literal("test:bad", "foundation:whatsappConversationKey", "123@lid"),
                literal("test:bad", "rdfs:label", "Conversa do WhatsApp"),
                iri(
                    "test:bad-observation",
                    "foundation:whatsappNameObservationConversation",
                    "test:bad",
                ),
                iri("test:good", "rdf:type", "foundation:WhatsAppConversation"),
                literal(
                    "test:good",
                    "foundation:whatsappConversationKey",
                    "5511999999999@s.whatsapp.net",
                ),
                literal("test:good", "rdfs:label", "Conversa do WhatsApp"),
            ],
            "test",
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:bad".into(), "test:good".into()])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(result["test:bad"]["state"], "error");
        assert_eq!(result["test:good"]["label"], "+5511999999999");
    }
    #[test]
    fn derives_phone_without_exposing_lid_or_changing_authored_label() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity.sqlite"));
        let key = "123456789012345@lid";
        let rows = [
            iri(
                "test:conversation",
                "rdf:type",
                "foundation:WhatsAppConversation",
            ),
            literal(
                "test:conversation",
                "foundation:whatsappConversationKey",
                key,
            ),
            literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
            iri("test:person", "rdf:type", "foundation:Person"),
            literal("test:person", "foundation:whatsappParticipantKey", key),
            literal(
                "test:person",
                "foundation:whatsappParticipantKey",
                "5511999999999@s.whatsapp.net",
            ),
            literal("test:person", "foundation:name", "Contato +5511999999999"),
        ];
        assert_test_triples(&mut conn, &rows, "test").unwrap();
        let json =
            whatsapp_conversation_identities_read(&conn, &["test:conversation".into()]).unwrap();
        let result: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(result["test:conversation"]["label"], "+5511999999999");
        assert_eq!(result["test:conversation"]["source"], "phone");
        assert_eq!(
            crate::owl::get_literal_property(&conn, "test:conversation", "rdfs:label")
                .unwrap()
                .as_deref(),
            Some("Conversa do WhatsApp")
        );
        crate::owl::replace_all_property_literals(
            &mut conn,
            "test:conversation",
            "rdfs:label",
            &["Meu título"],
            "test",
        )
        .unwrap();
        let json =
            whatsapp_conversation_identities_read(&conn, &["test:conversation".into()]).unwrap();
        let result: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(result["test:conversation"]["label"], "Meu título");
    }
    #[test]
    fn observations_with_no_time_and_ties_never_choose_arbitrarily() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity.sqlite"));
        let key = "123@lid";
        let rows = [
            iri(
                "test:conversation",
                "rdf:type",
                "foundation:WhatsAppConversation",
            ),
            literal(
                "test:conversation",
                "foundation:whatsappConversationKey",
                key,
            ),
            literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
            iri(
                "test:observation-a",
                "foundation:whatsappNameObservationConversation",
                "test:conversation",
            ),
            literal(
                "test:observation-a",
                "foundation:whatsappNameObservationSource",
                "conversation_display",
            ),
            literal(
                "test:observation-a",
                "foundation:whatsappNameObservationValue",
                "Alice",
            ),
        ];
        assert_test_triples(&mut conn, &rows, "test").unwrap();
        let render = |conn: &crate::owl::Connection| -> serde_json::Value {
            serde_json::from_str(
                &whatsapp_conversation_identities_read(conn, &["test:conversation".into()])
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(render(&conn)["test:conversation"]["label"], "Alice");
        let conflicting = [
            iri(
                "test:observation-b",
                "foundation:whatsappNameObservationConversation",
                "test:conversation",
            ),
            literal(
                "test:observation-b",
                "foundation:whatsappNameObservationSource",
                "conversation_display",
            ),
            literal(
                "test:observation-b",
                "foundation:whatsappNameObservationValue",
                "Beatriz",
            ),
        ];
        assert_test_triples(&mut conn, &conflicting, "test").unwrap();
        assert_eq!(render(&conn)["test:conversation"]["state"], "ambiguous");
        assert!(render(&conn)["test:conversation"]["label"].is_null());
    }
    #[test]
    fn dated_and_undated_contact_observations_with_different_values_are_ambiguous() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity-time.sqlite"));
        let key = "123@lid";
        let mut rows = vec![
            iri(
                "test:conversation",
                "rdf:type",
                "foundation:WhatsAppConversation",
            ),
            literal(
                "test:conversation",
                "foundation:whatsappConversationKey",
                key,
            ),
            literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
        ];
        for (id, value) in [("test:dated", "Ana"), ("test:undated", "Bia")] {
            rows.push(iri(
                id,
                "foundation:whatsappNameObservationSession",
                crate::core_ontology::whatsapp::SESSION_IRI,
            ));
            rows.push(literal(
                id,
                "foundation:whatsappNameObservationSourceKey",
                key,
            ));
            rows.push(literal(
                id,
                "foundation:whatsappNameObservationSource",
                "contact_full",
            ));
            rows.push(literal(
                id,
                "foundation:whatsappNameObservationValue",
                value,
            ));
        }
        rows.push(Triple::new(
            "test:dated",
            "foundation:whatsappNameObservationTimestamp",
            Object::Integer(100),
        ));
        assert_test_triples(&mut conn, &rows, "test").unwrap();
        let result: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:conversation".into()]).unwrap(),
        )
        .unwrap();
        assert_eq!(result["test:conversation"]["state"], "ambiguous");
    }

    #[test]
    fn contact_name_precedes_conversation_and_equal_time_conflicts_block_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity.sqlite"));
        let rows = [
            iri(
                "test:conversation",
                "rdf:type",
                "foundation:WhatsAppConversation",
            ),
            literal(
                "test:conversation",
                "foundation:whatsappConversationKey",
                "123@lid",
            ),
            literal("test:conversation", "rdfs:label", "Conversa do WhatsApp"),
            iri(
                "test:identity",
                "rdf:type",
                "foundation:WhatsAppContactIdentity",
            ),
            iri(
                "test:identity",
                "foundation:whatsappIdentitySession",
                crate::core_ontology::whatsapp::SESSION_IRI,
            ),
            literal("test:identity", "foundation:whatsappIdentityKey", "123@lid"),
            iri(
                "test:obs-conv",
                "foundation:whatsappNameObservationConversation",
                "test:conversation",
            ),
            literal(
                "test:obs-conv",
                "foundation:whatsappNameObservationSource",
                "conversation_display",
            ),
            literal(
                "test:obs-conv",
                "foundation:whatsappNameObservationValue",
                "Nome da conversa",
            ),
            iri(
                "test:obs-contact",
                "foundation:whatsappNameObservationIdentity",
                "test:identity",
            ),
            literal(
                "test:obs-contact",
                "foundation:whatsappNameObservationSource",
                "contact_full",
            ),
            literal(
                "test:obs-contact",
                "foundation:whatsappNameObservationValue",
                "Nome do contato",
            ),
            Triple::new(
                "test:obs-contact",
                "foundation:whatsappNameObservationTimestamp",
                Object::Integer(100),
            ),
        ];
        assert_test_triples(&mut conn, &rows, "test").unwrap();
        let render = |conn: &crate::owl::Connection| -> serde_json::Value {
            serde_json::from_str(
                &whatsapp_conversation_identities_read(conn, &["test:conversation".into()])
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            render(&conn)["test:conversation"]["label"],
            "Nome do contato"
        );
        let conflict = [
            iri(
                "test:obs-conflict",
                "foundation:whatsappNameObservationIdentity",
                "test:identity",
            ),
            literal(
                "test:obs-conflict",
                "foundation:whatsappNameObservationSource",
                "contact_full",
            ),
            literal(
                "test:obs-conflict",
                "foundation:whatsappNameObservationValue",
                "Outro contato",
            ),
            Triple::new(
                "test:obs-conflict",
                "foundation:whatsappNameObservationTimestamp",
                Object::Integer(100),
            ),
        ];
        assert_test_triples(&mut conn, &conflict, "test").unwrap();
        assert_eq!(render(&conn)["test:conversation"]["state"], "ambiguous");
    }

    #[test]
    fn session_observations_are_filtered_by_exact_source_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = fixture_db(&dir.path().join("identity.sqlite"));
        let mut rows = Vec::new();
        for (id, key, name) in [("one", "111@lid", "Ana"), ("two", "222@lid", "Bia")] {
            let conversation = format!("test:{id}");
            let observation = format!("test:obs-{id}");
            rows.push(iri(
                &conversation,
                "rdf:type",
                "foundation:WhatsAppConversation",
            ));
            rows.push(literal(
                &conversation,
                "foundation:whatsappConversationKey",
                key,
            ));
            rows.push(literal(&conversation, "rdfs:label", "Conversa do WhatsApp"));
            rows.push(iri(
                &observation,
                "foundation:whatsappNameObservationSession",
                crate::core_ontology::whatsapp::SESSION_IRI,
            ));
            rows.push(literal(
                &observation,
                "foundation:whatsappNameObservationSourceKey",
                key,
            ));
            rows.push(literal(
                &observation,
                "foundation:whatsappNameObservationSource",
                "contact_full",
            ));
            rows.push(literal(
                &observation,
                "foundation:whatsappNameObservationValue",
                name,
            ));
            rows.push(Triple::new(
                &observation,
                "foundation:whatsappNameObservationTimestamp",
                Object::Integer(100),
            ));
        }
        assert_test_triples(&mut conn, &rows, "test").unwrap();
        let result: serde_json::Value = serde_json::from_str(
            &whatsapp_conversation_identities_read(&conn, &["test:one".into(), "test:two".into()])
                .unwrap(),
        )
        .unwrap();
        assert_eq!(result["test:one"]["label"], "Ana");
        assert_eq!(result["test:two"]["label"], "Bia");
    }
}

#[tauri::command]
// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129963134
pub async fn whatsapp__get_conversation_identities(
    conversation_iris: Vec<String>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    validate_profile_image_batch(&conversation_iris)?;
    executor
        .read(move |conn| whatsapp_conversation_identities_read(conn, &conversation_iris))
        .await
}

fn received_sender_fallbacks(
    conn: &crate::owl::Connection,
    conversations: &[String],
    read_tx: i64,
) -> Result<std::collections::HashMap<String, (String, String)>, String> {
    let rows = crate::owl::filtered_reference_candidates_as_of(
        conn,
        &crate::owl::FilteredReferenceBatch {
            targets: conversations,
            item_class: "foundation:WhatsAppMessage",
            target_predicate: "foundation:whatsappMessageConversation",
            candidate_predicate: "foundation:whatsappMessageSender",
            filter_predicate: "foundation:whatsappMessageDirectionState",
            filter_value: "received",
            excluded_value: "sent",
            snapshot_tx: read_tx,
        },
    )
    .map_err(|e| e.to_string())?;
    let people: Vec<String> = rows
        .iter()
        .filter(|r| !r.has_more && !r.has_inconclusive_items && r.candidates.len() == 1)
        .map(|r| r.candidates[0].clone())
        .filter(|iri| iri != "foundation:ThisUser")
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let types =
        crate::owl::match_instances_batch_as_of(conn, "foundation:Person", &people, read_tx)
            .map_err(|e| e.to_string())?;
    let facts = crate::owl::bounded_property_values_as_of(
        conn,
        &people,
        &[
            "foundation:whatsappParticipantKey".into(),
            "foundation:name".into(),
            "rdfs:label".into(),
        ],
        read_tx,
    )
    .map_err(|e| e.to_string())?;
    let mut candidates = std::collections::HashMap::new();
    for (person, kind) in people.iter().zip(types) {
        if !kind.matches || kind.has_malformed_type {
            continue;
        }
        let Some(keys) = facts
            .iter()
            .find(|v| v.subject == *person && v.predicate == "foundation:whatsappParticipantKey")
        else {
            continue;
        };
        if keys.has_more {
            continue;
        }
        let mut phones = HashSet::new();
        let mut invalid = false;
        for value in &keys.values {
            if value.object_type != "literal"
                || value.datatype.as_deref() != Some("xsd:string")
                || value.language.is_some()
            {
                invalid = true;
                break;
            }
            let Some(key) = value.value.as_deref() else {
                invalid = true;
                break;
            };
            if key.starts_with("unidentified:") {
                invalid = true;
                break;
            }
            if let Some(phone) = valid_whatsapp_phone(key).filter(|v| !v.starts_with("+0")) {
                phones.insert((phone, key.to_string()));
            }
        }
        if invalid || phones.len() > 1 {
            continue;
        }
        let phone = phones.into_iter().next();
        let name_values = facts
            .iter()
            .find(|v| v.subject == *person && v.predicate == "foundation:name");
        let display = match name_values {
            Some(v) if !v.has_more && v.values.len() == 1 => {
                let item = &v.values[0];
                if item.object_type != "literal"
                    || item.datatype.as_deref() != Some("xsd:string")
                    || item.language.is_some()
                {
                    continue;
                }
                item.value
                    .as_deref()
                    .and_then(usable_identity_name)
                    .map(str::to_string)
            }
            Some(v) if v.values.is_empty() && !v.has_more => {
                let Some(labels) = facts
                    .iter()
                    .find(|v| v.subject == *person && v.predicate == "rdfs:label")
                else {
                    continue;
                };
                if labels.has_more || labels.values.len() > 1 {
                    continue;
                }
                match labels.values.first() {
                    Some(item)
                        if item.object_type == "literal"
                            && item.datatype.as_deref() == Some("xsd:string")
                            && item.language.is_none() =>
                    {
                        item.value
                            .as_deref()
                            .and_then(usable_identity_name)
                            .map(str::to_string)
                    }
                    Some(_) => continue,
                    None => None,
                }
            }
            _ => continue,
        };
        let Some(display) = display.or_else(|| phone.as_ref().map(|(value, _)| value.clone()))
        else {
            continue;
        };
        candidates.insert(person.clone(), (display, phone.map(|(_, key)| key)));
    }
    let phone_keys: Vec<String> = candidates
        .values()
        .filter_map(|(_, key)| key.clone())
        .collect();
    let matches = crate::owl::literal_candidates_as_of(
        conn,
        "foundation:whatsappParticipantKey",
        "xsd:string",
        &phone_keys,
        read_tx,
    )
    .map_err(|e| e.to_string())?;
    let unique: HashSet<(String, String)> = matches
        .into_iter()
        .filter(|row| !row.has_more && !row.has_incompatible_datatype && row.subjects.len() == 1)
        .map(|row| (row.subjects[0].clone(), row.value))
        .collect();
    let mut output = std::collections::HashMap::new();
    for (conversation, row) in conversations.iter().zip(rows) {
        if row.has_more || row.has_inconclusive_items || row.candidates.len() != 1 {
            continue;
        }
        let person = &row.candidates[0];
        if let Some((display, key)) = candidates.get(person) {
            if key
                .as_ref()
                .is_none_or(|key| unique.contains(&(person.clone(), key.clone())))
            {
                output.insert(
                    conversation.clone(),
                    (format!("Remetente: {display}"), person.clone()),
                );
            }
        }
    }
    Ok(output)
}

fn whatsapp_conversation_identities_read(
    conn: &crate::owl::Connection,
    conversation_iris: &[String],
) -> Result<String, String> {
    crate::owl::with_read_snapshot(conn, |conn, read_tx| {
        let properties = [
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappNameObservationIdentity",
                object_property: true,
            },
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappNameObservationConversation",
                object_property: true,
            },
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappNameObservationSession",
                object_property: true,
            },
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappNameObservationSourceKey",
                object_property: false,
            },
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappNameObservationSource",
                object_property: false,
            },
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappNameObservationValue",
                object_property: false,
            },
            crate::owl::IntegrityProperty {
                iri: "foundation:whatsappNameObservationTimestamp",
                object_property: false,
            },
        ];
        let targets = [
            crate::owl::IntegrityTarget {
                predicate: "foundation:whatsappNameObservationIdentity",
                range_class: "foundation:WhatsAppContactIdentity",
                requires_key: false,
            },
            crate::owl::IntegrityTarget {
                predicate: "foundation:whatsappNameObservationConversation",
                range_class: "foundation:WhatsAppConversation",
                requires_key: false,
            },
            crate::owl::IntegrityTarget {
                predicate: "foundation:whatsappNameObservationSession",
                range_class: "foundation:WhatsAppSession",
                requires_key: true,
            },
        ];
        let integrity_uncertain = crate::owl::observation_integrity_as_of(
            conn,
            &crate::owl::ObservationIntegrityQuery {
                observation_class: "foundation:WhatsAppIdentityNameObservation",
                characteristic_properties: &properties,
                targets: &targets,
                key_predicate: "foundation:whatsappNameObservationSourceKey",
                snapshot_tx: read_tx,
            },
        )
        .map_err(|e| e.to_string())?;
        let facts = crate::owl::get_predicates_for_subjects(
            conn,
            &conversation_iris,
            &[
                "rdf:type",
                "rdfs:label",
                "foundation:whatsappConversationKey",
                "foundation:whatsappConversationDisplayName",
                "foundation:whatsappConversationContactIdentity",
            ],
        )
        .map_err(|e| e.to_string())?;
        let mut keys = Vec::new();
        for conversation in conversation_iris {
            keys.extend(literal_set(
                &facts,
                conversation,
                "foundation:whatsappConversationKey",
            ));
        }
        keys.sort();
        keys.dedup();
        let people_matches = crate::owl::literal_candidates_as_of(
            conn,
            "foundation:whatsappParticipantKey",
            "xsd:string",
            &keys,
            read_tx,
        )
        .map_err(|e| e.to_string())?;
        let identity_matches = crate::owl::literal_candidates_as_of(
            conn,
            "foundation:whatsappIdentityKey",
            "xsd:string",
            &keys,
            read_tx,
        )
        .map_err(|e| e.to_string())?;
        let mut identity_iris: HashSet<String> = identity_matches
            .iter()
            .flat_map(|row| row.subjects.iter().cloned())
            .collect();
        for conversation in conversation_iris {
            identity_iris.extend(iri_set(
                &facts,
                conversation,
                "foundation:whatsappConversationContactIdentity",
            ));
        }
        let identities: Vec<String> = identity_iris.into_iter().collect();
        let identity_facts = crate::owl::get_predicates_for_subjects(
            conn,
            &identities,
            &[
                "rdf:type",
                "foundation:whatsappIdentitySession",
                "foundation:whatsappIdentityPerson",
                "foundation:whatsappIdentityKey",
                "foundation:whatsappContactFullName",
                "foundation:whatsappContactFirstName",
                "foundation:whatsappProfilePushName",
            ],
        )
        .map_err(|e| e.to_string())?;
        let mut person_iris: HashSet<String> = people_matches
            .iter()
            .flat_map(|row| row.subjects.iter().cloned())
            .collect();
        for identity in &identities {
            person_iris.extend(iri_set(
                &identity_facts,
                identity,
                "foundation:whatsappIdentityPerson",
            ));
        }
        let persons: Vec<String> = person_iris.into_iter().collect();
        let person_facts = crate::owl::get_predicates_for_subjects(
            conn,
            &persons,
            &[
                "rdf:type",
                "rdfs:label",
                "foundation:name",
                "foundation:whatsappParticipantKey",
            ],
        )
        .map_err(|e| e.to_string())?;
        let mut person_types = Vec::new();
        for chunk in persons.chunks(50) {
            person_types.extend(
                crate::owl::match_instances_batch_as_of(conn, "foundation:Person", chunk, read_tx)
                    .map_err(|e| e.to_string())?,
            );
        }
        let person_type_by_iri: std::collections::HashMap<_, _> =
            persons.iter().zip(person_types).collect();
        let mut results = std::collections::BTreeMap::new();
        'conversation: for conversation in conversation_iris {
            let mut view = WhatsAppConversationIdentityView {
                state: "pending",
                label: None,
                source: None,
                person_iri: None,
                identity_iri: None,
                is_group: None,
                read_tx,
            };
            macro_rules! observation_or_error {
                ($operation:expr) => {
                    match $operation {
                        Ok(value) => value,
                        Err(_) => {
                            view.state = "error";
                            results.insert(conversation.clone(), view);
                            continue 'conversation;
                        }
                    }
                };
            }
            let types = iri_set(&facts, conversation, "rdf:type");
            let labels = literal_set(&facts, conversation, "rdfs:label");
            let conversation_keys =
                literal_set(&facts, conversation, "foundation:whatsappConversationKey");
            let explicit_identity = iri_set(
                &facts,
                conversation,
                "foundation:whatsappConversationContactIdentity",
            );
            if !types.contains("foundation:WhatsAppConversation")
                || labels.len() > 1
                || conversation_keys.len() != 1
                || explicit_identity.len() > 1
            {
                view.state = "ambiguous";
                results.insert(conversation.clone(), view);
                continue;
            }
            let key = unique(&conversation_keys).unwrap_or_default();
            let group = is_whatsapp_group_key(key);
            let individual = key.ends_with("@lid") || key.ends_with("@s.whatsapp.net");
            if !group && !individual {
                results.insert(conversation.clone(), view);
                continue;
            }
            view.is_group = Some(group);
            if let Some(label) = unique(&labels).and_then(usable_identity_name) {
                if label != "Conversa do WhatsApp"
                    && label != "Grupo do WhatsApp"
                    && label != "Grupo sem nome disponível"
                    && label != key
                {
                    view.label = Some(label.to_string());
                    view.source = Some("authored_or_source");
                    view.state = "resolved";
                    results.insert(conversation.clone(), view);
                    continue;
                }
            }
            if integrity_uncertain {
                view.state = "ambiguous";
                results.insert(conversation.clone(), view);
                continue;
            }
            if group {
                match observation_or_error!(observed_group_name(
                    conn,
                    &facts,
                    conversation,
                    read_tx
                )) {
                    Ok(Some((name, source))) => {
                        view.label = Some(name);
                        view.source = Some(source);
                        view.state = "resolved";
                    }
                    Ok(None) => {}
                    Err(()) => view.state = "ambiguous",
                }
                results.insert(conversation.clone(), view);
                continue;
            }
            let identity_row = identity_matches.iter().find(|row| row.value == key);
            let people_row = people_matches.iter().find(|row| row.value == key);
            if identity_row.is_some_and(|row| {
                row.has_more || row.has_incompatible_datatype || row.subjects.len() > 1
            }) || people_row.is_some_and(|row| row.has_more || row.has_incompatible_datatype) {
                view.state = "ambiguous";
                results.insert(conversation.clone(), view);
                continue;
            }
            let mut matched_identities = explicit_identity;
            if let Some(row) = identity_row {
                matched_identities.extend(row.subjects.iter().cloned());
            }
            if matched_identities.len() > 1 {
                view.state = "ambiguous";
                results.insert(conversation.clone(), view);
                continue;
            }
            let mut scoped_person = None;
            if let Some(identity) = unique(&matched_identities) {
                let valid_type = iri_set(&identity_facts, identity, "rdf:type")
                    .contains("foundation:WhatsAppContactIdentity");
                let session = iri_set(
                    &identity_facts,
                    identity,
                    "foundation:whatsappIdentitySession",
                );
                let identity_keys =
                    literal_set(&identity_facts, identity, "foundation:whatsappIdentityKey");
                if !valid_type
                    || !identity_keys.contains(key)
                    || unique(&session) != Some(crate::core_ontology::whatsapp::SESSION_IRI)
                {
                    view.state = "ambiguous";
                    results.insert(conversation.clone(), view);
                    continue;
                }
                view.identity_iri = Some(identity.to_string());
                let linked = iri_set(
                    &identity_facts,
                    identity,
                    "foundation:whatsappIdentityPerson",
                );
                if linked.len() > 1 {
                    view.state = "ambiguous";
                    results.insert(conversation.clone(), view);
                    continue;
                }
                scoped_person = unique(&linked).map(str::to_string);
            }
            let mut matched_people: HashSet<String> = people_row
                .into_iter()
                .flat_map(|row| row.subjects.iter().cloned())
                .collect();
            // A verified session-scoped identity can disambiguate a duplicated
            // participant key only when it explicitly links one of those people.
            if let Some(person) = scoped_person.as_ref() {
                if !matched_people.is_empty() && !matched_people.contains(person) {
                    view.state = "ambiguous";
                    results.insert(conversation.clone(), view);
                    continue;
                }
                matched_people.clear();
                matched_people.insert(person.clone());
            }
            if matched_people.len() > 1 {
                view.state = "ambiguous";
                results.insert(conversation.clone(), view);
                continue;
            }
            if let Some(person) = unique(&matched_people) {
                if !person_type_by_iri
                    .get(&person.to_string())
                    .is_some_and(|kind| kind.matches && !kind.has_malformed_type)
                {
                    view.state = "ambiguous";
                    results.insert(conversation.clone(), view);
                    continue;
                }
                view.person_iri = Some(person.to_string());
            }
            let mut candidates = Vec::new();
            {
                for (property, source) in [
                    ("foundation:whatsappContactFullName", "contact_full"),
                    ("foundation:whatsappContactFirstName", "contact_first"),
                ] {
                    match observation_or_error!(observed_contact_name(
                        conn,
                        view.identity_iri.as_deref(),
                        key,
                        source,
                        read_tx
                    )) {
                        Ok(Some(value)) => {
                            candidates.push((value, source));
                            break;
                        }
                        Ok(None) => {}
                        Err(()) => {
                            view.state = "ambiguous";
                            break;
                        }
                    }
                    if let Some(identity) = view.identity_iri.as_deref() {
                        let values = literal_set(&identity_facts, identity, property);
                        if values.len() > 1 {
                            view.state = "ambiguous";
                            break;
                        }
                        if let Some(value) = unique(&values).and_then(usable_identity_name) {
                            candidates.push((value.to_string(), source));
                            break;
                        }
                    }
                }
            }
            if view.state != "ambiguous" && candidates.is_empty() {
                match observation_or_error!(observed_conversation_name(
                    conn,
                    &facts,
                    conversation,
                    read_tx
                )) {
                    Ok(Some(value)) => candidates.push(value),
                    Ok(None) => {}
                    Err(()) => view.state = "ambiguous",
                }
            }
            if view.state != "ambiguous" && candidates.is_empty() {
                if let Some(person) = view.person_iri.as_deref() {
                    for property in ["foundation:name", "rdfs:label"] {
                        let values = literal_set(&person_facts, person, property);
                        if values.len() > 1 {
                            view.state = "ambiguous";
                            break;
                        }
                        if let Some(value) = unique(&values).and_then(usable_identity_name) {
                            candidates.push((value.to_string(), "person"));
                            break;
                        }
                    }
                }
            }
            if view.state != "ambiguous" && candidates.is_empty() {
                {
                    match observation_or_error!(observed_contact_name(
                        conn,
                        view.identity_iri.as_deref(),
                        key,
                        "push",
                        read_tx
                    )) {
                        Ok(Some(value)) => candidates.push((value, "push")),
                        Ok(None) => {
                            if let Some(identity) = view.identity_iri.as_deref() {
                                let values = literal_set(
                                    &identity_facts,
                                    identity,
                                    "foundation:whatsappProfilePushName",
                                );
                                if values.len() > 1 {
                                    view.state = "ambiguous";
                                } else if let Some(value) =
                                    unique(&values).and_then(usable_identity_name)
                                {
                                    candidates.push((value.to_string(), "push"));
                                }
                            }
                        }
                        Err(()) => view.state = "ambiguous",
                    }
                }
            }
            if view.state != "ambiguous" {
                if let Some((name, source)) = candidates.into_iter().next() {
                    view.label = Some(name);
                    view.source = Some(source);
                    view.state = "resolved";
                } else {
                    let mut phones = HashSet::new();
                    if let Some(phone) = valid_whatsapp_phone(key) {
                        phones.insert(phone);
                    }
                    if let Some(person) = view.person_iri.as_deref() {
                        for key in
                            literal_set(&person_facts, person, "foundation:whatsappParticipantKey")
                        {
                            if let Some(phone) = valid_whatsapp_phone(&key) {
                                phones.insert(phone);
                            }
                        }
                    }
                    if let Some(identity) = view.identity_iri.as_deref() {
                        for key in
                            literal_set(&identity_facts, identity, "foundation:whatsappIdentityKey")
                        {
                            if let Some(phone) = valid_whatsapp_phone(&key) {
                                phones.insert(phone);
                            }
                        }
                    }
                    if phones.len() > 1 {
                        view.state = "ambiguous";
                    } else if let Some(phone) = unique(&phones) {
                        view.label = Some(phone.to_string());
                        view.source = Some("phone");
                        view.state = "resolved";
                    }
                }
            }
            results.insert(conversation.clone(), view);
        }
        let unresolved: Vec<String> = results
            .iter()
            .filter(|(_, view)| view.state == "pending" && view.is_group == Some(false))
            .map(|(iri, _)| iri.clone())
            .collect();
        if !unresolved.is_empty() {
            match received_sender_fallbacks(conn, &unresolved, read_tx) {
                Ok(fallbacks) => {
                    for (conversation, (label, person)) in fallbacks {
                        if let Some(view) = results.get_mut(&conversation) {
                            view.label = Some(label);
                            view.person_iri = Some(person);
                            view.source = Some("received_sender");
                            view.state = "resolved";
                        }
                    }
                }
                Err(_) => {
                    crate::diagnostics::log_backend(
                        "warn",
                        "[WHATSAPP_HUB] sender fallback unavailable; identification remains pending",
                    );
                }
            }
        }
        serde_json::to_string(&results).map_err(|e| e.to_string())
    })
}

fn is_whatsapp_hub_image_path(stored_path: &str) -> Result<String, &'static str> {
    if stored_path.trim().is_empty() {
        return Err("unavailable");
    }
    let resolved = crate::paths::resolve_path(stored_path);
    let is_supported_image = resolved
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        });
    if !is_supported_image {
        return Err("error");
    }
    if !resolved.is_file() {
        return Err("unavailable");
    }
    Ok(resolved.to_string_lossy().into_owned())
}

fn whatsapp_hub_status_images(
    conn: &crate::owl::Connection,
    status_iris: &[String],
) -> Result<std::collections::HashMap<String, String>, String> {
    let attachments = crate::owl::get_predicates_for_subjects(
        conn,
        status_iris,
        &["foundation:whatsappStatusAttachment"],
    )
    .map_err(|error| error.to_string())?;
    let file_iris = attachments
        .iter()
        .filter_map(|(_, _, object)| object.as_iri().map(str::to_owned))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let file_rows = crate::owl::get_predicates_for_subjects(
        conn,
        &file_iris,
        &["rdf:type", "foundation:filePath"],
    )
    .map_err(|error| error.to_string())?;
    let valid_files = file_rows
        .iter()
        .filter_map(|(subject, predicate, object)| {
            (predicate == "rdf:type" && object.as_iri() == Some("foundation:File"))
                .then_some(subject.clone())
        })
        .collect::<HashSet<_>>();
    let mut paths = std::collections::HashMap::new();
    for (subject, predicate, object) in &file_rows {
        if predicate == "foundation:filePath" && valid_files.contains(subject) {
            if let Some(path) = object
                .as_literal()
                .and_then(|p| is_whatsapp_hub_image_path(&p).ok())
            {
                paths.insert(subject.clone(), path);
            }
        }
    }
    let mut images = std::collections::HashMap::new();
    for (status, _, object) in &attachments {
        if let Some(path) = object.as_iri().and_then(|file| paths.get(file)) {
            images.entry(status.clone()).or_insert_with(|| path.clone());
        }
    }
    Ok(images)
}

fn image_result(
    status: &'static str,
    file_path: Option<String>,
    is_group: Option<bool>,
) -> WhatsAppHubProfileImage {
    WhatsAppHubProfileImage {
        status,
        file_path,
        is_group,
    }
}

fn is_whatsapp_group_key(key: &str) -> bool {
    key.ends_with("@g.us")
}

fn canonical_whatsapp_conversation_key(keys: &HashSet<String>) -> Result<&str, &'static str> {
    match keys.len() {
        0 => Err("missing"),
        1 => keys.iter().next().map(String::as_str).ok_or("missing"),
        _ => Err("ambiguous"),
    }
}

fn validate_profile_image_batch(conversation_iris: &[String]) -> Result<(), String> {
    if conversation_iris.len() > WHATSAPP_HUB_PAGE_MAX {
        return Err(format!(
            "A página de fotos aceita no máximo {WHATSAPP_HUB_PAGE_MAX} conversas."
        ));
    }
    if conversation_iris.iter().collect::<HashSet<_>>().len() != conversation_iris.len() {
        return Err("A lista de conversas não pode conter IRIs duplicadas.".into());
    }
    Ok(())
}

fn profile_image_owner(
    conversation_iri: &str,
    conversation_key: &str,
    people_by_key: &std::collections::HashMap<String, HashSet<String>>,
    person_iris: &HashSet<String>,
) -> Option<String> {
    if is_whatsapp_group_key(conversation_key) {
        return Some(conversation_iri.to_string());
    }
    let people = people_by_key.get(conversation_key)?;
    if people.len() != 1 {
        return None;
    }
    people
        .iter()
        .next()
        .filter(|person| person_iris.contains(*person))
        .cloned()
}

/// Returns profile images for one already-loaded Hub page. Every ontology lookup here is
/// batched: conversation facts, exact participant keys, person facts, image links and file paths.
#[tauri::command]
// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129963037
pub async fn whatsapp__get_hub_profile_images(
    conversation_iris: Vec<String>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    validate_profile_image_batch(&conversation_iris)?;
    if conversation_iris.is_empty() {
        return Ok("{}".into());
    }

    let started = Instant::now();
    executor
        .read(move |conn| {
            let mut results = conversation_iris
                .iter()
                .map(|iri| (iri.clone(), image_result("error", None, None)))
                .collect::<std::collections::HashMap<_, _>>();
            let conversation_facts = crate::owl::get_predicates_for_subjects(
                conn,
                &conversation_iris,
                &["rdf:type", "foundation:whatsappConversationKey"],
            )
            .map_err(|error| error.to_string())?;

            let conversation_types = conversation_facts
                .iter()
                .filter_map(|(subject, predicate, object)| {
                    (predicate == "rdf:type").then(|| object.as_iri().map(|class| (subject, class)))?
                })
                .filter_map(|(subject, class)| {
                    (class == "foundation:WhatsAppConversation").then_some(subject.clone())
                })
                .collect::<HashSet<_>>();
            let mut candidate_keys_by_conversation: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for (subject, predicate, object) in &conversation_facts {
                if predicate != "foundation:whatsappConversationKey"
                    || !conversation_types.contains(subject)
                {
                    continue;
                }
                if let Some(key) = object.as_literal() {
                    candidate_keys_by_conversation
                        .entry(subject.clone())
                        .or_default()
                        .insert(key);
                }
            }
            let keys_by_conversation = candidate_keys_by_conversation
                .into_iter()
                .filter_map(|(conversation, keys)| {
                    canonical_whatsapp_conversation_key(&keys)
                        .ok()
                        .map(|key| (conversation, key.to_string()))
                })
                .collect::<std::collections::HashMap<_, _>>();
            for (conversation_iri, key) in &keys_by_conversation {
                results.insert(
                    conversation_iri.clone(),
                    image_result("unavailable", None, Some(is_whatsapp_group_key(key))),
                );
            }
            let contact_keys = keys_by_conversation
                .values()
                .filter(|key| !is_whatsapp_group_key(key))
                .cloned()
                .collect::<Vec<_>>();
            let groups = keys_by_conversation
                .iter()
                .filter_map(|(conversation, key)| {
                    is_whatsapp_group_key(key).then_some(conversation.clone())
                })
                .collect::<Vec<_>>();

            let matching_people = crate::owl::query_by_predicate_literal_values(
                conn,
                "foundation:whatsappParticipantKey",
                &contact_keys,
            )
            .map_err(|error| error.to_string())?
            .triples;
            let mut people_by_key: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for triple in matching_people {
                if let (Some(person_iri), Some(key)) =
                    (Some(triple.subject), triple.object.as_literal())
                {
                    people_by_key
                        .entry(key.to_string())
                        .or_default()
                        .insert(person_iri);
                }
            }

            let person_candidates = people_by_key
                .values()
                .filter(|people| people.len() == 1)
                .flat_map(|people| people.iter().cloned())
                .collect::<Vec<_>>();
            let people_types = crate::owl::get_predicates_for_subjects(
                conn,
                &person_candidates,
                &["rdf:type"],
            )
            .map_err(|error| error.to_string())?;
            let person_iris = person_candidates
                .into_iter()
                .filter(|person| {
                    people_types.iter().any(|(subject, predicate, object)| {
                        subject == person
                            && predicate == "rdf:type"
                            && object.as_iri() == Some("foundation:Person")
                    })
                })
                .collect::<HashSet<_>>();

            let mut image_owners = groups;
            for (conversation_iri, key) in &keys_by_conversation {
                if let Some(owner) = profile_image_owner(conversation_iri, key, &people_by_key, &person_iris) {
                    image_owners.push(owner);
                }
            }
            image_owners.sort();
            image_owners.dedup();

            let image_links = crate::owl::get_predicates_for_subjects(
                conn,
                &image_owners,
                &["foundation:profileImage"],
            )
            .map_err(|error| error.to_string())?;
            let mut file_candidates_by_owner: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for (owner, _, object) in image_links {
                if let Some(file) = object.as_iri() {
                    file_candidates_by_owner
                        .entry(owner)
                        .or_default()
                        .insert(file.to_string());
                }
            }
            let files_by_owner = file_candidates_by_owner
                .into_iter()
                .filter_map(|(owner, files)| {
                    (files.len() == 1)
                        .then(|| files.into_iter().next().map(|file| (owner, file)))
                        .flatten()
                })
                .collect::<std::collections::HashMap<_, _>>();
            let file_iris = files_by_owner.values().cloned().collect::<HashSet<_>>().into_iter().collect::<Vec<_>>();
            let file_types = crate::owl::get_predicates_for_subjects(
                conn,
                &file_iris,
                &["rdf:type"],
            )
            .map_err(|error| error.to_string())?;
            let valid_file_iris = file_types
                .iter()
                .filter_map(|(subject, predicate, object)| {
                    (predicate == "rdf:type" && object.as_iri() == Some("foundation:File"))
                        .then_some(subject.clone())
                })
                .collect::<HashSet<_>>();
            let valid_file_iris = valid_file_iris.into_iter().collect::<Vec<_>>();
            let file_path_rows = crate::owl::get_predicates_for_subjects(
                conn,
                &valid_file_iris,
                &["foundation:filePath"],
            )
            .map_err(|error| error.to_string())?;
            let mut path_candidates_by_file: std::collections::HashMap<String, HashSet<String>> =
                std::collections::HashMap::new();
            for (file, _, object) in file_path_rows {
                if let Some(path) = object.as_literal() {
                    path_candidates_by_file.entry(file).or_default().insert(path);
                }
            }
            let file_paths = path_candidates_by_file
                .into_iter()
                .filter_map(|(file, paths)| {
                    (paths.len() == 1)
                        .then(|| paths.into_iter().next().map(|path| (file, path)))
                        .flatten()
                })
                .collect::<std::collections::HashMap<_, _>>();

            for (conversation_iri, key) in keys_by_conversation {
                let owner = profile_image_owner(&conversation_iri, &key, &people_by_key, &person_iris);
                let Some(owner) = owner else { continue };
                let Some(file_iri) = files_by_owner.get(&owner) else { continue };
                let Some(stored_path) = file_paths.get(file_iri) else { continue };
                match is_whatsapp_hub_image_path(stored_path) {
                    Ok(path) => {
                        results.insert(
                            conversation_iri,
                            image_result("ready", Some(path), Some(is_whatsapp_group_key(&key))),
                        );
                    }
                    Err("error") => {
                        results.insert(
                            conversation_iri,
                            image_result("error", None, Some(is_whatsapp_group_key(&key))),
                        );
                    }
                    Err(_) => {}
                }
            }

            crate::diagnostics::log_backend(
                "info",
                &format!(
                    "[WHATSAPP_HUB] profile_images conversations={} contact_keys={} matched_people={} image_owners={} files={} elapsed_ms={}",
                    results.len(),
                    contact_keys.len(),
                    person_iris.len(),
                    image_owners.len(),
                    file_iris.len(),
                    started.elapsed().as_millis()
                ),
            );
            serde_json::to_string(&results).map_err(|error| error.to_string())
        })
        .await
}

fn whatsapp_hub_snapshot_tx(conn: &crate::owl::Connection) -> Result<i64, String> {
    crate::owl::current_snapshot_tx(conn)
}

#[tauri::command]
// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962904
pub async fn whatsapp__get_hub_snapshot_tx(executor: State<'_, DbExecutor>) -> Result<i64, String> {
    executor
        .current_snapshot_tx()
        .await
        .map_err(|error| error.to_string())
}

pub(crate) fn normalized_phone_from_pn_jid(jid: whatsapp_rust::Jid) -> Option<String> {
    if jid.server != whatsapp_rust::Server::Pn {
        return None;
    }
    let user = jid.user.as_str();
    if !(7..=15).contains(&user.len())
        || user.starts_with('0')
        || !user.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(format!("+{user}"))
}

fn phone_number_availability(authenticated: bool, phone_number: Option<&str>) -> &'static str {
    if !authenticated {
        "unauthenticated"
    } else if phone_number.is_some() {
        "available"
    } else {
        "unavailable"
    }
}

fn related_literal(item: &crate::owl::RelatedCollectionItem, key: &str) -> Option<String> {
    match item.fields.get(key) {
        Some(crate::owl::RelatedCollectionValue::Literal { value, .. }) => Some(value.clone()),
        _ => None,
    }
}

fn whatsapp_hub_relation_page(
    conn: &crate::owl::Connection,
    relation: &str,
    class_iri: &str,
    order_predicate: &str,
    snapshot_tx: i64,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    fields: &[crate::owl::RelatedCollectionField],
) -> Result<crate::owl::RelatedCollectionPage, String> {
    let page_size = limit.unwrap_or(20).clamp(1, WHATSAPP_HUB_PAGE_MAX);
    let cursors = after
        .map(|cursor| crate::owl::RelatedCollectionCursor {
            parent_iri: crate::core_ontology::whatsapp::SESSION_IRI.to_string(),
            sort_value: cursor.sort_value,
            related_entity_iri: cursor.subject,
        })
        .into_iter()
        .collect::<Vec<_>>();
    crate::owl::get_related_collection_pages(
        conn,
        &[crate::core_ontology::whatsapp::SESSION_IRI.to_string()],
        relation,
        "incoming",
        class_iri,
        order_predicate,
        "desc",
        &cursors,
        fields,
        page_size,
        snapshot_tx,
    )?
    .into_iter()
    .next()
    .ok_or_else(|| "WhatsApp Hub query returned no parent page".to_string())
}

fn whatsapp_hub_next_projected_cursor(
    page: &crate::owl::RelatedCollectionPage,
) -> Option<WhatsAppHubCursor> {
    page.next_cursor.as_ref().map(|cursor| WhatsAppHubCursor {
        sort_value: cursor.sort_value.clone(),
        subject: cursor.related_entity_iri.clone(),
    })
}

// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962904
fn whatsapp_hub_conversations_basic_read(
    conn: &crate::owl::Connection,
    snapshot_tx: i64,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
) -> Result<String, String> {
    let started = Instant::now();
    let page = whatsapp_hub_relation_page(
        conn,
        "foundation:whatsappConversationSession",
        "foundation:WhatsAppConversation",
        "foundation:whatsappConversationLastActivity",
        snapshot_tx,
        after,
        limit,
        &[
            crate::owl::RelatedCollectionField {
                key: "label".into(),
                predicate: "rdfs:label".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
            crate::owl::RelatedCollectionField {
                key: "coverage".into(),
                predicate: "foundation:whatsappHistoryCoverageState".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
        ],
    )?;
    let response = WhatsAppHubPage {
        items: page
            .items
            .iter()
            .map(|item| WhatsAppHubConversation {
                iri: item.related_entity_iri.clone(),
                label: related_literal(item, "label")
                    .unwrap_or_else(|| "Conversa do WhatsApp".into()),
                imported_message_count: None,
                last_activity_at: Some(item.sort_value.clone()),
                history_coverage_state: related_literal(item, "coverage"),
                latest_message: None,
            })
            .collect(),
        next_cursor: whatsapp_hub_next_projected_cursor(&page),
        has_more: page.has_more,
        total_count: page.total_count,
        snapshot_tx,
    };
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] conversations_basic snapshot_tx={} rows={} elapsed_ms={}",
            snapshot_tx,
            response.items.len(),
            started.elapsed().as_millis()
        ),
    );
    serde_json::to_string(&response).map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962904
pub async fn whatsapp__get_hub_conversations_basic(
    snapshot_tx: Option<i64>,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, current_tx| {
                whatsapp_hub_conversations_basic_read(
                    conn,
                    snapshot_tx.unwrap_or(current_tx),
                    after,
                    limit,
                )
            })
        })
        .await
}

// @story foundation:UserStory_1796654908738
// @ac foundation:AcceptanceCriterion_1797438162685
pub(crate) fn whatsapp_hub_conversations_page_read(
    conn: &crate::owl::Connection,
    snapshot_tx: Option<i64>,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    request_id_for_read: &str,
) -> Result<String, String> {
    let snapshot_tx = match snapshot_tx {
        Some(snapshot_tx) => snapshot_tx,
        None => whatsapp_hub_snapshot_tx(conn)?,
    };
    let conversation_projection_started = Instant::now();
    let session_page = whatsapp_hub_relation_page(
        conn,
        "foundation:whatsappConversationSession",
        "foundation:WhatsAppConversation",
        "foundation:whatsappConversationLastActivity",
        snapshot_tx,
        after,
        limit,
        &[
            crate::owl::RelatedCollectionField {
                key: "label".into(),
                predicate: "rdfs:label".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
            crate::owl::RelatedCollectionField {
                key: "coverage".into(),
                predicate: "foundation:whatsappHistoryCoverageState".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
        ],
    )?;
    let conversation_projection_ms = conversation_projection_started.elapsed().as_millis();
    let conversation_assembly_started = Instant::now();
    let conversation_iris = session_page
        .items
        .iter()
        .map(|item| item.related_entity_iri.clone())
        .collect::<Vec<_>>();
    let conversation_assembly_ms = conversation_assembly_started.elapsed().as_millis();

    let latest_messages_projection_started = Instant::now();
    let message_pages = if conversation_iris.is_empty() {
        Vec::new()
    } else {
        crate::owl::get_current_incoming_top_one(
            conn,
            &conversation_iris,
            "foundation:whatsappMessageConversation",
            "foundation:WhatsAppMessage",
            "foundation:whatsappMessageTimestamp",
            &[
                crate::owl::RelatedProjectionField {
                    key: "content".into(),
                    predicate: "foundation:whatsappMessageContent".into(),
                },
                crate::owl::RelatedProjectionField {
                    key: "timestamp".into(),
                    predicate: "foundation:whatsappMessageTimestamp".into(),
                },
            ],
            snapshot_tx,
        )?
    };
    let latest_messages_projection_ms = latest_messages_projection_started.elapsed().as_millis();
    let latest_messages_assembly_started = Instant::now();
    let latest_message_iris = message_pages
        .iter()
        .map(|item| item.related_entity_iri.clone())
        .collect::<Vec<_>>();
    let mention_targets_by_message = match crate::core_ontology::whatsapp_mentions::message_targets_as_of(
        conn,
        &latest_message_iris,
        snapshot_tx,
    ) {
        Ok(targets) => targets,
        Err(_) => {
            crate::diagnostics::log_backend("warn", "[WHATSAPP_MENTIONS] preview projection unavailable");
            HashMap::new()
        }
    };
    let latest_messages_assembly_ms = latest_messages_assembly_started.elapsed().as_millis();

    let senders_projection_started = Instant::now();
    let mut sender_parents = latest_message_iris.clone();
    sender_parents.sort();
    sender_parents.dedup();
    let sender_rows = if sender_parents.is_empty() {
        Vec::new()
    } else {
        crate::owl::get_related_projection_page(
            conn,
            &sender_parents,
            "foundation:whatsappMessageSender",
            "outgoing",
            "foundation:Person",
            "rdfs:label",
            "asc",
            &[crate::owl::RelatedProjectionField {
                key: "label".into(),
                predicate: "rdfs:label".into(),
            }],
            1,
            snapshot_tx,
        )?
    };
    let senders_projection_ms = senders_projection_started.elapsed().as_millis();
    let senders_assembly_started = Instant::now();
    let items = session_page
        .items
        .iter()
        .map(|conversation| {
            let latest = message_pages
                .iter()
                .find(|page| page.parent_iri == conversation.related_entity_iri);
            let sender_label = latest
                .and_then(|message| {
                    sender_rows
                        .iter()
                        .find(|row| row.parent_iri == message.related_entity_iri)
                })
                .and_then(|row| row.fields.get("label"))
                .map(|value| value.value.clone())
                .unwrap_or_else(|| "Remetente desconhecido".into());
            let latest_message = latest.map(|message| {
                let preview = message
                    .fields
                    .get("content")
                    .map(|value| value.value.clone())
                    .unwrap_or_else(|| "Mídia ou mensagem sem texto".into());
                let mention_targets = mention_targets_by_message
                    .get(&message.related_entity_iri)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let preview = crate::core_ontology::whatsapp_mentions::format_whatsapp_mention_text(
                    &preview,
                    mention_targets,
                );
                WhatsAppHubMessagePreview {
                    sender_label,
                    preview: preview.chars().take(140).collect(),
                    timestamp: message
                        .fields
                        .get("timestamp")
                        .map(|value| value.value.clone()),
                }
            });
            WhatsAppHubConversation {
                iri: conversation.related_entity_iri.clone(),
                label: related_literal(conversation, "label")
                    .unwrap_or_else(|| "Conversa do WhatsApp".into()),
                imported_message_count: None,
                last_activity_at: latest.and_then(|message| {
                    message
                        .fields
                        .get("timestamp")
                        .map(|value| value.value.clone())
                }),
                history_coverage_state: related_literal(conversation, "coverage"),
                latest_message,
            }
        })
        .collect::<Vec<_>>();
    let senders_assembly_ms = senders_assembly_started.elapsed().as_millis();
    let response = WhatsAppHubPage {
        next_cursor: whatsapp_hub_next_projected_cursor(&session_page),
        items,
        has_more: session_page.has_more,
        total_count: session_page.total_count,
        snapshot_tx,
    };
    let serialization_started = Instant::now();
    let serialized = serde_json::to_string(&response).map_err(|error| error.to_string())?;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] conversations request_id={} snapshot_tx={} conversation_projection_ms={} conversation_assembly_ms={} latest_messages_projection_ms={} latest_messages_assembly_ms={} senders_projection_ms={} senders_assembly_ms={} serialization_ms={} conversation_rows={} latest_message_rows={} sender_rows={} result_bytes={}",
            request_id_for_read,
            snapshot_tx,
            conversation_projection_ms,
            conversation_assembly_ms,
            latest_messages_projection_ms,
            latest_messages_assembly_ms,
            senders_projection_ms,
            senders_assembly_ms,
            serialization_started.elapsed().as_millis(),
            response.items.len(),
            latest_message_iris.len(),
            sender_rows.len(),
            serialized.len()
        ),
    );
    Ok(serialized)
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1796183479866
// @ac foundation:AcceptanceCriterion_1796129962904
pub async fn whatsapp__get_hub_conversations_page(
    snapshot_tx: Option<i64>,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    executor: State<'_, DbExecutor>,
    service: State<'_, WhatsAppService>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let read_key = snapshot_tx.map(|snapshot_tx| HubConversationReadKey {
        snapshot_tx,
        after: after.clone(),
        limit,
    });
    let read = || {
        executor.read(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, current_tx| {
                whatsapp_hub_conversations_page_read(
                    conn,
                    Some(snapshot_tx.unwrap_or(current_tx)),
                    after,
                    limit,
                    &request_id_for_read,
                )
            })
        })
    };
    let (result, shared) = if let Some(key) = read_key {
        let (pending, shared) = service.hub_conversation_reads.share(key)?;
        (pending.get_or_init(read).await.clone(), shared)
    } else {
        (read().await, false)
    };
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] conversations request_id={} total_command_ms={} shared={shared}",
            request_id,
            command_started.elapsed().as_millis()
        ),
    );
    result
}

fn whatsapp_hub_statuses_page_read(
    conn: &crate::owl::Connection,
    snapshot_tx: i64,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    request_id_for_read: &str,
) -> Result<String, String> {
    let query_started = Instant::now();
    let status_projection_started = Instant::now();
    let status_page = whatsapp_hub_relation_page(
        conn,
        "foundation:whatsappStatusSession",
        "foundation:WhatsAppStatus",
        "foundation:whatsappStatusPublishedAt",
        snapshot_tx,
        after,
        limit,
        &[
            crate::owl::RelatedCollectionField {
                key: "label".into(),
                predicate: "rdfs:label".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
            crate::owl::RelatedCollectionField {
                key: "publishedAt".into(),
                predicate: "foundation:whatsappStatusPublishedAt".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
            crate::owl::RelatedCollectionField {
                key: "content".into(),
                predicate: "foundation:whatsappStatusContent".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            },
        ],
    )?;
    let status_projection_ms = status_projection_started.elapsed().as_millis();
    let status_iris = status_page
        .items
        .iter()
        .map(|item| item.related_entity_iri.clone())
        .collect::<Vec<_>>();
    let authors_projection_started = Instant::now();
    let authors = if status_iris.is_empty() {
        Vec::new()
    } else {
        crate::owl::get_related_collection_pages(
            conn,
            &status_iris,
            "foundation:whatsappStatusAuthor",
            "outgoing",
            "foundation:Person",
            "rdfs:label",
            "asc",
            &[],
            &[crate::owl::RelatedCollectionField {
                key: "label".into(),
                predicate: "rdfs:label".into(),
                kind: crate::owl::RelatedCollectionFieldKind::Literal,
            }],
            1,
            snapshot_tx,
        )?
    };
    let authors_projection_ms = authors_projection_started.elapsed().as_millis();
    // Attachments may arrive after the frozen status page while media retries run.
    // Read these as live enrichment, independently of snapshot membership and ordering.
    let images_projection_started = Instant::now();
    let images = whatsapp_hub_status_images(conn, &status_iris)?;
    let images_projection_ms = images_projection_started.elapsed().as_millis();
    let query_ms = query_started.elapsed().as_millis();
    let assembly_started = Instant::now();
    let items = status_page
        .items
        .iter()
        .map(|status| {
            let author_label = authors
                .iter()
                .find(|page| page.parent_iri == status.related_entity_iri)
                .and_then(|page| page.items.first())
                .and_then(|person| related_literal(person, "label"));
            WhatsAppHubStatus {
                iri: status.related_entity_iri.clone(),
                label: related_literal(status, "label")
                    .unwrap_or_else(|| "Status do WhatsApp".into()),
                published_at: related_literal(status, "publishedAt"),
                author_label,
                content: related_literal(status, "content"),
                image_path: images.get(&status.related_entity_iri).cloned(),
            }
        })
        .collect::<Vec<_>>();
    let assembly_ms = assembly_started.elapsed().as_millis();
    let response = WhatsAppHubPage {
        next_cursor: whatsapp_hub_next_projected_cursor(&status_page),
        items,
        has_more: status_page.has_more,
        total_count: status_page.total_count,
        snapshot_tx,
    };
    let serialization_started = Instant::now();
    let serialized = serde_json::to_string(&response).map_err(|error| error.to_string())?;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] statuses request_id={} snapshot_tx={} grouped_query_ms={} status_projection_ms={} authors_projection_ms={} images_projection_ms={} assembly_ms={} serialization_ms={} status_rows={} result_bytes={}",
            request_id_for_read,
            snapshot_tx,
            query_ms,
            status_projection_ms,
            authors_projection_ms,
            images_projection_ms,
            assembly_ms,
            serialization_started.elapsed().as_millis(),
            response.items.len(),
            serialized.len()
        ),
    );
    Ok(serialized)
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn whatsapp__get_hub_statuses_page(
    snapshot_tx: Option<i64>,
    after: Option<WhatsAppHubCursor>,
    limit: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let result = executor
        .read(move |conn| {
            let snapshot_tx = match snapshot_tx {
                Some(snapshot_tx) => snapshot_tx,
                None => whatsapp_hub_snapshot_tx(conn)?,
            };
            whatsapp_hub_statuses_page_read(conn, snapshot_tx, after, limit, &request_id_for_read)
        })
        .await;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] statuses request_id={} total_command_ms={}",
            request_id,
            command_started.elapsed().as_millis()
        ),
    );
    result
}

#[derive(Serialize)]
struct WhatsAppHubFirstPages {
    conversations: Result<String, String>,
    statuses: Result<String, String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppHubSnapshotRead {
    #[serde(flatten)]
    snapshot: WhatsAppHubSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_pages: Option<WhatsAppHubFirstPages>,
}

#[tauri::command]
pub async fn whatsapp__get_hub_snapshot(
    first_pages_limit: Option<usize>,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let page_request_id = request_id.clone();
    let command_started = Instant::now();
    let read_started = Instant::now();
    service.refresh_history_rate();
    let service_snapshot = service.snapshot();
    let connected_client = service.connected_client();
    let authenticated = connected_client.is_some();
    let phone_number = connected_client
        .and_then(|client| client.pn())
        .and_then(normalized_phone_from_pn_jid);
    let phone_number_availability =
        phone_number_availability(authenticated, phone_number.as_deref());
    let (snapshot, timings) = executor
        .read(move |conn| {
            let closure_started = Instant::now();
            let executor_wait_us = read_started.elapsed().as_micros();

            let snapshot_started = Instant::now();
            crate::owl::with_read_snapshot(conn, |conn, snapshot_tx| {
                let snapshot_query_us = snapshot_started.elapsed().as_micros();
                let phase_started = Instant::now();
                let import_scope_iri = crate::whatsapp_store::current_whatsapp_import_scope(conn)?;
                let read_calculated_count = |property: &str| -> Result<Option<usize>, String> {
                    let Some(scope) = import_scope_iri.as_deref() else { return Ok(None); };
                    crate::owl::get_literal_property_as_of(conn, scope, property, snapshot_tx)
                        .map_err(|error| error.to_string())?
                        .map(|value| value.parse::<usize>().map_err(|error| format!("Calculated count {property} is invalid: {error}")))
                        .transpose()
                };
                let imported_message_count = read_calculated_count("foundation:whatsappImportScopeImportedMessageCount")?;
                let pending_message_count = read_calculated_count("foundation:whatsappImportScopePendingMessageCount")?;
                let calculated_count_query_us = phase_started.elapsed().as_micros();

                let phase_started = Instant::now();
                let oldest_imported_message_at = crate::owl::get_literal_property_as_of(
                    conn,
                    crate::core_ontology::whatsapp::SESSION_IRI,
                    "foundation:whatsappOldestImportedMessageAt",
                    snapshot_tx,
                )?;
                let oldest_imported_query_us = phase_started.elapsed().as_micros();

                let phase_started = Instant::now();
                let ingestion_paused_result =
                    crate::core_ontology::whatsapp::whatsapp_ingestion_paused(conn);
                let ingestion_paused_query_us = phase_started.elapsed().as_micros();
                let ingestion_paused = ingestion_paused_result.map_err(|error| error.to_string())?;

                let assembly_started = Instant::now();
                let snapshot = WhatsAppHubSnapshot {
                    snapshot_tx,
                    session_iri: crate::core_ontology::whatsapp::SESSION_IRI,
                    connection_state: service_snapshot.state,
                    phone_number,
                    phone_number_availability,
                    import_state: service_snapshot.history_sync.state,
                    import_phase: service_snapshot.history_sync.phase,
                    import_scope_iri,
                    imported_message_count,
                    oldest_imported_message_at,
                    pending_message_count,
                    active_conversation_label: service_snapshot.history_sync.active_conversation_label,
                    active_conversation_discovered_count: service_snapshot
                        .history_sync
                        .active_conversation_discovered_count,
                    media_failures: service_snapshot.history_sync.media_failures,
                    ingestion_paused,
                };
                let assembly_us = assembly_started.elapsed().as_micros();
                let first_pages = first_pages_limit
                    .filter(|_| {
                        snapshot.connection_state == "connected"
                            && crate::owl::current_relationship_projections_ready(conn)
                    })
                    .map(|limit| WhatsAppHubFirstPages {
                        conversations: whatsapp_hub_conversations_page_read(
                            conn, Some(snapshot_tx), None, Some(limit), &page_request_id,
                        ),
                        statuses: whatsapp_hub_statuses_page_read(
                            conn, snapshot_tx, None, Some(limit), &page_request_id,
                        ),
                    });
                let closure_us = closure_started.elapsed().as_micros();
                Ok((
                    WhatsAppHubSnapshotRead { snapshot, first_pages },
                    WhatsAppHubSnapshotTimings {
                        executor_wait_us,
                        calculated_count_query_us,
                        snapshot_query_us,
                        oldest_imported_query_us,
                        ingestion_paused_query_us,
                        assembly_us,
                        closure_us,
                    },
                ))
            })
        })
        .await
        .map_err(|error| {
            crate::diagnostics::log_backend("warn", &format!("[WHATSAPP_HUB] snapshot request_id={} outcome=error total_command_us={} detail={error}", request_id_for_read, command_started.elapsed().as_micros()));
            error
        })?;
    let serialization_started = Instant::now();
    let serialized = serde_json::to_string(&snapshot).map_err(|error| error.to_string())?;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] snapshot request_id={} snapshot_tx={} executor_wait_us={} calculated_count_query_us={} snapshot_query_us={} oldest_imported_query_us={} ingestion_paused_query_us={} assembly_us={} closure_us={} serialization_us={} result_bytes={} total_command_us={}",
            request_id_for_read,
            snapshot.snapshot.snapshot_tx,
            timings.executor_wait_us,
            timings.calculated_count_query_us,
            timings.snapshot_query_us,
            timings.oldest_imported_query_us,
            timings.ingestion_paused_query_us,
            timings.assembly_us,
            timings.closure_us,
            serialization_started.elapsed().as_micros(),
            serialized.len(),
            command_started.elapsed().as_micros()
        ),
    );
    Ok(serialized)
}

#[derive(Debug, Clone, Copy)]
struct WhatsAppHubSnapshotTimings {
    executor_wait_us: u128,
    calculated_count_query_us: u128,
    snapshot_query_us: u128,
    oldest_imported_query_us: u128,
    ingestion_paused_query_us: u128,
    assembly_us: u128,
    closure_us: u128,
}

#[tauri::command]
pub async fn whatsapp__set_ingestion_paused(
    paused: bool,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            crate::core_ontology::whatsapp::set_whatsapp_ingestion_paused(conn, paused)?;
            Ok("updated".to_string())
        })
        .await?;
    Ok(())
}
use whatsapp_rust::download::DownloadParams;
use whatsapp_rust::prelude::{Bot, MessageBuilderExt};
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::wacore::types::events::Event;
use whatsapp_rust::waproto::protobuf::Message as _;
use whatsapp_rust::{Jid, MediaRetryResult, MediaReuploadError, MediaReuploadRequest, PictureType};

const HISTORY_PERSIST_BATCH_SIZE: usize = 50;
fn record_bootstrap_anchor(
    anchors: &mut std::collections::BTreeMap<String, (WhatsAppRecoveryCheckpoint, bool)>,
    key: &str,
    timestamp_ms: i64,
    message_id: &str,
    from_me: bool,
) {
    if timestamp_ms <= 0 || message_id.is_empty() {
        return;
    }
    let candidate = || WhatsAppRecoveryCheckpoint {
        message_id: message_id.into(),
        timestamp_ms,
        from_me,
        state: WhatsAppRecoveryCheckpointState::BootstrapPending,
    };
    let entry = anchors
        .entry(key.into())
        .or_insert_with(|| (candidate(), false));
    if timestamp_ms < entry.0.timestamp_ms {
        *entry = (candidate(), false);
    } else if timestamp_ms == entry.0.timestamp_ms
        && (message_id != entry.0.message_id || from_me != entry.0.from_me)
    {
        entry.1 = true;
    }
}
type HistoryPageBatch = (
    IncomingWhatsAppConversation,
    Vec<IncomingWhatsAppMessage>,
    Vec<IncomingWhatsAppStatus>,
);

async fn fetch_history_with_reservation(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    conversation_key: &str,
    jid: &Jid,
    message_id: &str,
    from_me: bool,
    timestamp_ms: i64,
    count: i32,
) -> Result<String, String> {
    if client.history_processing_paused() {
        return Err("A recuperação do histórico do WhatsApp está pausada.".into());
    }
    let checkpoint =
        crate::whatsapp_store::load_recovery_checkpoint(executor, conversation_key.to_string())
            .await?
            .ok_or_else(|| "History checkpoint is unverified".to_string())?;
    if checkpoint.message_id != message_id
        || checkpoint.timestamp_ms != timestamp_ms
        || checkpoint.from_me != from_me
    {
        return Err("Requested anchor differs from the durable checkpoint".into());
    }
    reserve_and_send_history(
        executor,
        conversation_key,
        checkpoint,
        || client.generate_message_id().to_string(),
        |request_id| async move {
            let request_id = whatsapp_rust::MessageId::new(&request_id)
                .map_err(|_| "History request identifier is invalid")?;
            client
                .fetch_message_history_with_id(
                    jid,
                    message_id,
                    from_me,
                    timestamp_ms,
                    count,
                    &request_id,
                )
                .await
                .map_err(|_| {
                    "History request delivery is uncertain; durable reservation retained"
                        .to_string()
                })
        },
    )
    .await
}

pub(crate) async fn reserve_and_send_history<G, S, F>(
    executor: &DbExecutor,
    conversation_key: &str,
    checkpoint: WhatsAppRecoveryCheckpoint,
    mut generate: G,
    send: S,
) -> Result<String, String>
where
    G: FnMut() -> String,
    S: FnOnce(String) -> F,
    F: std::future::Future<Output = Result<(), String>>,
{
    let request_id =
        admit_history_request(executor, conversation_key, checkpoint, &mut generate, false).await?;
    send(request_id.clone()).await?;
    Ok(request_id)
}

async fn admit_history_request<G: FnMut() -> String>(
    executor: &DbExecutor,
    conversation_key: &str,
    checkpoint: WhatsAppRecoveryCheckpoint,
    generate: &mut G,
    scheduled: bool,
) -> Result<String, String> {
    let anchor = crate::whatsapp_store::stable_iri(
        "HistoryAnchorLog",
        &format!(
            "{}:{}:{}",
            checkpoint.message_id, checkpoint.timestamp_ms, checkpoint.from_me
        ),
    );
    if let Some((request_iri, request_id)) = crate::whatsapp_store::prepared_history_request(
        executor,
        conversation_key.to_string(),
        checkpoint.clone(),
    )
    .await?
    {
        if scheduled {
            crate::whatsapp_store::mark_history_request_sending_scheduled(
                executor,
                request_iri.clone(),
                request_id.clone(),
                checkpoint.clone(),
            )
            .await?;
        } else {
            crate::whatsapp_store::mark_history_request_sending(
                executor,
                request_iri.clone(),
                request_id.clone(),
            )
            .await?;
        }
        if !cfg!(test) {
            crate::commands::log_backend(
                "info",
                &format!(
                    "[whatsapp] history_initial_send phase=admitted request={} anchor={}",
                    request_iri, anchor
                ),
            );
        }
        return Ok(request_id);
    }
    for _ in 0..8 {
        let request_id = generate();
        let request_iri = match crate::whatsapp_store::prepare_history_request(
            executor,
            conversation_key.to_string(),
            request_id.clone(),
            checkpoint.clone(),
        )
        .await
        {
            Ok(iri) => iri,
            Err(error) if error == crate::whatsapp_store::HISTORY_REQUEST_ID_COLLISION => continue,
            Err(error) => return Err(error),
        };
        if scheduled {
            crate::whatsapp_store::mark_history_request_sending_scheduled(
                executor,
                request_iri.clone(),
                request_id.clone(),
                checkpoint.clone(),
            )
            .await?;
        } else {
            crate::whatsapp_store::mark_history_request_sending(
                executor,
                request_iri.clone(),
                request_id.clone(),
            )
            .await?;
        }
        if !cfg!(test) {
            crate::commands::log_backend(
                "info",
                &format!(
                    "[whatsapp] history_initial_send phase=admitted request={} anchor={}",
                    request_iri, anchor
                ),
            );
        }
        return Ok(request_id);
    }
    Err("Could not generate a unique history request identifier".into())
}

#[cfg(test)]
pub(crate) async fn reserve_and_send_history_retry<S, F>(
    executor: &DbExecutor,
    conversation_key: &str,
    checkpoint: WhatsAppRecoveryCheckpoint,
    attempt_iri: String,
    id: String,
    send: S,
) -> Result<String, String>
where
    S: FnOnce(String) -> F,
    F: std::future::Future<Output = Result<(), String>>,
{
    crate::whatsapp_store::mark_history_retry_sending(
        executor,
        conversation_key.to_string(),
        checkpoint,
        attempt_iri.clone(),
        id.clone(),
    )
    .await?;
    send(id.clone()).await?;
    Ok(id)
}
enum HistoryReceiverStep<T> {
    Delivery(T),
    Closed,
    Stopped,
}

async fn next_history_delivery<T, E>(
    receive: impl std::future::Future<Output = Result<T, E>>,
    finished: &mut tokio::sync::watch::Receiver<bool>,
) -> HistoryReceiverStep<T> {
    if *finished.borrow() {
        return HistoryReceiverStep::Stopped;
    }
    tokio::select! {
        biased;
        _ = finished.changed() => HistoryReceiverStep::Stopped,
        result = receive => match result { Ok(delivery) => HistoryReceiverStep::Delivery(delivery), Err(_) => HistoryReceiverStep::Closed },
    }
}

async fn process_while_history_bot_active(
    processing: impl std::future::Future<Output = ()>,
    finished: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    if *finished.borrow() {
        return false;
    }
    tokio::select! {
        biased;
        _ = finished.changed() => false,
        _ = processing => true,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HistoryPageParseStats {
    wire_structural_valid: Option<bool>,
    wire_validation_us: Option<u128>,
    source_path_overflow: bool,
    envelopes: usize,
    missing_envelope: usize,
    missing_content_stub: usize,
    missing_content_other: usize,
    ignored_revocations: usize,
    unclassified_payloads: usize,
    missing_key: usize,
    missing_id: usize,
    empty_id: usize,
    duplicate_identity: usize,
    decoded_messages: usize,
    decoded_controls: usize,
    decoded_statuses: usize,
    skipped_conversations: usize,
    missing_content_shapes: std::collections::BTreeMap<u16, usize>,
    missing_content_shapes_overflow: usize,
    missing_content_stub_types: std::collections::BTreeMap<i32, usize>,
    missing_content_stub_types_overflow: usize,
    end_types: std::collections::BTreeMap<i32, usize>,
    end_type_absent: usize,
}

impl HistoryPageParseStats {
    fn has_unclassified(&self) -> bool {
        self.source_path_overflow
            || self.missing_envelope
                + self.missing_content_stub
                + self.missing_content_other
                + self.ignored_revocations
                + self.unclassified_payloads
                + self.missing_key
                + self.missing_id
                + self.empty_id
                + self.duplicate_identity
                + self.skipped_conversations
                > 0
    }
}

pub(crate) fn history_page_authorized(stats: &HistoryPageParseStats, candidate: bool) -> bool {
    candidate && !stats.has_unclassified() && stats.wire_structural_valid == Some(true)
}

fn history_sync_type_from_wire(raw: &[u8]) -> Option<i32> {
    let limits = crate::whatsapp_wire_validator::Limits {
        max_bytes: 64 * 1024 * 1024,
        max_depth: 64,
        max_fields: 1_000_000,
    };
    crate::whatsapp_wire_validator::validate_history_sync_zlib(raw, raw.len(), limits).ok()?;
    let fields = crate::whatsapp_wire_validator::extract_history_occurrences(
        raw,
        raw.len(),
        limits,
        &[&[1]],
        1,
    )
    .ok()?;
    let occurrence = fields.occurrences().first()?;
    if fields.occurrences().len() != 1
        || occurrence.wire_type() != 0
        || occurrence.local_anomaly()
        || occurrence.ancestor_anomaly()
    {
        return None;
    }
    match fields.payload(0)? {
        [value @ 0..=6] => Some(i32::from(*value)),
        _ => None,
    }
}

fn history_page_metadata_from_wire(
    raw: &[u8],
) -> Option<crate::whatsapp_store::HistoryPageWireMetadata> {
    let limits = crate::whatsapp_wire_validator::Limits {
        max_bytes: 64 * 1024 * 1024,
        max_depth: 64,
        max_fields: 1_000_000,
    };
    crate::whatsapp_wire_validator::validate_history_sync_zlib(raw, raw.len(), limits).ok()?;
    let fields = crate::whatsapp_wire_validator::extract_history_occurrences(
        raw,
        raw.len(),
        limits,
        &[&[5], &[6]],
        2,
    )
    .ok()?;
    let mut result = crate::whatsapp_store::HistoryPageWireMetadata {
        chunk_order: None,
        progress: None,
    };
    for (index, occurrence) in fields.occurrences().iter().enumerate() {
        if occurrence.wire_type() != 0
            || occurrence.local_anomaly()
            || occurrence.ancestor_anomaly()
        {
            return None;
        }
        let bytes = fields.payload(index)?;
        let mut value = 0u64;
        let mut finished = false;
        for (offset, byte) in bytes.iter().copied().enumerate() {
            if offset >= 10 || (offset == 9 && byte > 1) {
                return None;
            }
            value |= u64::from(byte & 0x7f) << (offset * 7);
            if byte & 0x80 == 0 {
                if offset + 1 != bytes.len() {
                    return None;
                }
                finished = true;
                break;
            }
        }
        let value = i64::from(u32::try_from(value).ok()?);
        if !finished {
            return None;
        }
        match occurrence.path().first()?.tag {
            5 if result.chunk_order.replace(value).is_none() => {}
            6 if result.progress.replace(value).is_none() => {}
            _ => return None,
        }
    }
    Some(result)
}

struct HistoryTextCoveragePolicy(
    std::collections::BTreeMap<String, crate::whatsapp_wire_validator::SemanticDisposition>,
);

fn history_occurrence_path(occurrence: &crate::whatsapp_wire_validator::RawOccurrence) -> String {
    occurrence
        .path()
        .iter()
        .map(|segment| format!("/{}:{}", segment.tag, segment.ordinal))
        .collect()
}

impl crate::whatsapp_wire_validator::SemanticPolicy for HistoryTextCoveragePolicy {
    fn allows(
        &self,
        occurrence: &crate::whatsapp_wire_validator::RawOccurrence,
        disposition: crate::whatsapp_wire_validator::SemanticDisposition,
    ) -> bool {
        self.0.get(&history_occurrence_path(occurrence)) == Some(&disposition)
    }
}

pub(crate) async fn history_text_coverage_candidate(
    executor: &DbExecutor,
    raw: bytes::Bytes,
    proof: crate::whatsapp_store::HistoryRawProof,
    sync_type: i32,
    metadata: crate::whatsapp_store::HistoryPageWireMetadata,
    source_paths: Arc<Mutex<std::collections::BTreeMap<(String, String), Vec<String>>>>,
    secret_config: Option<whatsapp_rust::cache_config::CacheConfig>,
) -> Result<bool, String> {
    use crate::whatsapp_wire_validator::{self as wire, SemanticDisposition as D};
    let raw_for_extract = raw.clone();
    let extracted = tauri::async_runtime::spawn_blocking(move || {
        if history_sync_type_from_wire(&raw_for_extract) != Some(sync_type)
            || history_page_metadata_from_wire(&raw_for_extract) != Some(metadata)
        {
            return Ok(None);
        }
        let limits = wire::Limits {
            max_bytes: 64 * 1024 * 1024,
            max_depth: 64,
            max_fields: 1_000_000,
        };
        let session = crate::core_ontology::whatsapp::SESSION_IRI;
        let all = wire::extract_all_history_occurrences(
            &raw_for_extract,
            raw_for_extract.len(),
            limits,
            100_000,
            session,
        )
        .map_err(|_| "History coverage inventory inconclusive".to_string())?;
        let selected = wire::extract_history_occurrences_bound(
            &raw_for_extract,
            raw_for_extract.len(),
            limits,
            wire::HISTORY_TEXT_WANTED,
            100_000,
            session,
        )
        .map_err(|_| "History text extraction inconclusive".to_string())?;
        let has_secret = all.occurrences().iter().any(|occurrence| {
            occurrence
                .path()
                .iter()
                .map(|segment| segment.tag)
                .eq([2, 2, 1, 2, 35, 3])
        });
        let secrets = if has_secret {
            wire::extract_history_occurrences_bound(
                &raw_for_extract,
                raw_for_extract.len(),
                limits,
                wire::HISTORY_SECRET_WANTED,
                100_000,
                session,
            )
            .map_err(|_| "History secret extraction inconclusive".to_string())?
            .verified_received_secrets()
        } else {
            Vec::new()
        };
        Ok::<_, String>(Some((all, selected.verified_received_texts(), secrets)))
    })
    .await
    .map_err(|_| "History coverage extraction failed".to_string())??;
    let Some((all, texts, secrets)) = extracted else {
        return Ok(false);
    };
    if texts.is_empty() || texts.len() > 50 {
        return Ok(false);
    }
    let baseline_texts = texts.clone();
    let paths = source_paths
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    if paths.len() != texts.len() || paths.values().any(|values| values.len() != 1) {
        return Ok(false);
    }
    let source_set: std::collections::BTreeSet<String> = paths.into_values().flatten().collect();
    let mut proven_envelopes = std::collections::BTreeSet::new();
    let mut allowed = std::collections::BTreeMap::new();
    allowed.insert("/1:1".to_string(), D::Persisted);
    let Some(tx) =
        crate::whatsapp_store::attest_history_page_metadata(executor, proof.clone(), metadata)
            .await?
    else {
        return Ok(false);
    };
    if tx < 0 {
        return Ok(false);
    }
    if metadata.chunk_order.is_some() {
        allowed.insert("/5:1".to_string(), D::Persisted);
    }
    if metadata.progress.is_some() {
        allowed.insert("/6:1".to_string(), D::Persisted);
    }
    let digest = crate::files::sha256_hex(&raw);
    let mut proven_secret_envelopes = std::collections::BTreeSet::new();
    let mut proven_secret_paths = Vec::new();
    if !secrets.is_empty() {
        let Some(config) = secret_config else {
            return Ok(false);
        };
        for secret in secrets {
            let source_path = secret.identity().canonical_path();
            let Some(source_envelope) = source_path.strip_suffix("/2:1/35:1/3:1") else {
                return Ok(false);
            };
            if !source_set.contains(source_envelope)
                || !proven_secret_envelopes.insert(source_envelope.to_string())
            {
                return Ok(false);
            }
            let Some(committed) = crate::whatsapp_store::persist_verified_history_secret(
                executor,
                secret,
                proof.clone(),
                config.clone(),
            )
            .await?
            else {
                return Ok(false);
            };
            if committed.snapshot_tx < 0
                || !committed
                    .identity
                    .verify_source(crate::core_ontology::whatsapp::SESSION_IRI, &digest)
            {
                return Ok(false);
            }
            let path = committed.identity.canonical_path();
            let Some(envelope) = path.strip_suffix("/2:1/35:1/3:1") else {
                return Ok(false);
            };
            if envelope != source_envelope {
                return Ok(false);
            }
            proven_secret_paths.push((envelope.to_string(), path));
        }
    }
    for text in texts {
        let Some(committed) = crate::whatsapp_store::attest_persisted_history_text(
            executor,
            text,
            proof.clone(),
            sync_type,
        )
        .await?
        else {
            return Ok(false);
        };
        if committed.session() != crate::core_ontology::whatsapp::SESSION_IRI
            || committed.raw_record() != proof.record
            || committed.digest() != digest
            || committed.version() != "v1"
            || committed.snapshot_tx() < 0
        {
            return Ok(false);
        }
        let Some(envelope) = committed.occurrence_path().strip_suffix("/2:1/1:1") else {
            return Ok(false);
        };
        if !source_set.contains(envelope) || !proven_envelopes.insert(envelope.to_string()) {
            return Ok(false);
        }
        let segments: Vec<_> = envelope
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        if segments.len() != 3
            || !segments[0].starts_with("2:")
            || !segments[1].starts_with("2:")
            || segments[2] != "1:1"
        {
            return Ok(false);
        }
        let conversation = format!("/{}", segments[0]);
        let history_message = format!("{conversation}/{}", segments[1]);
        for path in [
            conversation.clone(),
            history_message.clone(),
            envelope.to_string(),
            format!("{envelope}/1:1"),
            format!("{envelope}/2:1"),
        ] {
            allowed.insert(path, D::Structural);
        }
        for path in [
            format!("{conversation}/1:1"),
            format!("{envelope}/1:1/1:1"),
            format!("{envelope}/1:1/2:1"),
            format!("{envelope}/1:1/3:1"),
            format!("{envelope}/1:1/4:1"),
            format!("{envelope}/3:1"),
            format!("{envelope}/2:1/1:1"),
        ] {
            allowed.insert(path, D::Persisted);
        }
    }
    if source_set != proven_envelopes {
        return Ok(false);
    }
    if !proven_secret_envelopes.is_subset(&proven_envelopes) {
        return Ok(false);
    }
    for (envelope, path) in proven_secret_paths {
        allowed.insert(format!("{envelope}/2:1/35:1"), D::Structural);
        allowed.insert(path, D::Persisted);
    }
    let policy = HistoryTextCoveragePolicy(allowed);
    let mut claims = Vec::with_capacity(all.occurrences().len());
    for (index, occurrence) in all.occurrences().iter().enumerate() {
        let Some(disposition) = policy.0.get(&history_occurrence_path(occurrence)).copied() else {
            return Ok(false);
        };
        claims.push(
            all.claim_after_commit(index, disposition)
                .ok_or("History coverage claim unavailable")?,
        );
    }
    if all.verify_coverage(&claims, &policy).is_err() {
        return Ok(false);
    }
    let last = baseline_texts
        .last()
        .ok_or("History provenance has no occurrences")?
        .identity()
        .canonical_path();
    let start = match crate::whatsapp_store::history_provenance_checkpoint(executor, proof.clone())
        .await?
    {
        None => 0,
        Some((state, cursor)) => {
            let index = baseline_texts
                .iter()
                .position(|text| text.identity().canonical_path() == cursor)
                .ok_or("History provenance cursor is not in page")?;
            if state == "complete" && cursor != last {
                return Err("History provenance completion cursor invalid".into());
            }
            index + 1
        }
    };
    for text in baseline_texts.into_iter().skip(start) {
        if crate::whatsapp_store::persist_verified_history_text_baseline(
            executor,
            text,
            proof.clone(),
            sync_type,
        )
        .await?
        .is_none()
        {
            return Ok(false);
        }
    }
    crate::whatsapp_store::complete_history_provenance(executor, proof, last).await?;
    Ok(true)
}

fn history_event_key(
    key: &whatsapp_rust::waproto::whatsapp::MessageKey,
) -> crate::whatsapp_store::HistoryEventKey {
    crate::whatsapp_store::HistoryEventKey {
        remote_jid: key.remote_jid.clone(),
        from_me: key.from_me,
        id: key.id.clone(),
        participant: key.participant.clone(),
    }
}

fn history_raw_occurrence_identity(
    session: &str,
    kind: &str,
    key: Option<&whatsapp_rust::waproto::whatsapp::MessageKey>,
    payload: &[u8],
    page_digest: &str,
    occurrence_path: &str,
) -> String {
    let keyed = key.and_then(|key| {
        let chat = key
            .remote_jid
            .as_deref()
            .filter(|value| !value.is_empty())?;
        let id = key.id.as_deref().filter(|value| !value.is_empty())?;
        let from_me = key.from_me?;
        let participant = key.participant.as_deref().filter(|value| !value.is_empty());
        if chat.ends_with("@g.us") && participant.is_none() {
            return None;
        }
        Some((chat, id, from_me, participant))
    });
    let payload_digest = crate::files::sha256_hex(payload);
    let input = match keyed {
        Some((chat, id, from_me, participant)) => serde_json::json!([
            "whatsapp-raw-v1",
            session,
            kind,
            chat,
            id,
            from_me,
            participant,
            payload_digest
        ]),
        None => serde_json::json!([
            "whatsapp-raw-occurrence-v1",
            session,
            kind,
            page_digest,
            occurrence_path,
            payload_digest
        ]),
    };
    crate::files::sha256_hex(input.to_string().as_bytes())
}

fn history_raw_occurrences(
    raw: &[u8],
    account: &str,
) -> Result<
    (
        Vec<(
            String,
            String,
            String,
            bool,
            crate::whatsapp_store::RawHistoryHeader,
        )>,
        bool,
    ),
    String,
> {
    use whatsapp_rust::waproto::protobuf::Message;
    let limits = crate::whatsapp_wire_validator::Limits {
        max_bytes: 64 * 1024 * 1024,
        max_depth: 64,
        max_fields: 1_000_000,
    };
    let extracted = crate::whatsapp_wire_validator::extract_history_occurrences(
        raw,
        raw.len(),
        limits,
        &[&[2, 2, 1], &[3]],
        100_000,
    )
    .map_err(|_| "History raw occurrence scan failed".to_string())?;
    let digest = crate::files::sha256_hex(raw);
    let mut output = Vec::with_capacity(extracted.occurrences().len());
    for (index, occurrence) in extracted.occurrences().iter().enumerate() {
        let payload = extracted
            .payload(index)
            .ok_or("History raw occurrence unavailable")?;
        let path = occurrence
            .path()
            .iter()
            .map(|segment| format!("/{}:{}", segment.tag, segment.ordinal))
            .collect::<String>();
        let decoded =
            whatsapp_rust::waproto::whatsapp::WebMessageInfo::decode_from_slice(payload).ok();
        let key =
            if account.is_empty() || occurrence.local_anomaly() || occurrence.ancestor_anomaly() {
                None
            } else {
                decoded.as_ref().and_then(|value| value.key.as_option())
            };
        let kind = if path.starts_with("/3:") {
            "status"
        } else {
            "message"
        };
        let complete = key.is_some_and(|key| {
            key.remote_jid.as_deref().is_some_and(|s| !s.is_empty())
                && key.id.as_deref().is_some_and(|s| !s.is_empty())
                && key.from_me.is_some()
                && (!key
                    .remote_jid
                    .as_deref()
                    .is_some_and(|chat| chat.ends_with("@g.us"))
                    || key.participant.as_deref().is_some_and(|s| !s.is_empty()))
        });
        let header = if let Some(key) = key {
            crate::whatsapp_store::RawHistoryHeader {
                chat_key: key.remote_jid.clone().filter(|value| !value.is_empty()),
                message_id: key.id.clone().filter(|value| !value.is_empty()),
                from_me: key.from_me,
                timestamp_ms: decoded
                    .as_ref()
                    .and_then(|value| value.message_timestamp)
                    .and_then(|value| i64::try_from(value).ok())
                    .and_then(|value| value.checked_mul(1000)),
                participant: key.participant.clone().filter(|value| !value.is_empty()),
                ..crate::whatsapp_store::RawHistoryHeader::default()
            }
        } else {
            crate::whatsapp_store::RawHistoryHeader::default()
        };
        output.push((
            history_raw_occurrence_identity(account, kind, key, payload, &digest, &path),
            path,
            kind.to_string(),
            complete,
            header,
        ));
    }
    output.sort_by(|left, right| {
        match (left.4.timestamp_ms, right.4.timestamp_ms) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.1.cmp(&right.1))
        .then_with(|| left.0.cmp(&right.0))
    });
    Ok((output, !extracted.inconclusive()))
}

type RawOccurrence = (
    String,
    String,
    String,
    bool,
    crate::whatsapp_store::RawHistoryHeader,
);

struct PersistedRawWindow {
    manifest: Vec<(String, String)>,
    anchors: std::collections::BTreeMap<String, (i64, String, String, bool)>,
    created: usize,
    duplicates: usize,
}

/// Admit at most 100 independent P2 writes at once. The executor still commits
/// each RAW occurrence separately, so a failed occurrence never rolls back
/// already committed neighbors and P0 can run between queued writes.
async fn persist_raw_history_window(
    executor: &DbExecutor,
    proof: crate::whatsapp_store::HistoryRawProof,
    occurrences: Vec<RawOccurrence>,
    scope: String,
) -> Result<PersistedRawWindow, String> {
    let started = std::time::Instant::now();
    let jobs = occurrences.into_iter().enumerate().map(
        |(index, (identity, path, kind, proven, header))| {
            let event_anchor = if proven && header.from_me.is_some() && kind == "message" {
                header
                    .chat_key
                    .clone()
                    .zip(header.message_id.clone())
                    .zip(header.timestamp_ms.filter(|value| *value > 0))
            } else {
                None
            };
            let proof = proof.clone();
            let scope = scope.clone();
            async move {
                let result = crate::whatsapp_store::persist_history_raw_occurrence_detailed(
                    executor,
                    proof,
                    identity,
                    path.clone(),
                    kind,
                    proven,
                    header,
                    scope,
                )
                .await;
                (index, path, event_anchor, result)
            }
        },
    );
    let mut results = futures_util::stream::iter(jobs)
        .buffer_unordered(100)
        .collect::<Vec<_>>()
        .await;
    results.sort_by_key(|(index, _, _, _)| *index);
    let mut window = PersistedRawWindow {
        manifest: Vec::with_capacity(results.len()),
        anchors: std::collections::BTreeMap::new(),
        created: 0,
        duplicates: 0,
    };
    let mut failures = 0usize;
    for (_, path, anchor, result) in results {
        match result {
            Ok((event, created)) => {
                if created {
                    window.created += 1;
                } else {
                    window.duplicates += 1;
                }
                window.manifest.push((path, event.clone()));
                if let Some(((chat, id), timestamp)) = anchor {
                    match window.anchors.get_mut(&chat) {
                        None => {
                            window.anchors.insert(chat, (timestamp, id, event, false));
                        }
                        Some(current) if timestamp < current.0 => {
                            *current = (timestamp, id, event, false)
                        }
                        Some(current) if timestamp == current.0 && id != current.1 => {
                            current.3 = true
                        }
                        _ => {}
                    }
                }
            }
            Err(_) => failures += 1,
        }
    }
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let total = window.created + window.duplicates + failures;
    let unique_per_minute = if elapsed_ms > 0.0 {
        window.created as f64 * 60_000.0 / elapsed_ms
    } else {
        0.0
    };
    crate::commands::log_backend(
        "info",
        &format!(
            "[whatsapp] RAW write window attempted={total} created={} duplicate={} failed={failures} elapsed_ms={elapsed_ms:.1} unique_events_per_min={unique_per_minute:.2}",
            window.created, window.duplicates,
        ),
    );
    if failures != 0 {
        crate::commands::log_backend(
            "error",
            &format!(
                "[whatsapp] RAW write window incomplete failed={failures}; durable successes retained"
            ),
        );
        return Err("RAW occurrence window incomplete".into());
    }
    Ok(window)
}

fn history_events_from_wire(
    raw: &[u8],
    raw_record: &str,
) -> Result<Vec<crate::whatsapp_store::HistoryEventObservation>, String> {
    use crate::whatsapp_store::{
        HistoryCallParticipant, HistoryEventData, HistoryEventObservation,
    };
    use whatsapp_rust::waproto::whatsapp as wa;
    let wanted: &[&[u32]] = &[&[2, 2, 1], &[3]];
    let limits = crate::whatsapp_wire_validator::Limits {
        max_bytes: 64 * 1024 * 1024,
        max_depth: 64,
        max_fields: 1_000_000,
    };
    let extracted = crate::whatsapp_wire_validator::extract_history_occurrences(
        raw,
        raw.len(),
        limits,
        wanted,
        10_000,
    )
    .map_err(|_| "History event wire extraction failed".to_string())?;
    let mut events = Vec::new();
    for (index, occurrence) in extracted.occurrences().iter().enumerate() {
        if occurrence.local_anomaly() || occurrence.ancestor_anomaly() {
            continue;
        }
        let bytes = extracted
            .payload(index)
            .ok_or("History event wire occurrence unavailable")?;
        let info = wa::WebMessageInfo::decode_from_slice(bytes)
            .map_err(|_| "History event envelope decode failed")?;
        let envelope_key = info.key.as_option().map(history_event_key);
        if envelope_key.is_none() {
            continue;
        }
        let path = occurrence
            .path()
            .iter()
            .map(|segment| format!("/{}:{}", segment.tag, segment.ordinal))
            .collect::<String>();
        let mut append = |suffix: String, data: HistoryEventData| -> Result<(), String> {
            if events.len() >= 10_000 {
                return Err("History event occurrence limit reached".into());
            }
            events.push(HistoryEventObservation {
                raw_record: raw_record.to_string(),
                occurrence_path: format!("{path}{suffix}"),
                version: "v1".into(),
                envelope_key: envelope_key.clone(),
                data,
            });
            Ok(())
        };
        for (index, reaction) in info.reactions.iter().enumerate() {
            append(
                format!("/41:{}", index + 1),
                HistoryEventData::Reaction {
                    key: reaction.key.as_option().map(history_event_key),
                    text: reaction.text.clone(),
                    grouping_key: reaction.grouping_key.clone(),
                    timestamp_ms: reaction.sender_timestamp_ms,
                    unread: reaction.unread,
                },
            )?;
        }
        for (index, receipt) in info.user_receipt.iter().enumerate() {
            append(
                format!("/40:{}", index + 1),
                HistoryEventData::Receipt {
                    user_jid: receipt.user_jid.clone(),
                    timestamp: receipt.receipt_timestamp,
                    read_timestamp: receipt.read_timestamp,
                    played_timestamp: receipt.played_timestamp,
                    pending_devices: receipt.pending_device_jid.clone(),
                    delivered_devices: receipt.delivered_device_jid.clone(),
                },
            )?;
        }
        if let Some(message) = info.message.as_option() {
            if let Some(reaction) = message.reaction_message.as_option() {
                append(
                    "/2:1/46:1".into(),
                    HistoryEventData::Reaction {
                        key: reaction.key.as_option().map(history_event_key),
                        text: reaction.text.clone(),
                        grouping_key: reaction.grouping_key.clone(),
                        timestamp_ms: reaction.sender_timestamp_ms,
                        unread: None,
                    },
                )?;
            }
            if let Some(call) = message.call_log_messsage.as_option() {
                append(
                    "/2:1/69:1".into(),
                    HistoryEventData::Call {
                        is_video: call.is_video,
                        outcome: call.call_outcome.map(|value| value as i32),
                        duration_seconds: call.duration_secs,
                        call_type: call.call_type.map(|value| value as i32),
                        participants: call
                            .participants
                            .iter()
                            .map(|participant| HistoryCallParticipant {
                                jid: participant.jid.clone(),
                                outcome: participant.call_outcome.map(|value| value as i32),
                            })
                            .collect(),
                    },
                )?;
            }
        }
    }
    Ok(events)
}

async fn persist_history_events_from_wire(
    executor: &DbExecutor,
    raw: bytes::Bytes,
    proof: crate::whatsapp_store::HistoryRawProof,
) -> Result<usize, String> {
    let raw_record = proof.record.clone();
    let events =
        tauri::async_runtime::spawn_blocking(move || history_events_from_wire(&raw, &raw_record))
            .await
            .map_err(|_| "History event extraction task failed")??;
    let mut persisted = 0usize;
    for event in events {
        crate::whatsapp_store::persist_history_event_observation(executor, event, proof.clone())
            .await?;
        persisted += 1;
    }
    Ok(persisted)
}

fn record_missing_content_shape(
    stats: &mut HistoryPageParseStats,
    info: &whatsapp_rust::waproto::whatsapp::WebMessageInfo,
) {
    let key = info.key.as_option();
    let present = [
        key.is_some(),
        key.and_then(|value| value.id.as_ref()).is_some(),
        key.and_then(|value| value.from_me).is_some(),
        info.message_timestamp.is_some(),
        info.status.is_some(),
        info.payment_info.as_option().is_some() || info.quoted_payment_info.as_option().is_some(),
        info.photo_change.as_option().is_some(),
        !info.reactions.is_empty(),
        !info.poll_updates.is_empty() || info.poll_additional_metadata.as_option().is_some(),
        info.keep_in_chat.as_option().is_some(),
        info.pin_in_chat.as_option().is_some(),
        info.target_message_id.as_option().is_some(),
        !info.message_add_ons.is_empty(),
        info.message
            .as_option()
            .and_then(|message| message.protocol_message.as_option())
            .is_some(),
    ];
    let mask = present
        .into_iter()
        .enumerate()
        .fold(0u16, |mask, (bit, present)| {
            mask | (u16::from(present) << bit)
        });
    if stats.missing_content_shapes.contains_key(&mask) || stats.missing_content_shapes.len() < 64 {
        *stats.missing_content_shapes.entry(mask).or_default() += 1;
    } else {
        stats.missing_content_shapes_overflow += 1;
    }
    if let Some(stub) = info.message_stub_type {
        let stub = stub as i32;
        if stats.missing_content_stub_types.contains_key(&stub)
            || stats.missing_content_stub_types.len() < 64
        {
            *stats.missing_content_stub_types.entry(stub).or_default() += 1;
        } else {
            stats.missing_content_stub_types_overflow += 1;
        }
    }
}

#[derive(Clone)]
pub(crate) struct HistoryPageTelemetry {
    trace: String,
    pub(crate) parse: Arc<Mutex<HistoryPageParseStats>>,
    pub(crate) source_paths: Arc<Mutex<std::collections::BTreeMap<(String, String), Vec<String>>>>,
    secret_config: Option<whatsapp_rust::cache_config::CacheConfig>,
    raw_account: Option<String>,
}

impl Default for HistoryPageTelemetry {
    fn default() -> Self {
        Self {
            trace: Uuid::new_v4().to_string(),
            parse: Arc::new(Mutex::new(HistoryPageParseStats::default())),
            source_paths: Arc::new(Mutex::new(std::collections::BTreeMap::new())),
            secret_config: None,
            raw_account: None,
        }
    }
}

#[cfg(test)]
impl HistoryPageTelemetry {
    pub(crate) fn with_secret_config(
        mut self,
        config: whatsapp_rust::cache_config::CacheConfig,
    ) -> Self {
        self.secret_config = Some(config);
        self
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct HistoryPageAccounting {
    new_commits_known: usize,
    existing_or_updated: usize,
    failed_batches: usize,
    unknown_commits_in_failed_batches: bool,
    reconciliation_increase: usize,
}

impl HistoryPageAccounting {
    fn record_success(&mut self, confirmed: usize, persisted: usize) {
        self.new_commits_known = self.new_commits_known.saturating_add(persisted);
        self.existing_or_updated = self
            .existing_or_updated
            .saturating_add(confirmed.saturating_sub(persisted));
    }

    fn record_failure(&mut self) {
        self.failed_batches = self.failed_batches.saturating_add(1);
        self.unknown_commits_in_failed_batches = true;
    }

    fn reconcile(&mut self, previous: usize, persisted: usize) -> usize {
        let reconciled = previous.max(persisted);
        self.reconciliation_increase = reconciled.saturating_sub(previous);
        reconciled
    }
}

fn history_observation_line(
    token: &str,
    sync_type: i32,
    chunk_order: Option<u32>,
    progress: Option<u32>,
    stats: &HistoryPageParseStats,
    messages: usize,
    accounting: &HistoryPageAccounting,
    persistence: &str,
    settlement: &str,
    correlation: &str,
    correlation_lookup_us: Option<u128>,
) -> String {
    format!(
        "[whatsapp] history_page_observation token={} sync_type={} chunk_order={:?} progress={:?} wire_structural_valid={:?} wire_validation_us={:?} end_types={:?} end_type_absent={} envelopes={} messages={} new_commits={} existing={} persistence={} settlement={} correlation={} correlation_lookup_us={:?}",
        token,
        sync_type,
        chunk_order,
        progress,
        stats.wire_structural_valid,
        stats.wire_validation_us,
        stats.end_types,
        stats.end_type_absent,
        stats.envelopes,
        messages,
        accounting.new_commits_known,
        accounting.existing_or_updated,
        persistence,
        settlement,
        correlation,
        correlation_lookup_us
    )
}

pub(crate) fn defer_history_coverage(
    conversation: &mut IncomingWhatsAppConversation,
    deferred: &Mutex<std::collections::BTreeMap<String, IncomingWhatsAppConversation>>,
) -> Result<(), String> {
    if let Some(end_type) = conversation.history_end_type.take() {
        let mut guard = deferred.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = guard.get(&conversation.key) {
            if previous.history_end_type != Some(end_type) {
                return Err("Conflicting history coverage signals in one page".into());
            }
        } else {
            let mut pending = conversation.clone();
            pending.history_end_type = Some(end_type);
            guard.insert(conversation.key.clone(), pending);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn process_history_page<P, F, FF, B, A, AF, R, RF>(
    payload: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
    telemetry: HistoryPageTelemetry,
    process: P,
    finalize: F,
    before_ack: B,
    acknowledge: A,
    reject: R,
) -> Result<bool, String>
where
    P: AsyncFnOnce(tokio::sync::mpsc::Receiver<HistoryPageBatch>) -> Option<String>,
    F: FnOnce() -> FF,
    FF: std::future::Future<Output = Result<(), String>>,
    B: FnOnce(),
    A: FnOnce() -> AF,
    AF: std::future::Future<Output = Result<(), String>>,
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = Result<(), String>>,
{
    process_history_page_with_failure(
        payload,
        telemetry,
        process,
        finalize,
        before_ack,
        acknowledge,
        reject,
        || async {},
    )
    .await
}

pub(crate) async fn process_history_page_with_failure<P, F, FF, B, A, AF, R, RF, S, SF>(
    payload: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
    telemetry: HistoryPageTelemetry,
    process: P,
    finalize: F,
    before_ack: B,
    acknowledge: A,
    reject: R,
    stage_failure: S,
) -> Result<bool, String>
where
    P: AsyncFnOnce(tokio::sync::mpsc::Receiver<HistoryPageBatch>) -> Option<String>,
    F: FnOnce() -> FF,
    FF: std::future::Future<Output = Result<(), String>>,
    B: FnOnce(),
    A: FnOnce() -> AF,
    AF: std::future::Future<Output = Result<(), String>>,
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = Result<(), String>>,
    S: FnOnce() -> SF,
    SF: std::future::Future<Output = ()>,
{
    let (sender, receiver) = tokio::sync::mpsc::channel(8);
    let trace = telemetry.trace.clone();
    let parse_task = tauri::async_runtime::spawn_blocking(move || {
        stream_history(
            payload,
            sender,
            telemetry.parse,
            telemetry.source_paths,
            trace,
        )
    });
    let persist_error = process(receiver).await;
    let parse_result = parse_task.await;
    let source_persisted = if persist_error.is_none() && matches!(parse_result, Ok(Ok(()))) {
        match finalize().await {
            Ok(()) => true,
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] history coverage persistence failed: {error}"),
                );
                false
            }
        }
    } else {
        false
    };
    if source_persisted {
        before_ack();
    } else {
        stage_failure().await;
    }
    settle_history_page(source_persisted, acknowledge, reject).await
}

async fn stage_history_delivery(
    executor: &DbExecutor,
    raw: bytes::Bytes,
    directory: Option<std::path::PathBuf>,
) -> Result<crate::whatsapp_store::HistoryRawProof, String> {
    #[cfg(test)]
    if let Some(directory) = directory {
        return crate::whatsapp_store::stage_unclassified_history_in_directory(
            executor, raw, directory,
        )
        .await;
    }
    #[cfg(not(test))]
    if directory.is_some() {
        return Err("History staging directory override unavailable".into());
    }
    crate::whatsapp_store::stage_unclassified_history(executor, raw).await
}

async fn process_official_history_page_staged_at<P, F, FF, B>(
    page: OfficialHistoryPage,
    telemetry: HistoryPageTelemetry,
    executor: DbExecutor,
    process: P,
    finalize: F,
    before_ack: B,
) -> Result<bool, String>
where
    P: AsyncFnOnce(tokio::sync::mpsc::Receiver<HistoryPageBatch>) -> Option<String>,
    F: FnOnce(bool) -> FF,
    FF: std::future::Future<Output = Result<(), String>>,
    B: FnOnce(),
{
    let payload = page.payload.clone();
    let raw = payload.compressed_bytes().clone();
    let notification_job = payload.peer_data_request_session_id().map(str::to_string);
    let requested = payload.peer_data_request_session_id().is_some();
    let mut account_proven = false;
    // Preserve the original wire bytes before any semantic work begins.
    // Until durable replay and event indexing exist, the existing ACK gate
    // remains in place; a stored page alone does not prove per-event coverage.
    let mut proof = match stage_history_delivery(&executor, raw.clone(), None).await {
        Ok(proof) => proof,
        Err(_) => {
            crate::commands::log_backend(
                "error",
                "[whatsapp] history raw staging failed; page remains unconfirmed",
            );
            return Ok(false);
        }
    };
    if let Some(account) = telemetry
        .raw_account
        .as_deref()
        .filter(|account| !account.is_empty())
    {
        let scope = crate::whatsapp_store::ensure_whatsapp_import_scope(&executor, account).await?;
        account_proven = scope == page.capture.scope
            && crate::whatsapp_store::validate_official_raw_capture_pending(
                &executor,
                page.capture.event.clone(),
                scope.clone(),
                page.capture.kind.clone(),
                page.capture.identity.clone(),
                page.capture.proof.clone(),
            )
            .await
            .is_ok();
        if account_proven {
            proof = match crate::whatsapp_store::scope_raw_history_page(
                &executor,
                proof.clone(),
                scope.clone(),
            )
            .await
            {
                Ok(proof) => proof,
                Err(_) => {
                    return Ok(false);
                }
            };
            if crate::whatsapp_store::begin_raw_history_page(&executor, proof.clone())
                .await
                .is_err()
            {
                return Ok(false);
            }
            let event_raw = raw.clone();
            let account = account.to_string();
            let occurrences = tauri::async_runtime::spawn_blocking(move || {
                history_raw_occurrences(&event_raw, &account)
            })
            .await;
            let (complete_inventory, window) = match occurrences {
                Ok(Ok((occurrences, conclusive))) => {
                    let window = match persist_raw_history_window(
                        &executor,
                        proof.clone(),
                        occurrences,
                        scope.clone(),
                    )
                    .await
                    {
                        Ok(window) => window,
                        Err(_) => {
                            return Ok(false);
                        }
                    };
                    (conclusive, window)
                }
                _ => {
                    return Ok(false);
                }
            };
            // Keep successful per-event commits even when another event in the
            // window failed; the page is ACKed only as a whole.
            if !complete_inventory
                || crate::whatsapp_store::complete_raw_history_page(
                    &executor,
                    proof.clone(),
                    window.manifest,
                )
                .await
                .is_err()
            {
                return Ok(false);
            }
            for (chat, (_, _, event, ambiguous)) in window.anchors {
                if ambiguous {
                    continue;
                }
                if crate::whatsapp_raw_recovery::upsert_anchor(
                    &executor,
                    crate::core_ontology::whatsapp::SESSION_IRI.to_string(),
                    scope.clone(),
                    chat,
                    event,
                )
                .await
                .is_err()
                {
                    return Ok(false);
                }
            }
            #[cfg(any())]
            if requested {
                if let Some(job) = notification_job.clone() {
                    if crate::whatsapp_raw_recovery::record_correlated_delivery(
                        &executor,
                        scope,
                        job,
                        proof.clone(),
                    )
                    .await
                    .is_err()
                    {
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] history RAW response correlation remains inconclusive",
                        );
                    }
                }
            }
        }
    } else if !cfg!(test) {
        return Ok(false);
    }
    let finalizing_raw = raw.clone();
    let finalizing_executor = executor.clone();
    let finalizing_paths = telemetry.source_paths.clone();
    let finalizing_secret_config = telemetry.secret_config.clone();
    let staged = Arc::new(Mutex::new(Some(proof.clone())));
    let finalizing_staged = staged.clone();
    process_history_page_with_failure(payload, telemetry, process, || async move {
        *finalizing_staged.lock().unwrap_or_else(|e| e.into_inner()) = Some(proof.clone());
        let type_raw = finalizing_raw.clone();
        let (sync_type, metadata) = tauri::async_runtime::spawn_blocking(move || Some((history_sync_type_from_wire(&type_raw)?, history_page_metadata_from_wire(&type_raw)?))).await
            .map_err(|_| "History sync type extraction failed".to_string())?
            .ok_or_else(|| "History sync type is inconclusive".to_string())?;
        crate::whatsapp_store::record_history_sync_type(&finalizing_executor, proof.clone(), sync_type).await?;
        crate::whatsapp_store::record_history_page_metadata(&finalizing_executor, proof.clone(), metadata).await?;
        let candidate = history_text_coverage_candidate(&finalizing_executor, finalizing_raw.clone(), proof.clone(), sync_type, metadata, finalizing_paths, finalizing_secret_config).await.unwrap_or(false);
        crate::commands::log_backend("info", &format!("[whatsapp] history text coverage candidate={}", candidate));
        finalize(candidate).await?;
        if account_proven {
            let target = proof.record.clone();
            crate::whatsapp_store::finish_official_history_capture(
                &finalizing_executor,
                page.capture.event.clone(),
                page.capture.scope.clone(),
                page.capture.identity.clone(),
                page.capture.proof.clone(),
                vec![target],
            )
            .await?;
        }
        Ok(())
    }, before_ack,
        || async { Ok(()) },
        || async { Ok(()) },
        || async move {
            let size = raw.len();
            let cached = staged.lock().unwrap_or_else(|e| e.into_inner()).take();
            let staged_during_finalization = cached.is_some();
            let result = match cached { Some(proof) => Ok(proof), None => stage_history_delivery(&executor, raw.clone(), None).await };
            crate::commands::log_backend(if result.is_ok() { "info" } else { "error" }, &format!("[whatsapp] history raw staging outcome={} compressed_bytes={} page=unconfirmed", if result.is_ok() { "stored" } else { "failed" }, size));
            if let Ok(raw_record) = result {
                let type_raw = raw.clone();
                if !staged_during_finalization {
                    if let Ok(Some((sync_type, metadata))) = tauri::async_runtime::spawn_blocking(move || Some((history_sync_type_from_wire(&type_raw)?, history_page_metadata_from_wire(&type_raw)?))).await {
                        if crate::whatsapp_store::record_history_sync_type(&executor, raw_record.clone(), sync_type).await.is_err()
                            || crate::whatsapp_store::record_history_page_metadata(&executor, raw_record.clone(), metadata).await.is_err() {
                            crate::commands::log_backend("warn", "[whatsapp] history sync type persistence inconclusive; page remains unconfirmed");
                        }
                    }
                }
                match persist_history_events_from_wire(&executor, raw, raw_record).await {
                    Ok(count) => crate::commands::log_backend("info", &format!("[whatsapp] history event observations persisted={} page=unconfirmed", count)),
                    Err(_) => crate::commands::log_backend("warn", "[whatsapp] history event observations incomplete; page remains unconfirmed"),
                }
            }
        },
    ).await
}

pub(crate) async fn settle_history_page<A, AF, R, RF>(
    source_persisted: bool,
    acknowledge: A,
    reject: R,
) -> Result<bool, String>
where
    A: FnOnce() -> AF,
    AF: std::future::Future<Output = Result<(), String>>,
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = Result<(), String>>,
{
    if source_persisted {
        acknowledge().await?;
        Ok(true)
    } else {
        reject().await?;
        Ok(false)
    }
}

const HISTORY_RECOVERY_PAGE_SIZE: i32 = 100;
const HISTORY_RECOVERY_LOCAL_WAITS: usize = 4;
fn history_round_robin<T>(items: &mut [T], cursor: Option<&str>, key: impl Fn(&T) -> String) {
    items.sort_by_cached_key(|item| key(item));
    if let Some(cursor) = cursor {
        let start = items.partition_point(|item| key(item).as_str() <= cursor);
        items.rotate_left(start);
    }
}
fn push_history_candidate<T>(
    items: &mut Vec<T>,
    item: T,
    cursor: Option<&str>,
    key: impl Fn(&T) -> String,
) {
    if items.len() == HISTORY_RECOVERY_LOCAL_WAITS {
        let rank = |value: String| (cursor.is_some_and(|cursor| value.as_str() <= cursor), value);
        if rank(key(&item)) >= rank(key(&items[items.len() - 1])) {
            return;
        }
        items.pop();
    }
    items.push(item);
    history_round_robin(items, cursor, key);
}
fn balance_history_candidates<T>(fresh: Vec<T>, retries: Vec<T>) -> Vec<T> {
    let mut fresh: std::collections::VecDeque<T> = fresh.into();
    let mut retries: std::collections::VecDeque<T> = retries.into();
    let mut selected = Vec::with_capacity(HISTORY_RECOVERY_LOCAL_WAITS);
    for _ in 0..HISTORY_RECOVERY_LOCAL_WAITS / 2 {
        if let Some(item) = retries.pop_front() {
            selected.push(item);
        }
        if let Some(item) = fresh.pop_front() {
            selected.push(item);
        }
    }
    while selected.len() < HISTORY_RECOVERY_LOCAL_WAITS {
        match retries.pop_front().or_else(|| fresh.pop_front()) {
            Some(item) => selected.push(item),
            None => break,
        }
    }
    selected
}
enum HistoryScheduledSend {
    Initial,
    Retry { attempt_iri: String, id: String },
}

fn history_delay_until(value: &str) -> Result<std::time::Duration, String> {
    let deadline = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|error| error.to_string())?
        .with_timezone(&chrono::Utc);
    Ok((deadline - chrono::Utc::now()).to_std().unwrap_or_default())
}

#[cfg(test)]
mod history_round_robin_tests {
    use super::{
        balance_history_candidates, history_round_robin, is_processed_history_delivery,
        push_history_candidate, HistorySyncPageResult, WhatsAppHistoryRecoveryReset,
        WhatsAppService,
    };

    #[test]
    fn concurrent_recovery_claims_share_guard_and_reset_after_panic() {
        let service = WhatsAppService::default();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let service = service.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    service.claim_history_recovery()
                })
            })
            .collect();
        barrier.wait();
        assert_eq!(
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .filter(|claimed| *claimed)
                .count(),
            1
        );
        assert!(!service.clone().claim_history_recovery());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = WhatsAppHistoryRecoveryReset(service.history_recovery_running.clone());
            panic!("test recovery reset");
        }));
        assert!(result.is_err());
        assert!(service.clone().claim_history_recovery());
        drop(WhatsAppHistoryRecoveryReset(
            service.history_recovery_running.clone(),
        ));
        assert!(!service.history_recovery_is_active());
    }

    #[test]
    fn balanced_selection_serves_both_classes_and_lends_idle_slots() {
        let mut fresh = Vec::new();
        let mut retries = Vec::new();
        for n in 0..264 {
            let target = if n % 24 == 0 {
                &mut retries
            } else {
                &mut fresh
            };
            push_history_candidate(target, (n, n % 24 == 0), None, |item| {
                format!("{:03}", item.0)
            });
        }
        let selected = balance_history_candidates(fresh, retries);
        assert_eq!(selected.len(), 4);
        assert_eq!(selected.iter().filter(|item| item.1).count(), 2);
        assert_eq!(
            balance_history_candidates(vec![1, 2, 3, 4], Vec::new()).len(),
            4
        );
        assert_eq!(
            balance_history_candidates(Vec::new(), vec![1, 2, 3, 4]).len(),
            4
        );
    }

    #[test]
    fn balanced_rounds_reach_all_due_retries_with_continuing_new_work() {
        let mut remaining: Vec<_> = (0..11).map(|n| (format!("retry-{n:03}"), true)).collect();
        let mut cursor: Option<String> = None;
        for round in 0..6 {
            let mut fresh = Vec::new();
            let mut retries = Vec::new();
            for item in &remaining {
                push_history_candidate(&mut retries, item.clone(), cursor.as_deref(), |item| {
                    item.0.clone()
                });
            }
            for n in 0..264 {
                push_history_candidate(
                    &mut fresh,
                    (format!("fresh-{round:02}-{n:03}"), false),
                    cursor.as_deref(),
                    |item| item.0.clone(),
                );
            }
            let mut selected = balance_history_candidates(fresh, retries);
            history_round_robin(&mut selected, cursor.as_deref(), |item| item.0.clone());
            assert!(selected.iter().any(|item| !item.1));
            remaining.retain(|item| !selected.contains(item));
            cursor = selected.last().map(|item| item.0.clone());
        }
        assert!(remaining.is_empty());
    }

    #[test]
    fn rotates_across_more_than_one_storage_page() {
        let mut items: Vec<_> = (0..37)
            .rev()
            .map(|n| format!("conversation-{n:02}"))
            .collect();
        history_round_robin(&mut items, Some("conversation-16"), Clone::clone);
        assert_eq!(items.first().unwrap(), "conversation-17");
        assert_eq!(items[19], "conversation-36");
        assert_eq!(items[20], "conversation-00");
        assert_eq!(items.last().unwrap(), "conversation-16");
    }

    #[test]
    fn advances_after_missing_cursor_and_wraps_after_last() {
        let mut items = vec!["a".to_string(), "c".to_string(), "e".to_string()];
        history_round_robin(&mut items, Some("b"), Clone::clone);
        assert_eq!(items, ["c", "e", "a"]);
        history_round_robin(&mut items, Some("z"), Clone::clone);
        assert_eq!(items, ["a", "c", "e"]);
    }

    #[test]
    fn interleaved_attempts_do_not_pair_another_attempts_completion() {
        let mut event = HistorySyncPageResult {
            request_id: Some("attempt-b".into()),
            processed: true,
            message_count: 0,
            inserted_count: 0,
            succeeded: true,
            oldest_message_anchor: None,
            anchor_conversation: None,
            multiple_conversations: false,
        };
        assert!(!is_processed_history_delivery(&event, Some("attempt-a")));
        event.request_id = Some("attempt-a".into());
        assert!(is_processed_history_delivery(&event, Some("attempt-a")));
        event.processed = false;
        assert!(!is_processed_history_delivery(&event, Some("attempt-a")));
        assert!(!is_processed_history_delivery(&event, None));
    }

    #[test]
    fn selects_four_candidates_across_multiple_pages() {
        let mut selected = Vec::new();
        for item in (0..37).rev().map(|n| format!("conversation-{n:02}")) {
            push_history_candidate(&mut selected, item, Some("conversation-16"), Clone::clone);
            assert!(selected.len() <= 4);
        }
        assert_eq!(
            selected,
            [
                "conversation-17",
                "conversation-18",
                "conversation-19",
                "conversation-20"
            ]
        );
    }
}
fn bounded_history_jobs<S>(
    jobs: S,
) -> impl futures_util::Stream<Item = <S::Item as std::future::Future>::Output>
where
    S: futures_util::Stream,
    S::Item: std::future::Future,
{
    jobs.buffer_unordered(HISTORY_RECOVERY_LOCAL_WAITS)
}
const HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(45);
const HISTORY_RECOVERY_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(15);
const HISTORY_RECOVERY_DISCONNECTED_ERROR: &str =
    "A conexão WhatsApp caiu durante a retomada do histórico";
const HISTORY_RECOVERY_NO_RESPONSE_ERROR: &str =
    "O WhatsApp não respondeu à solicitação de página do histórico";
const HISTORY_RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

fn whatsapp_pairing_device_props() -> whatsapp_rust::wacore::store::DevicePropsOverride {
    let mut history_sync_config =
        whatsapp_rust::wacore::store::device::default_history_sync_config();
    history_sync_config.full_sync_days_limit = Some(365);
    history_sync_config.on_demand_ready = Some(true);
    history_sync_config.complete_on_demand_ready = Some(true);

    whatsapp_rust::wacore::store::DevicePropsOverride::new()
        .with_os("Foundation")
        .with_platform_type(whatsapp_rust::waproto::whatsapp::device_props::PlatformType::UWP)
        .with_require_full_sync(true)
        .with_history_sync_config(history_sync_config)
}

#[derive(Debug, Clone)]
struct HistorySyncPageResult {
    request_id: Option<String>,
    processed: bool,
    message_count: usize,
    inserted_count: usize,
    succeeded: bool,
    oldest_message_anchor: Option<(i64, String, bool)>,
    anchor_conversation: Option<String>,
    multiple_conversations: bool,
}

#[derive(Clone)]
struct OfficialHistoryPage {
    capture: crate::whatsapp_store::PendingOfficialRawCapture,
    payload: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
}

fn is_processed_history_delivery(
    result: &HistorySyncPageResult,
    expected_id: Option<&str>,
) -> bool {
    expected_id.is_some() && result.request_id.as_deref() == expected_id && result.processed
}

fn page_anchor_matches_conversation(
    result: &HistorySyncPageResult,
    requested: &str,
    expected_request_id: &str,
) -> bool {
    !expected_request_id.is_empty()
        && result.request_id.as_deref() == Some(expected_request_id)
        && !result.multiple_conversations
        && result.anchor_conversation.as_deref() == Some(requested)
        && result.oldest_message_anchor.is_some()
}

fn record_page_conversation(current: &mut Option<String>, multiple: &mut bool, key: &str) {
    match current.as_deref() {
        Some(existing) if existing != key => *multiple = true,
        None => *current = Some(key.to_string()),
        _ => {}
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppSessionSnapshot {
    pub state: String,
    pub qr_code: Option<String>,
    pub qr_expires_at: Option<String>,
    pub reconnect_progress: Option<ReconnectProgressView>,
    pub history_sync: WhatsAppHistorySyncSnapshot,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppConnectionSnapshot {
    state: String,
    qr_code: Option<String>,
    qr_expires_at: Option<String>,
    phone_number: Option<String>,
    phone_number_availability: &'static str,
    reconnect_progress: Option<ReconnectProgressView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconnectProgressView {
    attempt: u32,
    stage: &'static str,
    retry_in_ms: Option<u64>,
}

fn reconnect_progress_is_newer(
    old: Option<&ReconnectProgressView>,
    attempt: u32,
    stage: &str,
) -> bool {
    old.map_or(true, |previous| {
        attempt > previous.attempt
            || (attempt == previous.attempt
                && previous.stage == "waitingBackoff"
                && stage == "connecting")
    })
}

fn accept_lifecycle_sequence(state: &mut SessionState, lifecycle_id: &str, sequence: u64) -> bool {
    if state.cancel_intent
        || state.disconnect_intent
        || state.lifecycle_id.as_deref() != Some(lifecycle_id)
        || sequence <= state.lifecycle_sequence
    {
        return false;
    }
    state.lifecycle_sequence = sequence;
    true
}

fn may_reconnect_after_disconnect(state: &str) -> bool {
    !matches!(
        state,
        "error" | "revoked" | "canceling" | "cancel_failed" | "disconnecting" | "disconnect_failed"
    )
}

fn is_current_attempt(state: &SessionState, lifecycle_id: &str) -> bool {
    !state.cancel_intent
        && !state.disconnect_intent
        && state.lifecycle_id.as_deref() == Some(lifecycle_id)
}

fn reserve_client_completion(state: &mut SessionState, lifecycle_id: &str) -> bool {
    if !is_current_attempt(state, lifecycle_id)
        || !(is_stale_transient_session_state(Some(&state.state)) || state.state == "connected")
    {
        return false;
    }
    state.state = "error".into();
    state.qr_code = None;
    state.qr_expires_at = None;
    state.reconnect_progress = None;
    true
}

fn may_cancel_connection(state: &str) -> bool {
    is_stale_transient_session_state(Some(state)) || state == "cancel_failed"
}

fn reserve_connection_cancel(state: &mut SessionState) -> bool {
    if !may_cancel_connection(&state.state) {
        return false;
    }
    state.cancel_intent = true;
    state.lifecycle_id = None;
    state.state = "canceling".into();
    state.qr_code = None;
    state.qr_expires_at = None;
    true
}

fn may_publish_connection_state(state: &SessionState, next: &str) -> bool {
    !(state.cancel_intent || state.disconnect_intent)
        || !matches!(
            next,
            "connecting" | "reconnecting" | "connected" | "awaiting_qr"
        )
}

fn reserve_disconnect(state: &mut SessionState) -> Result<bool, String> {
    if state.state == "disconnecting" {
        return Ok(false);
    }
    if state.cancel_intent {
        return Err("Aguarde o cancelamento da tentativa atual".into());
    }
    state.disconnect_intent = true;
    state.lifecycle_id = None;
    state.state = "disconnecting".into();
    state.qr_code = None;
    state.qr_expires_at = None;
    Ok(true)
}

fn may_apply_pair_success(state: &SessionState, lifecycle_id: &str) -> bool {
    is_current_attempt(state, lifecycle_id)
        && !matches!(state.state.as_str(), "connected" | "error" | "revoked")
}

#[tauri::command]
// @story foundation:UserStory_1796129953629
// @ac foundation:AcceptanceCriterion_1796129962474
// @ac foundation:AcceptanceCriterion_1796183185628
pub async fn whatsapp__get_connection_snapshot(
    service: State<'_, WhatsAppService>,
) -> Result<String, String> {
    let snapshot = service.snapshot();
    let client = service.connected_client();
    let authenticated = client.is_some();
    let phone_number = client
        .and_then(|client| client.pn())
        .and_then(normalized_phone_from_pn_jid);
    let phone_number_availability =
        phone_number_availability(authenticated, phone_number.as_deref());
    serde_json::to_string(&WhatsAppConnectionSnapshot {
        state: visible_connection_state(snapshot.state, authenticated),
        qr_code: snapshot.qr_code,
        qr_expires_at: snapshot.qr_expires_at,
        phone_number,
        phone_number_availability,
        reconnect_progress: snapshot.reconnect_progress,
    })
    .map_err(|error| error.to_string())
}

// @story foundation:UserStory_1796655633213
// @ac foundation:AcceptanceCriterion_1796655633315
fn visible_connection_state(state: String, active_client: bool) -> String {
    if state == "connected" && !active_client {
        "disconnected".into()
    } else {
        state
    }
}

fn send_client_readiness(
    supervisor_active: bool,
    receiver_active: bool,
    transport_connected: bool,
) -> Result<(), &'static str> {
    if !supervisor_active {
        Err("supervisor_stopped")
    } else if !receiver_active {
        Err("receiver_stopped")
    } else if !transport_connected {
        Err("transport_disconnected")
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppHistorySyncSnapshot {
    pub state: String,
    pub phase: String,
    #[serde(skip)]
    pub progress: Option<u32>,
    pub imported_count: usize,
    #[serde(skip)]
    pub total_count: usize,
    pub pending_count: usize,
    pub media_failures: usize,
    pub messages_per_minute: Option<u64>,
    pub rate_window_seconds: u64,
    pub rate_status: String,
    pub active_conversation_label: Option<String>,
    pub active_conversation_discovered_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppMediaRecoverySnapshot {
    attempt_count: usize,
    in_flight_count: usize,
    pending_count: usize,
    terminal_count: usize,
    downloaded_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppProfileImageBackfillResult {
    state: String,
    groups_requested: usize,
    group_urls_returned: usize,
    group_images_saved: usize,
    people_requested: usize,
    people_images_returned: usize,
    people_images_saved: usize,
    failures: usize,
    #[serde(skip)]
    retry_group_photos: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppProfileImageBackfillEvent {
    state: String,
    candidate_groups: usize,
    candidate_identities: usize,
    result: Option<WhatsAppProfileImageBackfillResult>,
    detail: Option<String>,
}

impl Default for WhatsAppHistorySyncSnapshot {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            phase: "idle".to_string(),
            progress: None,
            imported_count: 0,
            total_count: 0,
            pending_count: 0,
            media_failures: 0,
            messages_per_minute: None,
            rate_window_seconds: 60,
            rate_status: "idle".to_string(),
            active_conversation_label: None,
            active_conversation_discovered_count: 0,
        }
    }
}

struct SessionState {
    state: String,
    qr_code: Option<String>,
    qr_expires_at: Option<chrono::DateTime<chrono::Utc>>,
    reconnect_progress: Option<ReconnectProgressView>,
    lifecycle_id: Option<String>,
    lifecycle_sequence: u64,
    cancel_intent: bool,
    disconnect_intent: bool,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            state: "disconnected".to_string(),
            qr_code: None,
            qr_expires_at: None,
            reconnect_progress: None,
            lifecycle_id: None,
            lifecycle_sequence: 0,
            cancel_intent: false,
            disconnect_intent: false,
        }
    }
}

#[derive(Clone, Default)]
pub struct WhatsAppService {
    connecting: Arc<AtomicBool>,
    connection_lifecycle: Arc<tokio::sync::Mutex<()>>,
    reconnect_transition: Arc<tokio::sync::Mutex<()>>,
    state: Arc<Mutex<SessionState>>,
    history_sync: Arc<Mutex<WhatsAppHistorySyncSnapshot>>,
    history_rate: Arc<Mutex<HistoryRateWindow>>,
    history_rate_expiry_running: Arc<AtomicBool>,
    history_sync_lock: Arc<tokio::sync::Mutex<()>>,
    history_sync_events: Arc<Mutex<Option<tokio::sync::broadcast::Sender<HistorySyncPageResult>>>>,
    history_recovery_running: Arc<AtomicBool>,
    reimport_running: Arc<AtomicBool>,
    reimport_active: Arc<AtomicBool>,
    media_retry_scheduler_running: Arc<AtomicBool>,
    profile_images_syncing: Arc<AtomicBool>,
    history_notification_jobs: Arc<Mutex<HashSet<String>>>,
    raw_wake: Arc<tokio::sync::Notify>,
    protocol_attention: Arc<Mutex<VecDeque<(String, String)>>>,
    protocol_attention_overflow: Arc<AtomicBool>,
    notification_revalidator_running: Arc<AtomicBool>,
    inbound_recovery_running: Arc<AtomicBool>,
    raw_history_recovery_running: Arc<AtomicBool>,
    raw_transform_running: Arc<AtomicBool>,
    raw_transform_wake: Arc<tokio::sync::Notify>,
    hub_conversation_reads: Arc<HubConversationReads>,
    group_titles_syncing: Arc<AtomicBool>,
    group_titles_sync_requested: Arc<AtomicBool>,
    outgoing_message_jobs: Arc<Mutex<HashSet<String>>>,
    bot: Arc<Mutex<Option<ActiveBot>>>,
}

const WHATSAPP_OUTGOING_STATUS_SENDING: &str = "foundation:WhatsAppMessageSending";
const WHATSAPP_OUTGOING_STATUS_SENT: &str = "foundation:WhatsAppMessageSent";
const WHATSAPP_OUTGOING_STATUS_DELIVERED: &str = "foundation:WhatsAppMessageDelivered";
const WHATSAPP_OUTGOING_STATUS_READ: &str = "foundation:WhatsAppMessageRead";
const WHATSAPP_OUTGOING_STATUS_FAILED: &str = "foundation:WhatsAppMessageFailed";
const WHATSAPP_OUTGOING_STATUS_UNCONFIRMED: &str = "foundation:WhatsAppMessageUnconfirmed";

/// Reacts to committed outgoing message facts. The ontology write is the
/// durable queue; this listener is only a wake-up mechanism.
pub(crate) fn start_outgoing_message_worker<R: tauri::Runtime + 'static>(app: AppHandle<R>) {
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if REGISTERED.swap(true, Ordering::AcqRel) {
        return;
    }
    let listener_app = app.clone();
    app.listen("entity-changed-internal", move |event| {
        let payload: serde_json::Value = match serde_json::from_str(event.payload()) {
            Ok(payload) => payload,
            Err(_) => return,
        };
        let iri = match payload.get("entityId").and_then(|value| value.as_str()) {
            Some(iri) => iri.to_string(),
            None => return,
        };
        if !payload
            .get("writtenPredicates")
            .and_then(|value| value.as_array())
            .is_some_and(|values| {
                values
                    .iter()
                    .any(|value| value.as_str() == Some("foundation:hasStatus"))
            })
        {
            return;
        }
        let Some(service) = listener_app
            .try_state::<WhatsAppService>()
            .map(|state| state.inner().clone())
        else {
            return;
        };
        let Some(executor) = listener_app
            .try_state::<DbExecutor>()
            .map(|state| state.inner().clone())
        else {
            return;
        };
        let app = listener_app.clone();
        tauri::async_runtime::spawn(async move {
            let inserted = {
                let mut jobs = service
                    .outgoing_message_jobs
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                jobs.insert(iri.clone())
            };
            if !inserted {
                return;
            }
            process_outgoing_whatsapp_message(&app, &service, &executor, &iri).await;
            service
                .outgoing_message_jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&iri);
        });
    });
}

async fn process_outgoing_whatsapp_message<R: tauri::Runtime>(
    app: &AppHandle<R>,
    service: &WhatsAppService,
    executor: &DbExecutor,
    message_iri: &str,
) {
    let lookup = message_iri.to_string();
    let snapshot = executor
        .read(move |conn| {
            let status = crate::owl::get_iri_property(conn, &lookup, "foundation:hasStatus")
                .map_err(|e| e.to_string())?;
            let conversation = crate::owl::get_iri_property(
                conn,
                &lookup,
                "foundation:whatsappMessageConversation",
            )
            .map_err(|e| e.to_string())?;
            let key =
                crate::owl::get_literal_property(conn, &lookup, "foundation:whatsappMessageKey")
                    .map_err(|e| e.to_string())?;
            let content = crate::owl::get_literal_property(
                conn,
                &lookup,
                "foundation:whatsappMessageContent",
            )
            .map_err(|e| e.to_string())?;
            Ok((status, conversation, key, content))
        })
        .await;
    let Ok((Some(status), Some(conversation_iri), Some(message_key), Some(content))) = snapshot
    else {
        return;
    };
    if status != WHATSAPP_OUTGOING_STATUS_SENDING {
        return;
    }
    let conversation = conversation_iri.clone();
    let conversation_key = executor
        .read(move |conn| {
            crate::owl::get_literal_property(
                conn,
                &conversation,
                "foundation:whatsappConversationKey",
            )
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "WhatsApp conversation key missing".to_string())
        })
        .await;
    let Ok(conversation_key) = conversation_key else {
        let _ = crate::whatsapp_store::set_outgoing_whatsapp_message_status(
            executor,
            message_iri.to_string(),
            WHATSAPP_OUTGOING_STATUS_FAILED,
        )
        .await;
        return;
    };
    let Some(client) = service.connected_client() else {
        let _ = crate::whatsapp_store::set_outgoing_whatsapp_message_status(
            executor,
            message_iri.to_string(),
            WHATSAPP_OUTGOING_STATUS_UNCONFIRMED,
        )
        .await;
        return;
    };
    let Ok(destination) = whatsapp_rust::Jid::from_str(&conversation_key) else {
        let _ = crate::whatsapp_store::set_outgoing_whatsapp_message_status(
            executor,
            message_iri.to_string(),
            WHATSAPP_OUTGOING_STATUS_FAILED,
        )
        .await;
        return;
    };
    let Some(message_id) = message_key
        .split('|')
        .next()
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let Ok(message_id) = whatsapp_rust::MessageId::new(message_id) else {
        return;
    };
    let send_result = client
        .send(whatsapp_rust::SendRequest::new(
            &destination,
            whatsapp_rust::waproto::whatsapp::Message::text(content),
        ).with_options(
            whatsapp_rust::SendOptions::default().with_message_id(message_id),
        ))
        .await;
    match send_result {
        Ok(_) => {
            let _ = crate::whatsapp_store::set_outgoing_whatsapp_message_status(
                executor,
                message_iri.to_string(),
                WHATSAPP_OUTGOING_STATUS_SENT,
            )
            .await;
        }
        Err(_) => {
            // An error can occur after the remote server accepted the stanza.
            // Keep it reconcilable and never resend automatically.
            crate::diagnostics::log_backend(
                "warn",
                "[whatsapp] outgoing transport outcome=unconfirmed",
            );
            let _ = crate::whatsapp_store::set_outgoing_whatsapp_message_status(
                executor,
                message_iri.to_string(),
                WHATSAPP_OUTGOING_STATUS_UNCONFIRMED,
            )
            .await;
            let _ = app.emit("whatsapp:status", service.connection_status_snapshot());
        }
    }
}

impl WhatsAppService {
    pub fn restoring() -> Self {
        let service = Self::default();
        service
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .state = "restoring".into();
        service
    }

    fn detached_replay_service(&self) -> Self {
        let mut service = self.clone();
        service.bot = Arc::new(Mutex::new(None));
        service
    }
}

#[derive(Default)]
struct HistoryRateWindow {
    started_at: Option<Instant>,
    confirmed_history_messages: VecDeque<(Instant, usize)>,
    seen_message_identities: HashSet<String>,
}

struct ActiveBot {
    client: Arc<whatsapp_rust::Client>,
    finished: tokio::sync::watch::Receiver<bool>,
    receiver_finished: tokio::sync::watch::Receiver<bool>,
    cancel_task: Option<tokio::task::JoinHandle<whatsapp_rust::ShutdownReport>>,
    cancel_disconnect_finished: bool,
}

fn is_stale_transient_session_state(state: Option<&str>) -> bool {
    matches!(state, Some("awaiting_qr" | "connecting" | "reconnecting"))
}

async fn wait_for_bot_shutdown(
    finished: &mut tokio::sync::watch::Receiver<bool>,
    receiver_finished: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    while !*finished.borrow() {
        finished
            .changed()
            .await
            .map_err(|_| "O encerramento do cliente não foi confirmado".to_string())?;
    }
    while !*receiver_finished.borrow() {
        receiver_finished
            .changed()
            .await
            .map_err(|_| "O encerramento do receptor não foi confirmado".to_string())?;
    }
    Ok(())
}

impl ActiveBot {
    async fn cancel_shutdown(&mut self) -> Result<(), String> {
        if !self.cancel_disconnect_finished {
            if self.cancel_task.is_none() {
                let client = self.client.clone();
                self.cancel_task = Some(tokio::spawn(async move { client.shutdown().await }));
            }
            let result = self
                .cancel_task
                .as_mut()
                .expect("cancel task created")
                .await;
            self.cancel_task = None;
            let report = result.map_err(|_| "O encerramento do cliente falhou".to_string())?;
            if !report.is_clean() {
                return Err("O encerramento do cliente terminou com gravações ou drenagens pendentes".into());
            }
            self.cancel_disconnect_finished = true;
        }
        wait_for_bot_shutdown(&mut self.finished, &mut self.receiver_finished).await
    }

    fn is_running(&self) -> bool {
        !*self.finished.borrow() && !*self.receiver_finished.borrow()
    }

    async fn shutdown(self) {
        let report = self.client.shutdown().await;
        if !report.is_clean() {
            crate::commands::log_backend(
                "warn",
                "[whatsapp] client shutdown completed with pending drains or persistence failures",
            );
        }
        let mut finished = self.finished;
        while !*finished.borrow() {
            if finished.changed().await.is_err() {
                break;
            }
        }
        let mut receiver_finished = self.receiver_finished;
        while !*receiver_finished.borrow() {
            if receiver_finished.changed().await.is_err() {
                break;
            }
        }
    }
}

impl WhatsAppService {
    #[cfg(test)]
    pub(crate) fn fixture_deferring_media() -> Self {
        let service = Self::default();
        service
            .history_recovery_running
            .store(true, Ordering::Release);
        service
    }

    pub fn history_recovery_is_active(&self) -> bool {
        self.history_recovery_running.load(Ordering::Acquire)
    }

    fn claim_history_recovery(&self) -> bool {
        self.history_recovery_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

struct ProfileImageSyncReset(Arc<AtomicBool>);

impl Drop for ProfileImageSyncReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn request_whatsapp_group_title_sync(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
) {
    service
        .group_titles_sync_requested
        .store(true, Ordering::Release);
    if service
        .group_titles_syncing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        loop {
            if !service
                .group_titles_sync_requested
                .swap(false, Ordering::AcqRel)
            {
                break;
            }
            // Coalesce message bursts; the title lookup must not extend the
            // message persistence or acknowledgement path.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if !client.is_connected() {
                break;
            }
            let conversations = match pending_whatsapp_group_titles(&executor).await {
                Ok(conversations) => conversations,
                Err(_) => {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] group title candidate read failed",
                    );
                    break;
                }
            };
            for candidates in conversations.chunks(5) {
                if !client.is_connected() {
                    break;
                }
                let targets = candidates
                    .iter()
                    .filter_map(|conversation| {
                        whatsapp_rust::Jid::from_str(&conversation.key)
                            .ok()
                            .map(|jid| (conversation.key.clone(), jid))
                    })
                    .collect::<Vec<_>>();
                if targets.is_empty() {
                    continue;
                }
                let jids = targets
                    .iter()
                    .map(|(_, jid)| jid.clone())
                    .collect::<Vec<_>>();
                match client.groups().fetch_metadata_batch(&jids).await {
                    Ok(results) => {
                        for result in results {
                            let Some((jid, subject)) =
                                whatsapp_group_title_from_result::<()>(Ok(result))
                            else {
                                continue;
                            };
                            match persist_whatsapp_group_title(
                                &executor,
                                jid.clone(),
                                subject,
                                false,
                            )
                            .await
                            {
                                Ok(true) => crate::commands::log_backend(
                                    "info",
                                    "[whatsapp] group title update result=updated",
                                ),
                                Ok(false) => {}
                                Err(_) => crate::commands::log_backend(
                                    "warn",
                                    "[whatsapp] group title persistence result=failed",
                                ),
                            }
                        }
                    }
                    Err(_) => {
                        crate::commands::log_backend(
                            "warn",
                            &format!(
                                "[whatsapp] group metadata batch result=failed requested_count={}",
                                targets.len()
                            ),
                        );
                        if !client.is_connected() {
                            break;
                        }
                    }
                }
            }
        }
        service.group_titles_syncing.store(false, Ordering::Release);
        if service.group_titles_sync_requested.load(Ordering::Acquire) {
            request_whatsapp_group_title_sync(service, executor, client);
        }
    });
}

fn whatsapp_group_title_from_result<E>(
    result: Result<whatsapp_rust::GroupMetadataResult, E>,
) -> Option<(String, String)> {
    match result.ok()? {
        whatsapp_rust::GroupLookupResult::Found(metadata) => {
            let subject = metadata.subject.as_deref().unwrap_or_default().trim();
            (!subject.is_empty()).then(|| (metadata.id.to_string(), subject.to_string()))
        }
        whatsapp_rust::GroupLookupResult::Truncated { .. }
        | whatsapp_rust::GroupLookupResult::Forbidden(_)
        | whatsapp_rust::GroupLookupResult::NotFound(_) => None,
        _ => None,
    }
}

struct WhatsAppReimportReset {
    running: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
}

struct WhatsAppHistoryRecoveryReset(Arc<AtomicBool>);

impl Drop for WhatsAppHistoryRecoveryReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Drop for WhatsAppReimportReset {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.running.store(false, Ordering::Release);
    }
}

impl WhatsAppService {
    async fn install_lifecycle(&self, attempt_id: &str) {
        let _transition = self.reconnect_transition.lock().await;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.lifecycle_id = Some(attempt_id.to_string());
        state.reconnect_progress = None;
        state.lifecycle_sequence = 0;
    }

    async fn complete_client_attempt<F, Fut>(
        &self,
        attempt_id: &str,
        report: F,
    ) -> Result<bool, String>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<(), String>>,
    {
        let _transition = self.reconnect_transition.lock().await;
        let reserved = reserve_client_completion(
            &mut self.state.lock().unwrap_or_else(|error| error.into_inner()),
            attempt_id,
        );
        if !reserved {
            return Ok(false);
        }
        report().await?;
        Ok(true)
    }

    pub async fn restore_if_paired(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<bool, String> {
        let _lifecycle = self.connection_lifecycle.lock().await;
        if self.snapshot().state == "restore_failed" {
            self.state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .state = "restoring".into();
            let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
        }
        if self.snapshot().state != "restoring" {
            return Ok(matches!(
                self.snapshot().state.as_str(),
                "connecting" | "reconnecting" | "connected"
            ));
        }
        let result: Result<bool, String> = async {
        crate::commands::log_backend("info", "[whatsapp] session restore phase=started");
        let backend = OntologyWhatsAppBackend::new(executor.clone());
        let saved_state = executor
            .read(|conn| crate::core_ontology::whatsapp::session_state(conn))
            .await?;
        if saved_state.as_deref() == Some("revoked") {
            backend
                .clear_protocol_state()
                .await
                .map_err(|error| error.to_string())?;
            self.transition(&app, &executor, "revoked").await?;
            return Ok(false);
        }
        let saved_history = executor
            .read(|conn| crate::core_ontology::whatsapp::history_sync_snapshot(conn))
            .await?;
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] session restore phase=state_loaded session={} history={} imported={}/{}",
                saved_state.as_deref().unwrap_or("unknown"),
                saved_history.0,
                saved_history.3,
                saved_history.4
            ),
        );
        let was_processing = saved_history.0 == "processing";
        let restored_phase = if matches!(saved_history.0.as_str(), "processing" | "interrupted")
            && saved_history.1 == "idle"
        {
            "initial_sync".to_string()
        } else {
            saved_history.1.clone()
        };
        self.set_history_sync(WhatsAppHistorySyncSnapshot {
            state: if was_processing {
                "interrupted".into()
            } else {
                saved_history.0.clone()
            },
            phase: restored_phase.clone(),
            progress: saved_history.2,
            imported_count: saved_history.3,
            total_count: saved_history.4,
            media_failures: saved_history.5,
            pending_count: saved_history.6,
            messages_per_minute: None,
            rate_window_seconds: HISTORY_RATE_WINDOW.as_secs(),
            rate_status: if restored_phase == "initial_sync" {
                "calculating".into()
            } else {
                "idle".into()
            },
            active_conversation_label: saved_history.7,
            active_conversation_discovered_count: saved_history.8,
        });
        if is_history_rate_phase(&self.snapshot().history_sync.phase) {
            self.reset_history_rate_window(&app);
        }
        if was_processing {
            persist_history_sync(&executor, &self.snapshot().history_sync).await?;
        }
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=checking_saved_device",
        );
        let has_paired_device = backend
            .has_paired_device()
            .await
            .map_err(|error| error.to_string())?;
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] session restore phase=saved_device_checked paired={has_paired_device}"
            ),
        );
        if !has_paired_device {
            self.transition(&app, &executor, "disconnected").await?;
            return Ok(false);
        }
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=connecting_saved_device",
        );
        self.connect_locked(app.clone(), executor, "reconnecting").await?;
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=connection_start_returned",
        );
        Ok(true)
        }.await;
        if result.is_err() {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if !state.cancel_intent
                && !state.disconnect_intent
                && matches!(
                    state.state.as_str(),
                    "restoring" | "reconnecting" | "disconnected"
                )
            {
                state.state = "restore_failed".into();
                state.qr_code = None;
                state.qr_expires_at = None;
                drop(state);
                let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
            }
        }
        result
    }

    fn snapshot(&self) -> WhatsAppSessionSnapshot {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let is_qr_valid = state
            .qr_expires_at
            .is_some_and(|expires| expires > chrono::Utc::now());
        WhatsAppSessionSnapshot {
            state: state.state.clone(),
            qr_code: is_qr_valid.then(|| state.qr_code.clone()).flatten(),
            qr_expires_at: is_qr_valid
                .then(|| state.qr_expires_at.map(|expires| expires.to_rfc3339()))
                .flatten(),
            reconnect_progress: matches!(state.state.as_str(), "connecting" | "reconnecting")
                .then(|| state.reconnect_progress.clone())
                .flatten(),
            history_sync: self
                .history_sync
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
        }
    }

    // @story foundation:UserStory_1796655633213
    // @ac foundation:AcceptanceCriterion_1796655633315
    fn connection_status_snapshot(&self) -> WhatsAppSessionSnapshot {
        self.reconcile_connection_snapshot(self.snapshot())
    }

    fn reconcile_connection_snapshot(
        &self,
        mut snapshot: WhatsAppSessionSnapshot,
    ) -> WhatsAppSessionSnapshot {
        snapshot.state =
            visible_connection_state(snapshot.state, self.connected_client().is_some());
        snapshot
    }

    fn connected_client(&self) -> Option<Arc<whatsapp_rust::Client>> {
        let bot = self.bot.lock().unwrap_or_else(|error| error.into_inner());
        let active = bot.as_ref()?;
        (active.is_running() && active.client.is_connected()).then(|| active.client.clone())
    }

    // @story foundation:UserStory_1796655633213
    // @ac foundation:AcceptanceCriterion_1796655633315
    fn send_client(&self) -> Result<Arc<whatsapp_rust::Client>, &'static str> {
        let bot = self.bot.lock().unwrap_or_else(|error| error.into_inner());
        let Some(active) = bot.as_ref() else {
            return Err("client_absent");
        };
        send_client_readiness(
            !*active.finished.borrow(),
            !*active.receiver_finished.borrow(),
            active.client.is_connected(),
        )?;
        Ok(active.client.clone())
    }

    fn set_history_sync(&self, snapshot: WhatsAppHistorySyncSnapshot) {
        *self
            .history_sync
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = snapshot;
    }

    fn record_history_rate(&self, message_identities: &[String], app: &AppHandle) {
        if !is_history_rate_phase(&self.snapshot().history_sync.phase) {
            return;
        }
        let now = Instant::now();
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rate.started_at.get_or_insert(now);
        let unique_messages = remember_unique_history_rate_messages(
            &mut rate.seen_message_identities,
            message_identities,
        );
        if unique_messages > 0 {
            rate.confirmed_history_messages
                .push_back((now, unique_messages));
        }
        while rate
            .confirmed_history_messages
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= HISTORY_RATE_WINDOW)
        {
            rate.confirmed_history_messages.pop_front();
        }
        let (messages_per_minute, rate_status) = history_rate_reading(&rate, now, true);
        drop(rate);
        let mut snapshot = self.snapshot().history_sync;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.messages_per_minute = messages_per_minute;
        snapshot.rate_status = rate_status.into();
        self.set_history_sync(snapshot);
        self.schedule_history_rate_expiry(app.clone());
    }

    fn refresh_history_rate(&self) {
        let snapshot = self.snapshot().history_sync;
        if !is_history_rate_phase(&snapshot.phase) {
            return;
        }
        let now = Instant::now();
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while rate
            .confirmed_history_messages
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= HISTORY_RATE_WINDOW)
        {
            rate.confirmed_history_messages.pop_front();
        }
        let (messages_per_minute, rate_status) = history_rate_reading(&rate, now, true);
        drop(rate);
        let mut snapshot = self.snapshot().history_sync;
        snapshot.messages_per_minute = messages_per_minute;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.rate_status = rate_status.into();
        self.set_history_sync(snapshot);
    }

    fn reset_history_rate_window(&self, app: &AppHandle) {
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rate.started_at = Some(Instant::now());
        rate.confirmed_history_messages.clear();
        rate.seen_message_identities.clear();
        let mut snapshot = self.snapshot().history_sync;
        snapshot.messages_per_minute = None;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.rate_status = "calculating".into();
        self.set_history_sync(snapshot);
        drop(rate);
        self.schedule_history_rate_expiry(app.clone());
    }

    fn next_history_rate_expiry(&self) -> Option<Instant> {
        if !is_history_rate_phase(&self.snapshot().history_sync.phase) {
            return None;
        }
        let now = Instant::now();
        let rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let started_at = rate.started_at?;
        if now.duration_since(started_at) < HISTORY_RATE_WINDOW {
            return Some(started_at + HISTORY_RATE_WINDOW);
        }
        rate.confirmed_history_messages
            .front()
            .map(|(at, _)| *at + HISTORY_RATE_WINDOW)
    }

    fn schedule_history_rate_expiry(&self, app: AppHandle) {
        if self
            .history_rate_expiry_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let service = self.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(deadline) = service.next_history_rate_expiry() {
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                if !is_history_rate_phase(&service.snapshot().history_sync.phase) {
                    break;
                }
                service.refresh_history_rate();
                let _ = app.emit("whatsapp:history-sync", service.snapshot().history_sync);
            }
            service
                .history_rate_expiry_running
                .store(false, Ordering::Release);
            if service.next_history_rate_expiry().is_some() {
                service.schedule_history_rate_expiry(app);
            }
        });
    }

    fn ensure_background_recovery(&self, app: AppHandle, executor: DbExecutor) {
        if self.snapshot().state != "connected" {
            return;
        }
        let Some(client) = self.connected_client() else {
            return;
        };
        let Some(history_sync_events) = self
            .history_sync_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return;
        };
        let history = self.snapshot().history_sync;
        if history.phase == "initial_sync" && history.state != "interrupted" {
            return;
        }
        if should_resume_history_recovery(&history) {
            spawn_whatsapp_history_recovery(
                self.clone(),
                app,
                executor,
                client,
                history_sync_events,
            );
        } else if history.phase == "idle" && history.state == "completed" {
            spawn_whatsapp_reimport_worker(self.clone(), executor, client, history_sync_events);
        }
    }

    async fn transition(
        &self,
        app: &AppHandle,
        executor: &DbExecutor,
        state_name: &str,
    ) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if !may_publish_connection_state(&state, state_name) {
                return Ok(());
            }
            state.state = state_name.to_string();
            if state_name != "awaiting_qr" {
                state.qr_code = None;
                state.qr_expires_at = None;
            }
        }
        let state_name = state_name.to_string();
        executor
            .write(move |conn| {
                crate::core_ontology::whatsapp::set_session_state(conn, &state_name)?;
                Ok(String::new())
            })
            .await?;
        let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
        Ok(())
    }

    async fn connect(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        let _lifecycle = self.connection_lifecycle.lock().await;
        self.connect_locked(app, executor, "connecting").await
    }

    // @story foundation:UserStory_1794857495179
    // @ac foundation:AcceptanceCriterion_1794898585915
    async fn connect_locked(
        &self,
        app: AppHandle,
        executor: DbExecutor,
        initial_state: &str,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        if self
            .connecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(self.snapshot());
        }
        struct ConnectingGuard<'a>(&'a AtomicBool);
        impl Drop for ConnectingGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _connecting_guard = ConnectingGuard(&self.connecting);
        let attempt_id = Uuid::new_v4().to_string();
        let attempt_started = Instant::now();
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] lifecycle stage=start attempt={} state={}",
                attempt_id, initial_state
            ),
        );
        let current_state = self.snapshot().state;
        let (active_bot, stale_bot) = {
            let mut bot = self.bot.lock().unwrap_or_else(|error| error.into_inner());
            match bot.as_ref() {
                Some(active)
                    if active.is_running()
                        && !matches!(current_state.as_str(), "revoked" | "error") =>
                {
                    (true, None)
                }
                Some(_) => (false, bot.take()),
                None => (false, None),
            }
        };
        if active_bot {
            self.connecting.store(false, Ordering::Release);
            // Reusing an active connection must not resume paused imports.
            return Ok(self.snapshot());
        }
        self.install_lifecycle(&attempt_id).await;
        if let Some(stale_bot) = stale_bot {
            stale_bot.shutdown().await;
        }
        if current_state == "revoked" {
            OntologyWhatsAppBackend::new(executor.clone())
                .clear_protocol_state()
                .await
                .map_err(|error| error.to_string())?;
        }
        if let Err(error) = self.transition(&app, &executor, initial_state).await {
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }

        let stop_reserved = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.cancel_intent || state.disconnect_intent
        };
        if stop_reserved {
            return Ok(self.snapshot());
        }
        let raw_wake = self.raw_wake.clone();
        let event_raw_wake = raw_wake.clone();
        let history_cache_config = whatsapp_rust::cache_config::CacheConfig::default();
        let backend = OntologyWhatsAppBackend::with_secret_policy(
            executor.clone(),
            history_cache_config.msg_secret_policy,
        );
        #[cfg(feature = "paired-journal-pilot")]
        let (backend, pending_journal_scope) = match backend.with_paired_journal_scope().await {
            Ok(bound) => bound,
            Err(error) => {
                self.connecting.store(false, Ordering::Release);
                let _ = self.transition(&app, &executor, "error").await;
                return Err(error);
            }
        };
        let backend = Arc::new(backend);
        let qr_service = self.clone();
        let qr_attempt_id = attempt_id.clone();
        let qr_app = app.clone();
        let qr_executor = executor.clone();
        let event_service = self.clone();
        let event_app = app.clone();
        let event_executor = executor.clone();
        let event_attempt_id = attempt_id.clone();
        let (history_sync_events, _) = tokio::sync::broadcast::channel(32);
        *self
            .history_sync_events
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(history_sync_events.clone());
        let history_sync_events_for_handler = history_sync_events.clone();
        let official_capture = crate::whatsapp_official_ingress::OfficialWhatsAppCapture::new(
            executor.clone(),
            self.raw_transform_wake.clone(),
        );
        #[cfg(feature = "paired-journal-pilot")]
        let official_capture = official_capture.with_pending_journal_scope(pending_journal_scope);
        let official_capture = Arc::new(official_capture);
        let event_official_capture = official_capture.clone();
        let bot = Bot::builder()
            .with_cache_config(history_cache_config.clone())
            .with_backend_arc(backend.clone())
            .with_inbound_durability_hook_arc(official_capture.clone())
            .with_history_sync_durability_hook_arc(official_capture)
            .with_device_props(whatsapp_pairing_device_props())
            .on_qr_code(move |code, timeout| {
                let service = qr_service.clone();
                let app = qr_app.clone();
                let executor = qr_executor.clone();
                let qr_attempt_id = qr_attempt_id.clone();
                async move {
                    let _transition = service.reconnect_transition.lock().await;
                    {
                        let mut state = service.state.lock().unwrap_or_else(|error| error.into_inner());
                        if !is_current_attempt(&state, &qr_attempt_id) || !is_stale_transient_session_state(Some(&state.state)) { return; }
                        state.state = "awaiting_qr".to_string();
                        state.qr_code = Some(code.clone());
                        state.qr_expires_at = Some(chrono::Utc::now() + chrono::Duration::from_std(timeout).unwrap_or_default());
                    }
                    let _ = service.transition(&app, &executor, "awaiting_qr").await;
                    let _ = app.emit("whatsapp:qr", service.snapshot());
                }
            })
            .on_event(move |event, client| {
                let service = event_service.clone();
                let app = event_app.clone();
                let executor = event_executor.clone();
                let official_capture = event_official_capture.clone();
                let history_sync_events_for_handler = history_sync_events_for_handler.clone();
                let event_raw_wake = event_raw_wake.clone();
                let event_attempt_id = event_attempt_id.clone();
                async move {
                    let account_binding = official_capture.observe_authenticated_client(&client);
                    if let Err(error) = account_binding {
                        if matches!(&*event, Event::Connected(_)) {
                            crate::commands::log_backend(
                                "error",
                                &format!("[whatsapp] authenticated journal binding failed: {error}"),
                            );
                        }
                    }
                    match &*event {
                        #[cfg(any())]
                        Event::CriticalSyncProgress(progress) => {
                            crate::commands::log_backend("info", &format!("[whatsapp] critical_sync_progress {}", serde_json::json!({
                                "lifecycleSequence": progress.lifecycle_sequence,
                                "generation": progress.generation,
                                "stage": progress.stage,
                                "iteration": progress.iteration,
                            })));
                        }
                        #[cfg(any())]
                        Event::LifecycleWatchdog(marker) => {
                            crate::commands::log_backend("warn", &format!("[whatsapp] lifecycle_watchdog {}", serde_json::json!({
                                "lifecycleSequence": marker.lifecycle_sequence,
                                "source": marker.source,
                                "generation": marker.generation,
                                "elapsedMs": marker.elapsed_ms,
                                "initialFullSync": marker.initial_full_sync,
                                "pushNameMissing": marker.push_name_missing,
                                "phase": marker.phase,
                                "decision": "reconnect",
                            })));
                        }
                        #[cfg(any())]
                        Event::LifecycleObservation(observation) => {
                            crate::commands::log_backend(
                                "info",
                                &format!("[whatsapp] lifecycle_observation {}", serde_json::json!({
                                    "attempt": observation.attempt,
                                    "lifecycleSequence": observation.lifecycle_sequence,
                                    "phase": observation.phase,
                                    "category": observation.category,
                                    "elapsedMs": observation.elapsed_ms,
                                    "retryInMs": observation.retry_in_ms,
                                    "expectedDisconnect": observation.expected_disconnect,
                                    "intentionalReconnect": observation.intentional_reconnect,
                                    "autoReconnectEnabled": observation.auto_reconnect_enabled,
                                    "supervisorRunning": observation.supervisor_running,
                                })),
                            );
                        }
                        #[cfg(any())]
                        Event::ReconnectProgress(progress) => {
                            let _transition = service.reconnect_transition.lock().await;
                            let (updated, needs_transition) = {
                                let mut state = service.state.lock().unwrap_or_else(|error| error.into_inner());
                                let stage = match progress.stage {
                                    whatsapp_rust::types::events::ReconnectStage::Connecting => "connecting",
                                    whatsapp_rust::types::events::ReconnectStage::WaitingBackoff => "waitingBackoff",
                                };
                                let newer = reconnect_progress_is_newer(state.reconnect_progress.as_ref(), progress.attempt, stage);
                                if matches!(state.state.as_str(), "connected" | "connecting" | "reconnecting") && newer && accept_lifecycle_sequence(&mut state, &event_attempt_id, progress.lifecycle_sequence) {
                                    let needs_transition = state.state == "connected";
                                    state.reconnect_progress = Some(ReconnectProgressView { attempt: progress.attempt, stage, retry_in_ms: progress.retry_in_ms });
                                    (true, needs_transition)
                                } else { (false, false) }
                            };
                            if updated {
                                crate::commands::log_backend("info", &format!("[whatsapp] lifecycle stage=reconnect_progress attempt={} phase={:?} retry_in_ms={:?}", progress.attempt, progress.stage, progress.retry_in_ms));
                                if needs_transition {
                                    if let Err(error) = service.transition(&app, &executor, "reconnecting").await {
                                        crate::commands::log_backend("error", &format!("[whatsapp] lifecycle reconnect transition persistence failed: {error}"));
                                    }
                                } else {
                                    let _ = app.emit("whatsapp:status", service.connection_status_snapshot());
                                }
                            }
                        }
                        Event::PairSuccess(_) => {
                            let _transition = service.reconnect_transition.lock().await;
                            {
                                let state = service.state.lock().unwrap_or_else(|error| error.into_inner());
                                if !may_apply_pair_success(&state, &event_attempt_id) { return; }
                            }
                            crate::commands::log_backend("info", &format!("[whatsapp] lifecycle stage=pair_success attempt={event_attempt_id} elapsed_ms={}", attempt_started.elapsed().as_millis()));
                            crate::commands::log_backend(
                                "info",
                                "[whatsapp] device pairing succeeded; waiting for the paired socket to connect",
                            );
                            // PairSuccess is emitted before whatsapp-rust retires the
                            // pairing socket and reconnects with the newly paired
                            // device. Keep the UI in a transitional state here; profile
                            // queries must wait for Event::Connected on the new socket.
                            let _ = service.transition(&app, &executor, "reconnecting").await;
                        }
                        Event::Connected(_connected) => {
                            let _transition = service.reconnect_transition.lock().await;
                            {
                                let mut state = service.state.lock().unwrap_or_else(|error| error.into_inner());
                                if !is_current_attempt(&state, &event_attempt_id) { return; }
                                if let Some(progress) = state.reconnect_progress.as_mut() {
                                    progress.stage = "connecting";
                                    progress.retry_in_ms = None;
                                }
                            }
                            crate::commands::log_backend("info", &format!("[whatsapp] lifecycle stage=connected attempt={event_attempt_id} elapsed_ms={}", attempt_started.elapsed().as_millis()));
                            event_raw_wake.notify_one();
                            crate::commands::log_backend("info", "[whatsapp] client connection established");
                            let _ = service.transition(&app, &executor, "connected").await;
                            request_whatsapp_group_title_sync(
                                service.clone(),
                                executor.clone(),
                                client.clone(),
                            );
                            // Historical import and reimport stay paused while
                            // the connection stories are being validated.
                            if service
                                .profile_images_syncing
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                            {
                                let sync_service = service.clone();
                                let sync_executor = executor.clone();
                                let sync_client = client.clone();
                                tauri::async_runtime::spawn(async move {
                                    loop {
                                        if !sync_client.is_connected() { break; }
                                        let result = async {
                                            let (identities, conversations) = pending_whatsapp_profile_images(&sync_executor).await?;
                                            sync_whatsapp_profile_images(&sync_executor, &sync_client, conversations, identities, true).await
                                        }.await;
                                        match result {
                                            Ok(result) if result.retry_group_photos && sync_client.is_connected() => {
                                                // Give the normal keepalive a full opportunity before retrying.
                                                let backoff = whatsapp_rust::wacore::protocol::keepalive::KEEP_ALIVE_INTERVAL_MAX
                                                    + whatsapp_rust::wacore::protocol::keepalive::KEEP_ALIVE_RESPONSE_DEADLINE;
                                                tokio::time::sleep(backoff).await;
                                            }
                                            Ok(_) => break,
                                            Err(error) => {
                                                crate::commands::log_backend("warn", &format!("[whatsapp] existing profile image backfill failed: {error}"));
                                                break;
                                            }
                                        }
                                    }
                                    sync_service.profile_images_syncing.store(false, Ordering::Release);
                                });
                            }
                        }
                        Event::ConnectFailure(failure) if failure.reason.should_reconnect() => {
                            let _transition = service.reconnect_transition.lock().await;
                            if !is_current_attempt(&service.state.lock().unwrap_or_else(|e| e.into_inner()), &event_attempt_id) { return; }
                            crate::commands::log_backend("warn", &format!("[whatsapp] lifecycle stage=retryable_failure attempt={event_attempt_id} elapsed_ms={}", attempt_started.elapsed().as_millis()));
                            let _ = service.transition(&app, &executor, "reconnecting").await;
                        }
                        Event::PairError(_) | Event::ConnectFailure(_) | Event::ClientOutdated(_) | Event::TemporaryBan(_) | Event::PairingQrCodesExhausted(_) => {
                            let _transition = service.reconnect_transition.lock().await;
                            if !is_current_attempt(&service.state.lock().unwrap_or_else(|e| e.into_inner()), &event_attempt_id) { return; }
                            crate::commands::log_backend("error", &format!("[whatsapp] lifecycle stage=terminal_failure attempt={event_attempt_id} elapsed_ms={}", attempt_started.elapsed().as_millis()));
                            crate::commands::log_backend("error", "[whatsapp] pairing or connection failed");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "A conexão caiu durante a importação; o histórico será retomado quando reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "error").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                                oldest_message_anchor: None,
                                anchor_conversation: None,
                                multiple_conversations: false,
                            });
                        }
                        Event::Disconnected(_disconnected) => {
                            crate::commands::log_backend("warn", &format!("[whatsapp] lifecycle stage=disconnected attempt={event_attempt_id} elapsed_ms={}", attempt_started.elapsed().as_millis()));
                            let _transition = service.reconnect_transition.lock().await;
                            {
                                let mut state = service.state.lock().unwrap_or_else(|error| error.into_inner());
                                if !is_current_attempt(&state, &event_attempt_id) { return; }
                            }
                            let current_state = service.snapshot().state;
                            if !may_reconnect_after_disconnect(&current_state) {
                                return;
                            }
                            crate::commands::log_backend("warn", "[whatsapp] client disconnected; reconnecting");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "Conexão interrompida; o histórico será retomado automaticamente ao reconectar",
                            )
                            .await;
                            if current_state != "reconnecting" {
                                let _ = service.transition(&app, &executor, "reconnecting").await;
                            }
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                                oldest_message_anchor: None,
                                anchor_conversation: None,
                                multiple_conversations: false,
                            });
                        }
                        Event::LoggedOut(_) => {
                            let _transition = service.reconnect_transition.lock().await;
                            if !is_current_attempt(&service.state.lock().unwrap_or_else(|e| e.into_inner()), &event_attempt_id) { return; }
                            crate::commands::log_backend("warn", &format!("[whatsapp] lifecycle stage=logged_out attempt={event_attempt_id} elapsed_ms={}", attempt_started.elapsed().as_millis()));
                            crate::commands::log_backend("warn", "[whatsapp] linked device was logged out");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "Sessão desconectada; o histórico será retomado após reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "revoked").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                                oldest_message_anchor: None,
                                anchor_conversation: None,
                                multiple_conversations: false,
                            });
                        }
                        Event::ContactUpdate(update) => {
                            let source_key = update.jid.to_string();
                            let full_name = update.action.full_name.clone();
                            let first_name = update.action.first_name.clone();
                            let pn = update.action.pn_jid.clone();
                            let lid = update.action.lid_jid.clone();
                            let executor = executor.clone();
                            tauri::async_runtime::spawn(async move {
                                let aliases = stage_whatsapp_contact_aliases(&executor, source_key.clone(), pn, lid).await;
                                let names = stage_whatsapp_contact_names(&executor, source_key, full_name, first_name, None).await;
                                if aliases.is_err() || names.is_err() {
                                    crate::commands::log_backend("warn", "[whatsapp] contact metadata persistence failed");
                                }
                            });
                        }
                        Event::GroupUpdate(update) => {
                            if let whatsapp_rust::wacore::stanza::groups::GroupNotificationAction::Subject {
                                subject,
                                ..
                            } = &*update.action
                            {
                                let group_key = update.group_jid.to_string();
                                let title = subject.clone();
                                if group_key.ends_with("@g.us") {
                                    let title_executor = executor.clone();
                                    tauri::async_runtime::spawn(async move {
                                        match persist_whatsapp_group_title(
                                            &title_executor,
                                            group_key.clone(),
                                            title,
                                            true,
                                        )
                                        .await
                                        {
                                            Ok(true) => crate::commands::log_backend(
                                                "info",
                                                "[whatsapp] group subject event result=updated",
                                            ),
                                            Ok(false) => {}
                                            Err(_) => crate::commands::log_backend(
                                                "warn",
                                                "[whatsapp] group subject event result=persistence_failed",
                                            ),
                                        }
                                    });
                                }
                            }
                        }
                        Event::Receipt(receipt) if receipt.source.is_from_me => {
                            let status = match receipt.r#type {
                                whatsapp_rust::wacore::types::presence::ReceiptType::Delivered => Some(WHATSAPP_OUTGOING_STATUS_DELIVERED),
                                whatsapp_rust::wacore::types::presence::ReceiptType::Read
                                | whatsapp_rust::wacore::types::presence::ReceiptType::ReadSelf => Some(WHATSAPP_OUTGOING_STATUS_READ),
                                _ => None,
                            };
                            if let Some(status) = status {
                                let conversation_key = receipt.source.chat.to_string();
                                let sender_key = receipt.source.sender.to_string();
                                let message_ids = receipt.message_ids.iter().map(ToString::to_string).collect();
                                let executor = executor.clone();
                                tauri::async_runtime::spawn(async move {
                                    crate::whatsapp_store::reconcile_outgoing_whatsapp_receipt(
                                        &executor, conversation_key, sender_key, message_ids, status,
                                    ).await;
                                });
                            }
                        }
                        Event::Messages(batch) => {
                            let _ = batch;
                            // The event is only a wake signal. The worker reads
                            // and verifies the durable account-scoped RAW row;
                            // it never depends on this in-memory batch surviving.
                            event_raw_wake.notify_one();
                        }
                        _ => {}
                    }
                }
            })
            .build().await.map_err(|error| {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] client builder failed: {error}"),
                );
                "Não foi possível preparar o cliente WhatsApp Web".to_string()
            });

        let bot = match bot {
            Ok(bot) => bot,
            Err(error) => {
                self.connecting.store(false, Ordering::Release);
                let _ = self.transition(&app, &executor, "error").await;
                return Err(error);
            }
        };
        bot.client().set_skip_history_sync(false);
        if bot.client().skip_history_sync_enabled() {
            self.connecting.store(false, Ordering::Release);
            return Err("A importação de histórico não pode ser ignorada".into());
        }
        let history_client = bot.client();
        let (finished_tx, finished_rx) = tokio::sync::watch::channel(false);
        history_transform::spawn(
            app.clone(),
            executor.clone(),
            backend.clone(),
            history_client.clone(),
            self.clone(),
            history_sync_events.clone(),
            history_cache_config.clone(),
            finished_rx.clone(),
            self.raw_transform_running.clone(),
            self.raw_transform_wake.clone(),
        );
        spawn_scoped_raw_history_scheduler(
            self.clone(),
            executor.clone(),
            history_client.clone(),
            history_sync_events.clone(),
            finished_rx.clone(),
        );
        let mut receiver_finished = finished_rx.clone();
        let (receiver_done_tx, receiver_done_rx) = tokio::sync::watch::channel(false);
        tauri::async_runtime::spawn(async move {
            while !*receiver_finished.borrow() {
                if receiver_finished.changed().await.is_err() {
                    break;
                }
            }
            let _ = receiver_done_tx.send(true);
        });
        let handle = bot.spawn();
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] lifecycle stage=supervisor_spawned attempt={} elapsed_ms={}",
                attempt_id,
                attempt_started.elapsed().as_millis()
            ),
        );
        let client = handle.client();
        *self.bot.lock().unwrap_or_else(|error| error.into_inner()) = Some(ActiveBot {
            client,
            finished: finished_rx,
            receiver_finished: receiver_done_rx,
            cancel_task: None,
            cancel_disconnect_finished: false,
        });
        // History extraction is active; interpretation remains separate.
        let monitor_service = self.clone();
        let monitor_app = app.clone();
        let monitor_executor = executor.clone();
        let monitor_attempt_id = attempt_id.clone();
        tauri::async_runtime::spawn(async move {
            handle.await;
            let _ = finished_tx.send(true);
            if let Err(error) = monitor_service
                .complete_client_attempt(&monitor_attempt_id, || async {
                    monitor_service
                        .transition(&monitor_app, &monitor_executor, "error")
                        .await
                })
                .await
            {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not persist client task failure: {error}"),
                );
            }
        });
        self.connecting.store(false, Ordering::Release);
        Ok(self.snapshot())
    }

    async fn disconnect(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        // A disconnected state can still have a saved pairing after Cancel.
        // Only skip unlink when the backend confirms no paired device.
        if self.snapshot().state == "disconnected" {
            let _lifecycle = self.connection_lifecycle.lock().await;
            if self.snapshot().state == "disconnected" {
                let backend = OntologyWhatsAppBackend::new(executor.clone());
                match backend.has_paired_device().await {
                    Ok(false) => return Ok(self.snapshot()),
                    Ok(true) => {}
                    Err(error) => {
                        let _ = self.transition(&app, &executor, "disconnect_failed").await;
                        let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
                        return Err(error.to_string());
                    }
                }
            }
        }
        let reserved = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            reserve_disconnect(&mut state)?
        };
        if !reserved {
            return Ok(self.snapshot());
        }
        let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
        crate::commands::log_backend("info", "[whatsapp] disconnect stage=reserved");
        let _lifecycle = self.connection_lifecycle.lock().await;
        self.connecting.store(true, Ordering::Release);
        if let Err(error) = self.transition(&app, &executor, "disconnecting").await {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).state = "disconnect_failed".into();
            let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }
        let active_bot = self.bot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut active_bot) = active_bot {
            let stopped = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                active_bot.cancel_shutdown(),
            )
            .await;
            if !matches!(stopped, Ok(Ok(()))) {
                *self.bot.lock().unwrap_or_else(|e| e.into_inner()) = Some(active_bot);
                let _ = self.transition(&app, &executor, "disconnect_failed").await;
                let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
                self.connecting.store(false, Ordering::Release);
                return Err("Não foi possível confirmar o encerramento da conexão".into());
            }
        }
        crate::commands::log_backend("info", "[whatsapp] disconnect stage=client_stopped");
        let backend = OntologyWhatsAppBackend::new(executor.clone());
        let result = async {
            if backend
                .has_paired_device()
                .await
                .map_err(|error| error.to_string())?
            {
                backend
                    .clear_protocol_state()
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = result {
            let _ = self.transition(&app, &executor, "disconnect_failed").await;
            let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disconnect_intent = false;
        let result = self.transition(&app, &executor, "disconnected").await;
        if result.is_err() {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.disconnect_intent = true;
            state.state = "disconnect_failed".into();
            drop(state);
            let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
        }
        self.connecting.store(false, Ordering::Release);
        result?;
        Ok(self.snapshot())
    }

    async fn cancel_connect_attempt(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        let reserved = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            reserve_connection_cancel(&mut state)
        };
        if !reserved {
            return Ok(self.snapshot());
        }
        let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
        crate::commands::log_backend("info", "[whatsapp] cancel stage=reserved");
        let _lifecycle = self.connection_lifecycle.lock().await;
        self.connecting.store(true, Ordering::Release);
        if let Err(error) = self.transition(&app, &executor, "canceling").await {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).state = "cancel_failed".into();
            let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }
        let active_bot = self.bot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut active_bot) = active_bot {
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                active_bot.cancel_shutdown(),
            )
            .await;
            if !matches!(result, Ok(Ok(()))) {
                *self.bot.lock().unwrap_or_else(|e| e.into_inner()) = Some(active_bot);
                crate::commands::log_backend(
                    "warn",
                    "[whatsapp] cancel stage=shutdown_unconfirmed",
                );
                let _ = self.transition(&app, &executor, "cancel_failed").await;
                let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
                self.connecting.store(false, Ordering::Release);
                return Err("Não foi possível confirmar o cancelamento da conexão".into());
            }
        }
        crate::commands::log_backend("info", "[whatsapp] cancel stage=client_stopped");
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel_intent = false;
        let result = self.transition(&app, &executor, "disconnected").await;
        if result.is_err() {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).state = "cancel_failed".into();
            let _ = app.emit("whatsapp:status", self.connection_status_snapshot());
        }
        self.connecting.store(false, Ordering::Release);
        result?;
        Ok(self.snapshot())
    }

    async fn regenerate_qr(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        let _lifecycle = self.connection_lifecycle.lock().await;
        self.regenerate_qr_locked(app, executor).await
    }

    async fn regenerate_qr_locked(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        if self.snapshot().state != "awaiting_qr" {
            return self.connect_locked(app, executor, "connecting").await;
        }
        if self
            .connecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(self.snapshot());
        }
        let active_bot = self
            .bot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(active_bot) = active_bot {
            active_bot.shutdown().await;
        }
        self.transition(&app, &executor, "disconnected").await?;
        self.connecting.store(false, Ordering::Release);
        self.connect_locked(app, executor, "connecting").await
    }
}

async fn handle_official_history_page(
    page: OfficialHistoryPage,
    service: WhatsAppService,
    app: AppHandle,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events_for_handler: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
    history_cache_config: whatsapp_rust::cache_config::CacheConfig,
) -> bool {
    let payload = page.payload.clone();
    let observed_sync_type = payload.sync_type();
    let observed_chunk_order = payload.chunk_order();
    let provider_progress = payload.progress();
    let request_id = payload.peer_data_request_session_id().map(str::to_string);
    if request_id.is_none() && !service.history_recovery_running.load(Ordering::Acquire) {
        if service.snapshot().history_sync.phase != "initial_sync" {
            service.reset_history_rate_window(&app);
        }
        let mut snapshot = service.snapshot().history_sync;
        if snapshot.phase != "initial_sync" {
            snapshot.phase = "initial_sync".into();
            snapshot.state = "processing".into();
        }
        snapshot.progress = provider_progress;
        service.set_history_sync(snapshot.clone());
        let _ = app.emit("whatsapp:history-sync", snapshot);
    }
    crate::commands::log_backend(
        "info",
        &format!(
            "[whatsapp] history sync phase=notification requested={} progress={}",
            request_id.is_some(),
            provider_progress.map_or_else(|| "unknown".to_string(), |value| format!("{value}%"))
        ),
    );
    if let Some(request_id) = request_id.as_ref() {
        let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
            request_id: Some(request_id.clone()),
            processed: false,
            message_count: 0,
            inserted_count: 0,
            succeeded: true,
            oldest_message_anchor: None,
            anchor_conversation: None,
            multiple_conversations: false,
        });
    }
    let history_service = service.clone();
    let app = app.clone();
    let executor = executor.clone();
    let client = client.clone();
    let history_sync_events = history_sync_events_for_handler.clone();
    async move {
        let _sync_guard = history_service.history_sync_lock.lock().await;
        let reimport_page = request_id.is_some()
            && history_service.reimport_active.load(Ordering::Acquire);
        let previous = history_service.snapshot().history_sync;
        let (mut imported_count, mut total_count, mut media_failures_total) =
            if matches!(previous.state.as_str(), "processing" | "interrupted") {
                (previous.imported_count, previous.total_count, previous.media_failures)
            } else {
                (0, 0, 0)
            };
        let recovery_active = history_service
            .history_recovery_running
            .load(Ordering::Acquire);
        let mut reported_progress = if recovery_active {
            Some(progress_percent(imported_count, total_count))
        } else {
            provider_progress
        };
        let imported_before = imported_count;
        let known_total_before_page = total_count.max(imported_count);
        if !reimport_page {
            history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                state: "processing".into(),
                phase: if request_id.is_none() { "initial_sync".into() } else { history_service.snapshot().history_sync.phase },
                progress: reported_progress,
                imported_count,
                total_count,
                media_failures: media_failures_total,
                ..history_service.snapshot().history_sync
            });
            let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
        }
        let count_payload = payload.clone();
        let chunk_total = match tauri::async_runtime::spawn_blocking(move || {
            count_history_messages(count_payload)
        })
        .await
        {
            Ok(Ok(count)) => count,
            Ok(Err(error)) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not count history messages: {error}"),
                );
                0
            }
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] history counter task failed: {error}"),
                );
                0
            }
        };
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] history sync phase=page_received requested={} messages={chunk_total}",
                request_id.is_some()
            ),
        );
        let mut active_history_conversation_key: Option<String> = None;
        let mut oldest_message_anchor: Option<(i64, String, bool)> = None;
        let mut anchor_conversation: Option<String> = None;
        let mut multiple_conversations = false;
        let pending_page_replay = history_service
            .snapshot()
            .history_sync
            .pending_count
            > 0;
        if !reimport_page {
            let mut snapshot = history_service.snapshot().history_sync;
            snapshot.pending_count = pending_count_for_page(
                snapshot.pending_count,
                chunk_total,
            );
            snapshot.active_conversation_label = None;
            snapshot.active_conversation_discovered_count = 0;
            history_service.set_history_sync(snapshot.clone());
            let _ = app.emit("whatsapp:history-sync", snapshot);
        }
        total_count = known_total_before_page.saturating_add(chunk_total);
        let count_local_progress = !reimport_page && (recovery_active || request_id.is_some());
        reported_progress = if count_local_progress {
            Some(progress_percent(imported_count, total_count))
        } else {
            provider_progress
        };
        if !reimport_page {
            history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                state: "processing".into(),
                phase: if request_id.is_none() { "initial_sync".into() } else if recovery_active { "conversation_recovery".into() } else { history_service.snapshot().history_sync.phase },
                progress: reported_progress,
                imported_count,
                total_count,
                media_failures: media_failures_total,
                ..history_service.snapshot().history_sync
            });
            let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
        }
        let deferred_coverage = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
        let coverage_for_processing = deferred_coverage.clone();
        let coverage_for_finalizing = deferred_coverage.clone();
        let initial_anchors = Arc::new(Mutex::new(std::collections::BTreeMap::<String, (WhatsAppRecoveryCheckpoint, bool)>::new()));
        let anchors_for_processing = initial_anchors.clone();
        let anchors_for_finalizing = initial_anchors.clone();
        let bootstraps_started = Arc::new(Mutex::new(Vec::<(String, WhatsAppRecoveryCheckpoint)>::new()));
        let bootstraps_for_finalizing = bootstraps_started.clone();
        let bootstrap_allowed = request_id.is_none() && !reimport_page;
        let mut page_telemetry = HistoryPageTelemetry::default();
        page_telemetry.secret_config = Some(history_cache_config.clone());
        page_telemetry.raw_account = client.pn().and_then(normalized_phone_from_pn_jid);
        let finalizer_telemetry = page_telemetry.clone();
        let finalizer_executor = executor.clone();
        let mut page_accounting = HistoryPageAccounting::default();
        let mut page_batch_index = 0usize;
        let settlement = process_official_history_page_staged_at(
          page.clone(),
          page_telemetry.clone(),
          executor.clone(),
          async |mut receiver| {
        let mut persist_error = None;
        while let Some((mut conversation, messages, statuses)) = receiver.recv().await {
            if messages.iter().any(|message| message.extraction_status != "control") {
                record_page_conversation(&mut anchor_conversation, &mut multiple_conversations, &conversation.key);
            }
            if !statuses.is_empty() {
                if let Err(error) = persist_and_queue_whatsapp_statuses(
                    &executor,
                    &client,
                    statuses,
                ).await {
                    persist_error = Some(error);
                    break;
                }
            }
            if !is_whatsapp_status_feed(&conversation.key) {
                if let Err(error) = defer_history_coverage(&mut conversation, &coverage_for_processing) {
                    persist_error = Some(error);
                    break;
                }
            }
            if messages.is_empty() {
                if !is_whatsapp_status_feed(&conversation.key) {
                    if let Err(error) = persist_whatsapp_batch(&executor, vec![conversation], Vec::new()).await {
                        persist_error = Some(error);
                        break;
                    }
                }
                continue;
            }
            for message in &messages {
                if message.extraction_status == "control" { continue; }
                record_page_conversation(&mut anchor_conversation, &mut multiple_conversations, &message.conversation_key);
                if message.conversation_key != conversation.key { multiple_conversations = true; }
                let Some((message_id, from_me)) =
                    parse_history_message_key(&message.message_key)
                else {
                    continue;
                };
                let candidate = (
                    message.timestamp_seconds.saturating_mul(1000),
                    message_id,
                    from_me,
                );
                if bootstrap_allowed && candidate.0 > 0 && !candidate.1.is_empty() {
                    let mut anchors = anchors_for_processing.lock().unwrap_or_else(|e| e.into_inner());
                    record_bootstrap_anchor(&mut anchors, &conversation.key, candidate.0, &candidate.1, candidate.2);
                }
                if oldest_message_anchor
                    .as_ref()
                    .is_none_or(|current| candidate.0 < current.0)
                {
                    oldest_message_anchor = Some(candidate);
                }
            }
            let conversation_key = conversation.key.clone();
            let conversation_name = conversation.name.clone().or_else(|| {
                messages.iter().find_map(|message| {
                    message.conversation_name.clone()
                })
            });
            let discovered_in_batch = confirmed_history_message_count(
                messages
                    .iter()
                    .map(|message| (message.origin, message.extraction_status.as_str())),
            );
            page_batch_index += 1;
            if !reimport_page {
                let mut snapshot = history_service.snapshot().history_sync;
                if active_history_conversation_key.as_deref()
                    != Some(conversation_key.as_str())
                {
                    active_history_conversation_key =
                        Some(conversation_key.clone());
                    snapshot.active_conversation_discovered_count = 0;
                    snapshot.active_conversation_label = Some(
                        history_conversation_display_label(
                            &conversation_key,
                            conversation_name.as_deref(),
                        ),
                    );
                }
                snapshot.active_conversation_discovered_count = snapshot
                    .active_conversation_discovered_count
                    .saturating_add(discovered_in_batch);
                history_service.set_history_sync(snapshot.clone());
                let _ = app.emit("whatsapp:history-sync", snapshot);
            }
            match persist_and_queue_whatsapp_batch(
                &executor,
                &client,
                vec![conversation],
                messages,
                Some((history_service.clone(), app.clone())),
                history_service.clone(),
                #[cfg(test)] None,
            ).await {
                Ok((persisted, media_failures, confirmed_history_messages, confirmed_message_identities)) => {
                    page_accounting.record_success(confirmed_history_messages, persisted);
                    crate::commands::log_backend("info", &format!(
                        "[whatsapp] history_page_batch trace={} batch={} decoded={} new_commits={} existing_or_updated={} result=ok",
                        page_telemetry.trace, page_batch_index, confirmed_history_messages, persisted,
                        confirmed_history_messages.saturating_sub(persisted)
                    ));
                    imported_count += persisted;
                    media_failures_total += media_failures;
                    if conversation_key.ends_with("@g.us") {
                        request_whatsapp_group_title_sync(
                            history_service.clone(),
                            executor.clone(),
                            client.clone(),
                        );
                    }
                    if !reimport_page {
                        let mut snapshot = history_service.snapshot().history_sync;
                        snapshot.pending_count =
                            pending_after_persisted_batch(
                                snapshot.pending_count,
                                confirmed_history_messages,
                                persisted,
                                pending_page_replay,
                            );
                        history_service.set_history_sync(snapshot);
                    }
                    if !reimport_page && should_record_history_rate(
                        &history_service.snapshot().history_sync.phase,
                        confirmed_history_messages,
                    ) {
                        history_service.record_history_rate(
                            &confirmed_message_identities,
                            &app,
                        );
                    }
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] history sync phase=messages_persisted requested={} persisted={persisted} imported={imported_count}/{total_count}",
                            request_id.is_some()
                        ),
                    );
                    reported_progress = if count_local_progress {
                        Some(progress_percent(imported_count, total_count))
                    } else {
                        provider_progress
                    };
                    if !reimport_page {
        history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                            state: "processing".into(),
                            phase: if request_id.is_none() {
                                "initial_sync".into()
                            } else {
                                history_service.snapshot().history_sync.phase
                            },
                            progress: reported_progress,
                            imported_count,
                            total_count,
                            media_failures: media_failures_total,
                            ..history_service.snapshot().history_sync
                        });
                        let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
                    }
                }
                Err(error) => {
                    page_accounting.record_failure();
                    crate::commands::log_backend("warn", &format!(
                        "[whatsapp] history_page_batch trace={} batch={} decoded={} committed=unknown result=error",
                        page_telemetry.trace, page_batch_index, discovered_in_batch
                    ));
                    crate::commands::log_backend(
                        "error",
                        &format!(
                            "[whatsapp] history batch persistence failed after {imported_count}/{total_count} messages: {error}"
                        ),
                    );
                    persist_error = Some("Falha ao persistir histórico do WhatsApp".to_string());
                }
            }
        }
        persist_error
          },
          |candidate| async move {
            let conversations = std::mem::take(&mut *coverage_for_finalizing.lock().unwrap_or_else(|error| error.into_inner())).into_values().collect();
            let stats = finalizer_telemetry.parse.lock().unwrap_or_else(|error| error.into_inner()).clone();
            if !history_page_authorized(&stats, candidate) { return Err("History page interpretation is inconclusive".into()); }
            persist_whatsapp_batch(&finalizer_executor, conversations, Vec::new()).await?;
            let anchors = std::mem::take(&mut *anchors_for_finalizing.lock().unwrap_or_else(|error| error.into_inner()));
            for (key, (anchor, ambiguous_tie)) in anchors {
                if ambiguous_tie { continue; }
                if begin_bootstrap_checkpoint(&finalizer_executor, key.clone(), anchor.clone()).await? {
                    bootstraps_for_finalizing.lock().unwrap_or_else(|error| error.into_inner()).push((key, anchor));
                }
            }
            Ok(())
          },
          || {},
        ).await;
        let mut succeeded = matches!(settlement, Ok(true));
        if succeeded {
            let started = std::mem::take(&mut *bootstraps_started.lock().unwrap_or_else(|error| error.into_inner()));
            for (key, anchor) in started {
                if let Err(error) = confirm_bootstrap_checkpoint(&executor, key, anchor).await {
                    crate::commands::log_backend("error", &format!("[whatsapp] could not confirm bootstrap checkpoint: {error}"));
                    succeeded = false;
                }
            }
        }
        match settlement {
            Ok(true) => crate::commands::log_backend("info", "[whatsapp] history sync receipt sent to transport; remote acceptance is unknown"),
            Ok(false) => {},
            Err(_) => crate::commands::log_backend("error", "[whatsapp] history sync could not settle batch"),
        }
        if !client.is_connected() {
            succeeded = false;
        }
        if succeeded && !reimport_page {
            let mut snapshot = history_service.snapshot().history_sync;
            snapshot.pending_count = 0;
            history_service.set_history_sync(snapshot);
        }
        if !reimport_page {
            match whatsapp_history_message_count(&executor).await {
                Ok(persisted_history_count) => {
                    imported_count = page_accounting.reconcile(imported_count, persisted_history_count);
                }
                Err(error) => {
                    succeeded = false;
                    crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] could not reconcile persisted history count: {error}"),
                    );
                }
            }
        }
        if request_id.is_some() {
            total_count = history_total_after_page(
                known_total_before_page,
                imported_before,
                imported_count.saturating_sub(imported_before),
            );
        }
        total_count = total_count.max(imported_count);
        if count_local_progress {
            reported_progress = Some(progress_percent(imported_count, total_count));
        }
        let parse_stats = page_telemetry.parse.lock().unwrap_or_else(|error| error.into_inner()).clone();
        crate::commands::log_backend("info", &format!("[whatsapp] history_page_controls trace={} ignored_revocations={}", page_telemetry.trace, parse_stats.ignored_revocations));
        if !parse_stats.missing_content_shapes.is_empty() {
            crate::commands::log_backend("warn", &format!("[whatsapp] history_missing_content_shapes bit_order=key,id,from_me,timestamp,status,payment,photo,reactions,poll,keep,pin,target,addons,protocol masks={:?} masks_overflow={} stub_types={:?} stub_types_overflow={}", parse_stats.missing_content_shapes, parse_stats.missing_content_shapes_overflow, parse_stats.missing_content_stub_types, parse_stats.missing_content_stub_types_overflow));
        }
        if parse_stats.has_unclassified() {
            succeeded = false;
        }
        crate::commands::log_backend("info", &format!(
            "[whatsapp] history_page_summary trace={} counted={} envelopes={} missing_envelope={} missing_content_stub={} missing_content_other={} missing_key={} missing_id={} empty_id={} duplicate_identity={} decoded_messages={} decoded_controls={} decoded_statuses={} skipped_conversations={} new_commits_known={} existing_or_updated={} failed_batches={} partial_commits_unknown={} reconciliation_increase={} succeeded={}",
            page_telemetry.trace, chunk_total, parse_stats.envelopes, parse_stats.missing_envelope, parse_stats.missing_content_stub, parse_stats.missing_content_other, parse_stats.missing_key, parse_stats.missing_id, parse_stats.empty_id, parse_stats.duplicate_identity, parse_stats.decoded_messages, parse_stats.decoded_controls, parse_stats.decoded_statuses, parse_stats.skipped_conversations, page_accounting.new_commits_known, page_accounting.existing_or_updated, page_accounting.failed_batches, page_accounting.unknown_commits_in_failed_batches, page_accounting.reconciliation_increase, succeeded
        ));
        let state = if !client.is_connected() {
            "interrupted"
        } else if !succeeded {
            "error"
        } else if request_id.is_some()
            || history_service
                .history_recovery_running
                .load(Ordering::Acquire)
        {
            "processing"
        } else if provider_progress.is_some_and(|value| value < 100) {
            "processing"
        } else {
            "completed"
        };
        if !reimport_page {
            let initial_sync_complete = initial_sync_terminal(
                request_id.as_deref(),
                provider_progress,
                succeeded,
            );
            let previous_snapshot = history_service.snapshot().history_sync;
            history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                state: if initial_sync_complete { "processing" } else { state }.into(),
                phase: if initial_sync_complete {
                    "conversation_recovery".into()
                } else if request_id.is_none() {
                    "initial_sync".into()
                } else if history_service.history_recovery_running.load(Ordering::Acquire) {
                    "conversation_recovery".into()
                } else {
                    history_service.snapshot().history_sync.phase
                },
                progress: reported_progress,
                imported_count,
                total_count,
                pending_count: previous_snapshot.pending_count,
                media_failures: media_failures_total,
                messages_per_minute: if initial_sync_complete {
                    None
                } else {
                    previous_snapshot.messages_per_minute
                },
                rate_window_seconds: HISTORY_RATE_WINDOW.as_secs(),
                rate_status: if initial_sync_complete {
                    "idle".into()
                } else {
                    previous_snapshot.rate_status
                },
                active_conversation_label: if initial_sync_complete {
                    None
                } else {
                    previous_snapshot.active_conversation_label
                },
                active_conversation_discovered_count: if initial_sync_complete {
                    0
                } else {
                    previous_snapshot.active_conversation_discovered_count
                },
            });
            let current = history_service.snapshot().history_sync;
            crate::commands::log_backend(
                if current.state == "completed" { "info" } else { "warn" },
                &format!(
                    "[whatsapp] history sync phase=page_completed state={} sync_phase={} requested={} imported={imported_count}/{total_count}",
                    current.state,
                    current.phase,
                    request_id.is_some()
                ),
            );
            let _ = persist_history_sync(&executor, &history_service.snapshot().history_sync).await;
            let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
            if initial_sync_complete {
                spawn_whatsapp_history_recovery(
                    history_service.clone(),
                    app.clone(),
                    executor.clone(),
                    client.clone(),
                    history_sync_events.clone(),
                );
            }
        }
        let (correlation, correlation_lookup_us) = match (request_id.as_ref().filter(|id| !id.is_empty()), anchor_conversation.as_ref(), multiple_conversations) {
            (None, _, _) => ("absent", None),
            (Some(id), Some(conversation), false) => {
                let started = Instant::now();
                let result = crate::whatsapp_store::history_response_is_candidate(&executor, id.clone(), conversation.clone()).await;
                (match result { Ok(true) => "exact_candidate", Ok(false) => "unmatched", Err(_) => "unknown" }, Some(started.elapsed().as_micros()))
            },
            _ => ("unknown", None),
        };
        // The official hook owns protocol receipts. This worker reports only
        // local durable processing; it cannot claim or infer a transport ACK.
        let settlement_status = match &settlement {
            Ok(true) => "local_raw_capture_settled",
            Ok(false) => "local_raw_capture_pending",
            Err(_) => "local_raw_capture_settlement_unknown",
        };
        let persistence_status = if page_accounting.failed_batches > 0 {
            "failed"
        } else {
            match &settlement {
                Ok(true) => "local_processing_persisted",
                Ok(false) => "local_processing_incomplete",
                Err(_) => "local_processing_unknown",
            }
        };
        crate::commands::log_backend("info", &history_observation_line(&page_telemetry.trace, observed_sync_type, observed_chunk_order, provider_progress, &parse_stats, chunk_total, &page_accounting, persistence_status, settlement_status, correlation, correlation_lookup_us));
        if request_id.is_some() {
            let _ = history_sync_events.send(HistorySyncPageResult {
                request_id,
                processed: true,
                message_count: chunk_total,
                inserted_count: page_accounting.new_commits_known,
                succeeded,
                oldest_message_anchor,
                anchor_conversation,
                multiple_conversations,
            });
        }
        matches!(settlement, Ok(true))
    }.await
}

async fn run_raw_history_recovery(
    service: &WhatsAppService,
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    events: &tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) -> Result<bool, String> {
    let mut wake = events.subscribe();
    let phone = client
        .pn()
        .and_then(normalized_phone_from_pn_jid)
        .ok_or("Authenticated WhatsApp account unavailable for history recovery")?;
    let scope = crate::whatsapp_store::ensure_whatsapp_import_scope(executor, &phone).await?;
    let mut cursor = None;
    let mut snapshot = None;
    loop {
        // The previous history scan has already released its SQLite snapshot.
        executor.yield_to_wal_maintenance().await;
        let page =
            crate::whatsapp_raw_recovery::recovery_page(executor, scope.clone(), snapshot, cursor)
                .await?;
        if !page.points.is_empty() || page.inconclusive_count > 0 {
            break;
        }
        snapshot = Some(page.snapshot_tx);
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(false);
        }
    }

    crate::commands::log_backend("info", "[whatsapp] starting scoped RAW history recovery");
    let (mut fresh_cursor, mut fresh_snapshot) = (None, None);
    let (mut retry_cursor, mut retry_snapshot) = (None, None);
    let mut next_retry_at = tokio::time::Instant::now();
    let mut retry_first = false;
    loop {
        if !client.is_connected() || service.snapshot().state != "connected" {
            return Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.into());
        }
        let (mut sent, mut pending) = (0usize, 0usize);
        let retry_due = tokio::time::Instant::now() >= next_retry_at;
        if retry_due && retry_first {
            executor.yield_to_wal_maintenance().await;
            let retry = crate::whatsapp_raw_recovery::retry_backlog_page(
                executor,
                client,
                scope.clone(),
                retry_snapshot,
                retry_cursor,
            )
            .await?;
            sent += retry.sent;
            pending += retry.waiting_or_inconclusive;
            retry_cursor = retry.next_cursor;
            retry_snapshot = retry_cursor.as_ref().map(|_| retry.snapshot_tx);
        }
        loop {
            executor.yield_to_wal_maintenance().await;
            let fresh = crate::whatsapp_raw_recovery::schedule_page(
                executor,
                client,
                scope.clone(),
                fresh_snapshot,
                fresh_cursor,
            )
            .await?;
            sent += fresh.sent;
            pending += fresh.waiting_or_inconclusive;
            fresh_cursor = fresh.next_cursor;
            fresh_snapshot = fresh_cursor.as_ref().map(|_| fresh.snapshot_tx);
            if fresh_cursor.is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
        if retry_due && !retry_first {
            executor.yield_to_wal_maintenance().await;
            let retry = crate::whatsapp_raw_recovery::retry_backlog_page(
                executor,
                client,
                scope.clone(),
                retry_snapshot,
                retry_cursor,
            )
            .await?;
            sent += retry.sent;
            pending += retry.waiting_or_inconclusive;
            retry_cursor = retry.next_cursor;
            retry_snapshot = retry_cursor.as_ref().map(|_| retry.snapshot_tx);
        }
        if retry_due {
            retry_first = !retry_first;
            next_retry_at = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        }
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] RAW history recovery pass: sent={sent} waiting_or_inconclusive={pending}"
            ),
        );
        tokio::select! {
            _ = tokio::time::sleep_until(next_retry_at) => {},
            _ = wake.recv() => {},
        }
    }
}

fn spawn_scoped_raw_history_scheduler(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
    mut finished: tokio::sync::watch::Receiver<bool>,
) {
    if !service.claim_history_recovery() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let _guard = WhatsAppHistoryRecoveryReset(service.history_recovery_running.clone());
        loop {
            if *finished.borrow() {
                break;
            }
            if client.is_connected() && service.snapshot().state == "connected" {
                tokio::select! {
                    result = run_raw_history_recovery(&service, &executor, &client, &events) => {
                        if result.is_err() { crate::commands::log_backend("warn", "[whatsapp] RAW history scheduler remains inconclusive"); }
                    },
                    changed = finished.changed() => { if changed.is_err() || *finished.borrow() { break; } },
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {},
                changed = finished.changed() => { if changed.is_err() || *finished.borrow() { break; } },
            }
        }
    });
}

fn spawn_whatsapp_history_recovery(
    service: WhatsAppService,
    app: AppHandle,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if client.history_processing_paused() {
        return;
    }
    if !service.claim_history_recovery() {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let _recovery_reset =
            WhatsAppHistoryRecoveryReset(service.history_recovery_running.clone());
        let result = async {
            let mut snapshot = service.snapshot().history_sync;
            if !should_resume_history_recovery(&snapshot) {
                return Ok::<(), String>(());
            }

            if run_raw_history_recovery(&service, &executor, &client, &history_sync_events).await? {
                return Ok(());
            }

            if snapshot.state == "waiting_for_whatsapp" {
                let capacity = crate::whatsapp_store::history_request_capacity_reached(&executor).await;
                if !waiting_history_may_resume(&snapshot, &capacity) {
                    crate::commands::log_backend("warn", "[whatsapp] history recovery remains waiting; capacity full or unavailable");
                    return Ok(());
                }
            }

            snapshot.state = "processing".into();
            snapshot.phase = "conversation_recovery".into();
            snapshot.active_conversation_label = None;
            snapshot.progress = Some(progress_percent(snapshot.imported_count, snapshot.total_count));
            service.set_history_sync(snapshot.clone());
            service.reset_history_rate_window(&app);
            snapshot = service.snapshot().history_sync;
            persist_history_sync(&executor, &snapshot).await?;
            let _ = app.emit("whatsapp:history-sync", snapshot);

            let mut unanswered_history_page = false;
            let capacity_reached = Arc::new(AtomicBool::new(crate::whatsapp_store::history_request_capacity_reached(&executor).await?));
            let scheduling_error = Arc::new(AtomicBool::new(false));
            let mut wake_events = history_sync_events.subscribe();
            loop {
            while let Ok(event) = wake_events.try_recv() {
                if event.request_id.is_none() && !event.succeeded { return Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.to_string()); }
            }
            let cursor = crate::whatsapp_store::history_fairness_cursor(&executor).await?;
            let mut fresh_candidates = Vec::new();
            let mut retry_candidates = Vec::new();
            let mut observed_points = 0usize;
            let mut plan_errors = 0usize;
            let mut prepared_due = 0usize;
            let capacity_before = capacity_reached.load(Ordering::Acquire);
            let mut next_delay: Option<std::time::Duration> = None;
            let mut page_cursor = None;
            let mut page_snapshot = None;
            loop {
              let page = whatsapp_history_recovery_page(&executor, page_snapshot, page_cursor).await?;
              page_snapshot = Some(page.snapshot_tx);
              page_cursor = page.next_cursor;
            for point in page.points {
                observed_points += 1;
                let checkpoint = WhatsAppRecoveryCheckpoint {
                    message_id: point.oldest_message_id.clone(),
                    timestamp_ms: point.oldest_message_timestamp_ms,
                    from_me: point.oldest_message_from_me,
                    state: if point.legacy_revalidation { WhatsAppRecoveryCheckpointState::LegacyRevalidation } else if point.checkpoint_pending { WhatsAppRecoveryCheckpointState::Pending } else { WhatsAppRecoveryCheckpointState::Confirmed },
                };
                let mut plan = match crate::whatsapp_store::history_retry_plan(&executor, point.conversation_key.clone(), checkpoint.clone()).await {
                    Ok(plan) => plan, Err(_) => { plan_errors += 1; unanswered_history_page = true; continue; }
                };
                if let crate::whatsapp_store::HistoryRetryPlan::NeedsResponseDeadline { request_iri } = plan {
                    if crate::whatsapp_store::ensure_history_response_deadlines(&executor, point.conversation_key.clone(), request_iri, checkpoint.clone()).await.is_err() { unanswered_history_page = true; continue; }
                    plan = match crate::whatsapp_store::history_retry_plan(&executor, point.conversation_key.clone(), checkpoint.clone()).await { Ok(plan) => plan, Err(_) => { unanswered_history_page = true; continue; } };
                }
                let eligible = match &plan {
                    crate::whatsapp_store::HistoryRetryPlan::Initial | crate::whatsapp_store::HistoryRetryPlan::Prepare { .. } => !capacity_before,
                    crate::whatsapp_store::HistoryRetryPlan::Prepared { not_before, .. } => {
                        let delay = history_delay_until(&not_before)?;
                        if delay.is_zero() { prepared_due += 1; true } else { next_delay = Some(next_delay.map_or(delay, |old| old.min(delay))); false }
                    },
                    crate::whatsapp_store::HistoryRetryPlan::WaitResponse { until } => {
                        let delay = history_delay_until(&until)?;
                        next_delay = Some(next_delay.map_or(delay, |old| old.min(delay)));
                        false
                    },
                    _ => { unanswered_history_page = true; false },
                };
                if eligible {
                    let key = crate::whatsapp_store::stable_iri("WhatsAppConversation", &point.conversation_key);
                    let candidates = if matches!(plan, crate::whatsapp_store::HistoryRetryPlan::Prepared { .. }) { &mut retry_candidates } else { &mut fresh_candidates };
                    push_history_candidate(candidates, (key, point, checkpoint, plan), cursor.as_deref(), |item| item.0.clone());
                }
            }
              if page_cursor.is_none() { break; }
            }
            let mut candidates = balance_history_candidates(fresh_candidates, retry_candidates);
            history_round_robin(&mut candidates, cursor.as_deref(), |item| item.0.clone());
            let selected_prepared = candidates.iter().filter(|item| matches!(item.3, crate::whatsapp_store::HistoryRetryPlan::Prepared { .. })).count();
            crate::commands::log_backend("info", &format!("[whatsapp] history_scheduler_scan points={} plan_errors={} prepared_due={} selected_prepared={} selected_total={}", observed_points, plan_errors, prepared_due, selected_prepared, candidates.len()));
            let mut ready = Vec::new();
            let mut prepared_any = false;
            for (_, point, checkpoint, plan) in candidates {
                let mut pending = checkpoint.clone();
                if !point.legacy_revalidation { pending.state = WhatsAppRecoveryCheckpointState::Pending; }
                if checkpoint.state == WhatsAppRecoveryCheckpointState::Confirmed {
                    if update_recovery_checkpoint(&executor, point.conversation_key.clone(), checkpoint, pending.clone()).await.is_err() { unanswered_history_page = true; continue; }
                }
                let send = match plan {
                    crate::whatsapp_store::HistoryRetryPlan::Initial => Some(HistoryScheduledSend::Initial),
                    crate::whatsapp_store::HistoryRetryPlan::Prepared { attempt_iri, id, .. } => Some(HistoryScheduledSend::Retry { attempt_iri, id }),
                    crate::whatsapp_store::HistoryRetryPlan::Prepare { request_iri } => {
                        let jitter = Uuid::new_v4().as_u128() as u16;
                        let mut prepared = Err(crate::whatsapp_store::HISTORY_REQUEST_ID_COLLISION.to_string());
                        for _ in 0..8 {
                            prepared = crate::whatsapp_store::prepare_history_retry(&executor, point.conversation_key.clone(), request_iri.clone(), pending.clone(), client.generate_message_id().to_string(), jitter).await;
                            if !matches!(&prepared, Err(error) if error == crate::whatsapp_store::HISTORY_REQUEST_ID_COLLISION) { break; }
                        }
                        match prepared {
                            Ok(attempt) => { let delay = history_delay_until(&attempt.not_before)?; next_delay = Some(next_delay.map_or(delay, |old| old.min(delay))); prepared_any = true; },
                            Err(error) => { if error == crate::whatsapp_store::HISTORY_REQUEST_CAP { capacity_reached.store(true, Ordering::Release); } unanswered_history_page = true; }
                        }
                        None
                    },
                    _ => None,
                };
                if let Some(send) = send {
                    if Jid::from_str(&point.conversation_key).is_err() { unanswered_history_page = true; continue; }
                    let admitted = match send {
                        HistoryScheduledSend::Initial => admit_history_request(&executor, &point.conversation_key, pending.clone(), &mut || client.generate_message_id().to_string(), true).await.map(|id| (id, None)),
                        HistoryScheduledSend::Retry { attempt_iri, id } => {
                            crate::whatsapp_store::mark_history_retry_sending(&executor, point.conversation_key.clone(), pending.clone(), attempt_iri.clone(), id.clone()).await.map(|()| (id, Some(attempt_iri)))
                        },
                    };
                    match admitted {
                        Ok((id, attempt)) => ready.push((point, pending, id, attempt)),
                        Err(error) => {
                            if error == crate::whatsapp_store::HISTORY_REQUEST_CAP { capacity_reached.store(true, Ordering::Release); }
                            else { scheduling_error.store(true, Ordering::Release); }
                            unanswered_history_page = true;
                        },
                    }
                }
            }
            if ready.is_empty() {
                if !capacity_before && capacity_reached.load(Ordering::Acquire) { continue; }
                if prepared_any { continue; }
                let Some(delay) = next_delay else { break; };
                tokio::select! {
                    _ = tokio::time::sleep(delay.max(std::time::Duration::from_millis(10))) => {},
                    result = wake_events.recv() => match result {
                        Ok(response) if response.request_id.is_none() && !response.succeeded => return Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.to_string()),
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        _ => {},
                    }
                }
                continue;
            }
              let jobs = futures_util::stream::iter(ready).map(|(initial_point, pending, request_id, attempt)| {
                let service = service.clone();
                let app = app.clone();
                let executor = executor.clone();
                let client = client.clone();
                let history_sync_events = history_sync_events.clone();
                let capacity_reached = capacity_reached.clone();
                let scheduling_error = scheduling_error.clone();
                async move {
                let point = initial_point;
                let mut send = Some((request_id, attempt));
                loop {
                    let mut progress = service.snapshot().history_sync;
                    progress.active_conversation_label = None;
                    progress.active_conversation_discovered_count = 0;
                    service.set_history_sync(progress.clone());
                    let _ = app.emit("whatsapp:history-sync", progress);
                    let jid = match Jid::from_str(&point.conversation_key) {
                        Ok(jid) => jid,
                        Err(_) => { crate::commands::log_backend("warn", "[whatsapp] invalid conversation identifier; revalidation inconclusive"); return Ok::<bool, String>(true); }
                    };
                    let mut responses = history_sync_events.subscribe();
                    let Some((request_id, attempt)) = send.take() else { break; };
                    let anchor = crate::whatsapp_store::stable_iri("HistoryAnchorLog", &format!("{}:{}:{}", pending.message_id, pending.timestamp_ms, pending.from_me));
                    let request = crate::whatsapp_store::stable_iri("HistoryRequestLog", &request_id);
                    if let Some(attempt) = &attempt { crate::commands::log_backend("info", &format!("[whatsapp] history_retry_send phase=admitted attempt={} request={} anchor={}", attempt, request, anchor)); }
                    let request_id_typed = match whatsapp_rust::MessageId::new(&request_id) {
                        Ok(id) => id,
                        Err(_) => { crate::commands::log_backend("warn", "[whatsapp] invalid history request identifier; conversation remains inconclusive"); break; }
                    };
                    let sent = client.fetch_message_history_with_id(&jid, &point.oldest_message_id, point.oldest_message_from_me, point.oldest_message_timestamp_ms, HISTORY_RECOVERY_PAGE_SIZE, &request_id_typed).await
                        .map(|()| request_id.clone()).map_err(|_| "History request delivery is uncertain; durable reservation retained".to_string());
                    if let Some(attempt) = &attempt { crate::commands::log_backend(if sent.is_ok() { "info" } else { "warn" }, &format!("[whatsapp] history_retry_send phase={} attempt={} request={} anchor={}", if sent.is_ok() { "transport_returned" } else { "transport_error" }, attempt, request, anchor)); }
                    let _request_id = match sent {
                            Ok(request_id) => request_id,
                            Err(error) => {
                                if error == crate::whatsapp_store::HISTORY_REQUEST_CAP { capacity_reached.store(true, Ordering::Release); }
                                else if error != "History request delivery is uncertain; durable reservation retained" { scheduling_error.store(true, Ordering::Release); }
                                crate::commands::log_backend("warn", "[whatsapp] history request not sent; conversation remains inconclusive");
                                break;
                            }
                        };
                    crate::commands::log_backend(
                        "info",
                        "[whatsapp] history recovery phase=requested",
                    );

                    let response_received = tokio::time::timeout(
                        HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT,
                        async {
                            loop {
                                match responses.recv().await {
                                    Ok(response) if response.request_id.is_some() => {
                                        if matches!(crate::whatsapp_store::history_response_is_candidate(&executor, response.request_id.clone().unwrap_or_default(), point.conversation_key.clone()).await, Ok(true)) { break Ok(response); }
                                    }
                                    Ok(response)
                                        if response.request_id.is_none() && !response.succeeded =>
                                    {
                                        break Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.to_string());
                                    }
                                    Ok(_) => {}
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                        break Err(format!(
                                            "A retomada perdeu {skipped} notificações de histórico"
                                        ));
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                        break Err("O canal de eventos do histórico foi encerrado".into());
                                    }
                                }
                            }
                        },
                    )
                    .await;
                    let response_received = match response_received {
                        Err(_) => {
                            crate::commands::log_backend(
                                "warn",
                                "[whatsapp] no history page response; continuing with other conversations",
                            );
                            break;
                        }
                        Ok(Err(error)) => return Err(error),
                        Ok(Ok(response)) => response,
                    };
                    let response = if response_received.processed {
                        response_received
                    } else {
                        let waiting_id = response_received.request_id.clone();
                        let processed = tokio::time::timeout(HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT, async {
                          loop {
                            match responses.recv().await {
                                Ok(response) if is_processed_history_delivery(&response, waiting_id.as_deref()) => {
                                    if matches!(crate::whatsapp_store::history_response_is_candidate(&executor, response.request_id.clone().unwrap_or_default(), point.conversation_key.clone()).await, Ok(true)) { break Ok(response); }
                                }
                                Ok(response)
                                    if response.request_id.is_none() && !response.succeeded =>
                                {
                                    break Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.to_string());
                                }
                                Ok(_) => {}
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                    break Err(format!(
                                        "A retomada perdeu {skipped} notificações de histórico"
                                    ));
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                    break Err("O canal de eventos do histórico foi encerrado".to_string());
                                }
                            }
                          }
                        }).await;
                        match processed {
                            Ok(Ok(response)) => response,
                            Ok(Err(error)) => return Err(error),
                            Err(_) => {
                                crate::commands::log_backend("warn", "[whatsapp] history page processing timed out; durable reservation remains unresolved");
                                break;
                            }
                        }
                    };
                    if !response.succeeded {
                        crate::commands::log_backend("warn", "[whatsapp] history page did not complete; conversation remains inconclusive");
                        break;
                    }
                    let response_id = response.request_id.clone().unwrap_or_default();
                    if !matches!(crate::whatsapp_store::history_response_is_candidate(&executor, response_id.clone(), point.conversation_key.clone()).await, Ok(true)) {
                        crate::commands::log_backend("warn", "[whatsapp] history response has no unique matching durable reservation; request remains inconclusive");
                        break;
                    }
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] history recovery phase=page_received messages={} inserted={}",
                            response.message_count,
                            response.inserted_count
                        ),
                    );
                    if response.message_count == 0 {
                        break;
                    }
                    if !page_anchor_matches_conversation(&response, &point.conversation_key, &response_id) {
                        crate::commands::log_backend("warn", "[whatsapp] history page does not identify exactly the requested conversation; checkpoint remains inconclusive");
                        break;
                    }
                    crate::commands::log_backend("warn", "[whatsapp] history page persisted; request termination remains unverified and checkpoint is retained");
                    break;
                }
                Ok::<bool, String>(true)
                }
              });
              let mut jobs = Box::pin(bounded_history_jobs(jobs));
              while let Some(result) = jobs.next().await { unanswered_history_page |= result?; }
              if scheduling_error.load(Ordering::Acquire) { break; }
            }

            let mut final_snapshot = service.snapshot().history_sync;
            if unanswered_history_page { crate::commands::log_backend("warn", "[whatsapp] some history requests did not complete; coverage remains inconclusive"); }
            let coverage = whatsapp_history_coverage_summary(&executor).await?;
            let recovery_complete = history_recovery_is_complete(&final_snapshot, coverage, unanswered_history_page);
            final_snapshot.state = if recovery_complete {
                "completed"
            } else if capacity_reached.load(Ordering::Acquire) {
                "waiting_for_whatsapp"
            } else {
                "incomplete"
            }
            .into();
            final_snapshot.phase = if recovery_complete {
                "idle".into()
            } else {
                "conversation_recovery".into()
            };
            final_snapshot.progress = None;
            final_snapshot.active_conversation_label = None;
            final_snapshot.active_conversation_discovered_count = 0;
            service.set_history_sync(final_snapshot.clone());
            persist_history_sync(&executor, &final_snapshot).await?;
            let _ = app.emit("whatsapp:history-sync", final_snapshot.clone());
            crate::commands::log_backend(
                "info",
                &format!(
                    "[whatsapp] history recovery pass finished; {} unique messages are persisted; coverage discovered={} exhausted={} no_access={} pending_with_anchor={} pending_without_anchor={} complete={}",
                    final_snapshot.imported_count,
                    coverage.discovered,
                    coverage.exhausted,
                    coverage.no_access,
                    coverage.pending_with_anchor,
                    coverage.pending_without_anchor,
                    recovery_complete
                ),
            );
            Ok::<(), String>(())
        }
        .await;

        let error_text = result.as_ref().err().map(String::as_str);
        let retry_automatically =
            should_retry_history_recovery_after_error(error_text, &service.snapshot().state);
        let retry_after_no_response = error_text == Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR);
        if let Err(error) = result {
            let mut snapshot = service.snapshot().history_sync;
            snapshot.active_conversation_label = None;
            snapshot.active_conversation_discovered_count = 0;
            snapshot.state = if retry_automatically {
                "interrupted".into()
            } else {
                "error".into()
            };
            service.set_history_sync(snapshot.clone());
            let _ = persist_history_sync(&executor, &snapshot).await;
            let _ = app.emit("whatsapp:history-sync", snapshot);
            crate::commands::log_backend(
                if retry_automatically { "warn" } else { "error" },
                &format!("[whatsapp] automatic history recovery failed: {error}"),
            );
        }
        drop(_recovery_reset);

        // A reconnect can arrive while the failed recovery is still persisting its
        // terminal state. In that ordering the Connected handler sees the guard set
        // and skips recovery, so retry once the previous attempt has fully released it.
        if retry_automatically && service.snapshot().state == "connected" {
            if retry_after_no_response {
                tokio::time::sleep(HISTORY_RECOVERY_RETRY_DELAY).await;
            }
            if service.snapshot().state == "connected"
                && should_resume_history_recovery(&service.snapshot().history_sync)
            {
                spawn_whatsapp_history_recovery(
                    service,
                    app,
                    executor,
                    client,
                    history_sync_events,
                );
            }
        } else if service.snapshot().state == "connected" {
            spawn_whatsapp_reimport_worker(service, executor, client, history_sync_events);
        }
    });
}

fn can_start_legacy_status_migration(snapshot: &WhatsAppHistorySyncSnapshot) -> bool {
    snapshot.state == "completed" && snapshot.phase == "idle" && snapshot.pending_count == 0
}

fn spawn_whatsapp_reimport_worker(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if client.history_processing_paused() {
        return;
    }
    if matches!(
        service.snapshot().history_sync.phase.as_str(),
        "initial_sync" | "conversation_recovery"
    ) {
        return;
    }
    if service
        .reimport_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if can_start_legacy_status_migration(&service.snapshot().history_sync) {
            loop {
                if !can_start_legacy_status_migration(&service.snapshot().history_sync) {
                    break;
                }
                let page = match executor
                    .write(|conn| {
                        crate::owl::with_transaction(conn, |conn| {
                            let page = migrate_legacy_status_page(conn, 100)?;
                            serde_json::to_string(&page).map_err(|error| error.to_string())
                        })
                    })
                    .await
                {
                    Ok(json) => match serde_json::from_str::<
                        crate::whatsapp_store::LegacyStatusMigrationPage,
                    >(&json)
                    {
                        Ok(page) => page,
                        Err(error) => {
                            crate::commands::log_backend(
                                "error",
                                &format!("[whatsapp] invalid Status migration result: {error}"),
                            );
                            break;
                        }
                    },
                    Err(error) => {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] Status migration page failed: {error}"),
                        );
                        break;
                    }
                };
                if let Some(reference) = page.blocked_by {
                    crate::commands::log_backend(
                        "warn",
                        &format!(
                            "[whatsapp] Status migration safely retained legacy wrapper due to reference {reference}"
                        ),
                    );
                    break;
                }
                if page.converted > 0 {
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] migrated {} legacy Status records",
                            page.converted
                        ),
                    );
                }
                if page.complete {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
        let mut excluded_targets = std::collections::HashSet::new();
        let mut recovery_deferred = false;
        loop {
            if !client.is_connected() || service.history_recovery_is_active() {
                recovery_deferred = service.history_recovery_is_active();
                break;
            }
            let points =
                match whatsapp_reimport_points(&executor, excluded_targets.clone(), None).await {
                    Ok(points) => points,
                    Err(error) => {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] could not load durable reimport queue: {error}"),
                        );
                        break;
                    }
                };
            if points.is_empty() {
                break;
            }
            let mut transient_failure = false;
            for point in points {
                if service.history_recovery_is_active() {
                    recovery_deferred = true;
                    break;
                }
                if point.media_pending {
                    match retry_stored_whatsapp_media(
                        &executor,
                        &client,
                        point.target_message_iri.clone(),
                    )
                    .await
                    {
                        Ok(true) => {
                            excluded_targets.insert(point.target_message_iri);
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            crate::commands::log_backend(
                                "warn",
                                &format!(
                                    "[whatsapp] raw media retry failed; item remains queued: {error}"
                                ),
                            );
                            excluded_targets.insert(point.target_message_iri);
                            transient_failure = true;
                            break;
                        }
                    }
                }
                if point.anchor_message_id.is_none()
                    || point.anchor_from_me.is_none()
                    || point.anchor_timestamp_ms.is_none()
                {
                    if point.content_pending {
                        if let Err(error) = set_whatsapp_extraction_status(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_no_newer_anchor",
                        )
                        .await
                        {
                            crate::commands::log_backend(
                                "error",
                                &format!(
                                    "[whatsapp] could not record unavailable message reimport: {error}"
                                ),
                            );
                        }
                    }
                    if point.media_pending {
                        let _ = set_whatsapp_media_status_by_iri(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_no_newer_anchor",
                        )
                        .await;
                    }
                    excluded_targets.insert(point.target_message_iri);
                    continue;
                }
                let jid = match Jid::from_str(&point.conversation_key) {
                    Ok(jid) => jid,
                    Err(error) => {
                        set_whatsapp_extraction_status(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_invalid_conversation",
                        )
                        .await
                        .ok();
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] invalid conversation in reimport queue: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        continue;
                    }
                };
                let mut responses = history_sync_events.subscribe();
                if point.media_pending {
                    if let Err(error) =
                        prepare_whatsapp_media_reimport(&executor, point.target_message_iri.clone())
                            .await
                    {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] could not mark media reimport attempt: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                }
                service.reimport_active.store(true, Ordering::Release);
                let request_id = fetch_history_with_reservation(
                    &executor,
                    &client,
                    &point.conversation_key,
                    &jid,
                    point.anchor_message_id.as_deref().unwrap_or_default(),
                    point.anchor_from_me.unwrap_or_default(),
                    point.anchor_timestamp_ms.unwrap_or_default(),
                    25,
                )
                .await;
                let request_id = match request_id {
                    Ok(request_id) => request_id,
                    Err(error) => {
                        service.reimport_active.store(false, Ordering::Release);
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] durable message reimport request failed: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                };
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[whatsapp] requested history page to repair incomplete message {}",
                        point.target_message_iri
                    ),
                );
                let page = tokio::time::timeout(HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT, async {
                    loop {
                        match responses.recv().await {
                            Ok(response)
                                if response.request_id.as_deref() == Some(request_id.as_str())
                                    && response.processed =>
                            {
                                break Ok(response);
                            }
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                break Err(format!(
                                    "reimport page stream lagged by {skipped} events"
                                ));
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                break Err("reimport page stream closed".into());
                            }
                        }
                    }
                })
                .await;
                service.reimport_active.store(false, Ordering::Release);
                match page {
                    Ok(Ok(response)) if response.succeeded => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        let (content_pending, media_pending) = whatsapp_reimport_target_state(
                            &executor,
                            point.target_message_iri.clone(),
                        )
                        .await
                        .unwrap_or((true, false));
                        if content_pending {
                            let _ = set_whatsapp_extraction_status(
                                &executor,
                                point.target_message_iri.clone(),
                                "unavailable_not_returned_by_history",
                            )
                            .await;
                        }
                        if content_pending || media_pending {
                            excluded_targets.insert(point.target_message_iri);
                        }
                    }
                    Ok(Ok(_)) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        excluded_targets.insert(point.target_message_iri);
                    }
                    Ok(Err(error)) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] message reimport page failed: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                    Err(_) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] no response to message reimport page; item remains queued",
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                }
                tokio::task::yield_now().await;
            }
            if transient_failure || recovery_deferred {
                break;
            }
        }
        if client.is_connected() && !service.history_recovery_is_active() {
            match pending_whatsapp_status_media_retries(&executor).await {
                Ok(statuses) => {
                    for status_iri in statuses {
                        if !client.is_connected() {
                            break;
                        }
                        if let Err(error) =
                            retry_stored_whatsapp_status_media(&executor, &client, status_iri).await
                        {
                            crate::commands::log_backend(
                                "warn",
                                &format!("[whatsapp] status media retry deferred: {error}"),
                            );
                        }
                        tokio::task::yield_now().await;
                    }
                }
                Err(error) => crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not read status media retry queue: {error}"),
                ),
            }
        }
        service.reimport_active.store(false, Ordering::Release);
        service.reimport_running.store(false, Ordering::Release);
        if service.snapshot().state == "connected" && !recovery_deferred {
            crate::commands::log_backend(
                "info",
                "[whatsapp] reimport pass finished; retryable items wait for a new connection or targeted history page",
            );
            schedule_whatsapp_media_retry(service, executor, client, history_sync_events);
        }
    });
}

fn schedule_whatsapp_media_retry(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if matches!(
        service.snapshot().history_sync.phase.as_str(),
        "initial_sync" | "conversation_recovery"
    ) {
        return;
    }
    if service
        .media_retry_scheduler_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let delay = match whatsapp_next_media_retry_delay(&executor).await {
            Ok(Some(delay)) => delay,
            Ok(None) => {
                service
                    .media_retry_scheduler_running
                    .store(false, Ordering::Release);
                return;
            }
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not schedule durable media retry: {error}"),
                );
                service
                    .media_retry_scheduler_running
                    .store(false, Ordering::Release);
                return;
            }
        };
        tokio::time::sleep(delay).await;
        service
            .media_retry_scheduler_running
            .store(false, Ordering::Release);
        if service.snapshot().state == "connected"
            && client.is_connected()
            && !service.history_recovery_running.load(Ordering::Acquire)
            && !matches!(
                service.snapshot().history_sync.phase.as_str(),
                "initial_sync" | "conversation_recovery"
            )
        {
            spawn_whatsapp_reimport_worker(service, executor, client, history_sync_events);
        }
    });
}

fn progress_percent(imported: usize, total: usize) -> u32 {
    if total == 0 {
        0
    } else {
        ((imported.saturating_mul(100) / total).min(100)) as u32
    }
}

fn history_total_after_page(
    known_total: usize,
    imported_before_page: usize,
    newly_imported: usize,
) -> usize {
    known_total
        .max(imported_before_page)
        .saturating_add(newly_imported)
}

fn should_retry_history_recovery_after_error(error: Option<&str>, connection_state: &str) -> bool {
    matches!(
        error,
        Some(HISTORY_RECOVERY_DISCONNECTED_ERROR) | Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR)
    ) && connection_state == "connected"
}

fn should_resume_history_recovery(snapshot: &WhatsAppHistorySyncSnapshot) -> bool {
    (snapshot.phase == "conversation_recovery"
        && matches!(
            snapshot.state.as_str(),
            "processing" | "interrupted" | "error" | "incomplete" | "waiting_for_whatsapp"
        ))
        || (snapshot.phase == "initial_sync" && snapshot.state == "interrupted")
}

fn waiting_history_may_resume(
    snapshot: &WhatsAppHistorySyncSnapshot,
    capacity: &Result<bool, String>,
) -> bool {
    snapshot.phase == "conversation_recovery"
        && snapshot.state == "waiting_for_whatsapp"
        && matches!(capacity, Ok(false))
}

fn history_recovery_is_complete(
    snapshot: &WhatsAppHistorySyncSnapshot,
    coverage: WhatsAppHistoryCoverageSummary,
    unresolved_request: bool,
) -> bool {
    !unresolved_request
        && coverage.is_complete()
        && (snapshot.total_count == 0 || snapshot.imported_count >= snapshot.total_count)
}

fn initial_sync_terminal(
    request_id: Option<&str>,
    provider_progress: Option<u32>,
    page_persisted: bool,
) -> bool {
    request_id.is_none()
        && provider_progress.is_some_and(|progress| progress >= 100)
        && page_persisted
}

fn is_history_rate_phase(phase: &str) -> bool {
    matches!(phase, "initial_sync" | "conversation_recovery")
}

fn confirmed_history_message_count<'a>(
    messages: impl Iterator<Item = (&'a str, &'a str)>,
) -> usize {
    messages
        .filter(|(origin, extraction)| *origin == "history" && *extraction != "control")
        .count()
}

fn confirmed_history_message_identities<'a>(
    messages: impl Iterator<Item = (&'a str, &'a str, &'a str, &'a str)>,
) -> Vec<String> {
    messages
        .filter(|(_, origin, extraction, _)| *origin == "history" && *extraction != "control")
        .map(|(conversation_key, _, _, message_key)| format!("{conversation_key}|{message_key}"))
        .collect()
}

fn remember_unique_history_rate_messages(
    seen: &mut HashSet<String>,
    message_identities: &[String],
) -> usize {
    message_identities
        .iter()
        .filter(|identity| seen.insert((*identity).clone()))
        .count()
}

fn should_record_history_rate(phase: &str, confirmed_history_messages: usize) -> bool {
    is_history_rate_phase(phase) && confirmed_history_messages > 0
}

fn advance_history_pending_count(pending: usize, confirmed_persisted: usize) -> usize {
    pending.saturating_sub(confirmed_persisted)
}

fn pending_count_for_page(previous_pending: usize, discovered: usize) -> usize {
    if previous_pending == 0 {
        discovered
    } else {
        previous_pending
    }
}

fn pending_after_persisted_batch(
    pending: usize,
    confirmed_in_batch: usize,
    newly_persisted: usize,
    is_replay: bool,
) -> usize {
    advance_history_pending_count(
        pending,
        if is_replay {
            newly_persisted
        } else {
            confirmed_in_batch
        },
    )
}

fn remember_unique_history_message(
    seen: &mut std::collections::HashSet<String>,
    conversation_key: &str,
    message_key: &str,
) -> bool {
    seen.insert(format!("{conversation_key}|{message_key}"))
}

fn history_conversation_display_label(
    conversation_key: &str,
    supplied_name: Option<&str>,
) -> String {
    if let Some(name) = supplied_name.map(str::trim).filter(|name| {
        !name.is_empty()
            && !name.contains("foundation:")
            && !(name.contains('@') && !name.chars().any(char::is_whitespace))
    }) {
        return name.to_string();
    }

    if conversation_key.ends_with("@g.us") {
        "Grupo do WhatsApp".into()
    } else {
        "Conversa do WhatsApp".into()
    }
}

fn history_rate_reading(
    rate: &HistoryRateWindow,
    now: Instant,
    active: bool,
) -> (Option<u64>, &'static str) {
    if !active {
        return (None, "idle");
    }
    let Some(started_at) = rate.started_at else {
        return (None, "searching");
    };
    let has_recent_sample = rate.confirmed_history_messages.iter().any(|(at, _)| {
        now.checked_duration_since(*at)
            .is_some_and(|age| age < HISTORY_RATE_WINDOW)
    });
    if !has_recent_sample {
        return (None, "searching");
    }
    if now.duration_since(started_at) < HISTORY_RATE_WINDOW {
        return (None, "calculating");
    }
    let messages_per_minute = rate
        .confirmed_history_messages
        .iter()
        .filter_map(|(at, count)| {
            now.checked_duration_since(*at)
                .filter(|age| *age < HISTORY_RATE_WINDOW)
                .map(|_| *count as u64)
        })
        .sum();
    (Some(messages_per_minute), "available")
}

fn mark_history_sync_interrupted(snapshot: &mut WhatsAppHistorySyncSnapshot) -> bool {
    if snapshot.state != "processing" {
        return false;
    }
    snapshot.state = "interrupted".into();
    true
}

async fn interrupt_history_sync_after_disconnect(
    service: &WhatsAppService,
    app: &AppHandle,
    executor: &DbExecutor,
    detail: &str,
) {
    let mut snapshot = service.snapshot().history_sync;
    if !mark_history_sync_interrupted(&mut snapshot) {
        return;
    }
    service.set_history_sync(snapshot.clone());
    if let Err(error) = persist_history_sync(executor, &snapshot).await {
        crate::commands::log_backend(
            "error",
            &format!("[whatsapp] could not persist interrupted history state: {error}"),
        );
    }
    let _ = app.emit("whatsapp:history-sync", snapshot);
    crate::commands::log_backend("warn", &format!("[whatsapp] {detail}"));
}

async fn persist_history_sync(
    executor: &DbExecutor,
    snapshot: &WhatsAppHistorySyncSnapshot,
) -> Result<(), String> {
    let state = snapshot.state.clone();
    let phase = snapshot.phase.clone();
    let progress = snapshot.progress;
    let imported_count = snapshot.imported_count;
    let total_count = snapshot.total_count;
    let media_failures = snapshot.media_failures;
    let pending_count = snapshot.pending_count;
    let active_conversation_label = snapshot.active_conversation_label.clone();
    let active_conversation_discovered_count = snapshot.active_conversation_discovered_count;
    executor
        .write(move |conn| {
            crate::core_ontology::whatsapp::set_history_sync_snapshot(
                conn,
                &state,
                &phase,
                progress,
                imported_count,
                total_count,
                media_failures,
                pending_count,
                active_conversation_label,
                active_conversation_discovered_count,
            )?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[tauri::command]
// @story foundation:UserStory_1796183418929
// @ac foundation:AcceptanceCriterion_1796414655983
pub async fn whatsapp__get_status(
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let request_id = Uuid::new_v4().to_string();
    let request_id_for_read = request_id.clone();
    let command_started = Instant::now();
    let read_started = Instant::now();
    service.refresh_history_rate();
    let service_snapshot = service.snapshot();
    let (media_recovery, timings) = executor
        .read(move |conn| {
            let closure_started = Instant::now();
            let executor_wait_us = read_started.elapsed().as_micros();

            let phase_started = Instant::now();
            let statuses_result = crate::owl::count_literal_values_by_predicate(
                conn,
                "foundation:whatsappMessageMediaStatus",
            );
            let status_counts_query_us = phase_started.elapsed().as_micros();
            let statuses = statuses_result.map_err(|error| error.to_string())?;

            let assembly_started = Instant::now();
            let pending_count = statuses
                .iter()
                .filter(|(status, _)| {
                    *status == "pending_download" || status.starts_with("retry_pending")
                })
                .map(|(_, count)| count)
                .sum();
            let in_flight_count = statuses
                .get("media_attempting")
                .copied()
                .unwrap_or_default();
            let terminal_count = statuses
                .iter()
                .filter(|(status, _)| {
                    status.starts_with("unavailable") || status.starts_with("unsupported")
                })
                .map(|(_, count)| count)
                .sum();
            let downloaded_count = statuses.get("downloaded").copied().unwrap_or_default();
            let statuses_assembly_us = assembly_started.elapsed().as_micros();

            let phase_started = Instant::now();
            let attempts_result = crate::owl::sum_integer_values_by_predicate(
                conn,
                "foundation:whatsappMessageMediaRetryAttempts",
            );
            let attempt_sum_query_us = phase_started.elapsed().as_micros();
            let attempt_sum = attempts_result.map_err(|error| error.to_string())?;

            let assembly_started = Instant::now();
            let media_recovery = WhatsAppMediaRecoverySnapshot {
                attempt_count: attempt_sum.max(0) as usize,
                in_flight_count,
                pending_count,
                terminal_count,
                downloaded_count,
            };
            let final_assembly_us = assembly_started.elapsed().as_micros();
            let closure_us = closure_started.elapsed().as_micros();
            Ok((
                media_recovery,
                WhatsAppStatusTimings {
                    executor_wait_us,
                    status_counts_query_us,
                    statuses_assembly_us,
                    attempt_sum_query_us,
                    final_assembly_us,
                    closure_us,
                },
            ))
        })
        .await?;
    let serialization_started = Instant::now();
    let mut response = serde_json::to_value(service_snapshot).map_err(|error| error.to_string())?;
    response["mediaRecovery"] =
        serde_json::to_value(media_recovery).map_err(|error| error.to_string())?;
    let serialized = serde_json::to_string(&response).map_err(|error| error.to_string())?;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[WHATSAPP_HUB] status request_id={} executor_wait_us={} status_counts_query_us={} statuses_assembly_us={} attempt_sum_query_us={} final_assembly_us={} closure_us={} serialization_us={} result_bytes={} total_command_us={}",
            request_id_for_read,
            timings.executor_wait_us,
            timings.status_counts_query_us,
            timings.statuses_assembly_us,
            timings.attempt_sum_query_us,
            timings.final_assembly_us,
            timings.closure_us,
            serialization_started.elapsed().as_micros(),
            serialized.len(),
            command_started.elapsed().as_micros()
        ),
    );
    Ok(serialized)
}

#[derive(Debug, Clone, Copy)]
struct WhatsAppStatusTimings {
    executor_wait_us: u128,
    status_counts_query_us: u128,
    statuses_assembly_us: u128,
    attempt_sum_query_us: u128,
    final_assembly_us: u128,
    closure_us: u128,
}

#[tauri::command]
pub async fn whatsapp__reimport_message(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
    message_iri: String,
) -> Result<String, String> {
    let service = service.inner().clone();
    if service
        .connected_client()
        .is_some_and(|client| client.history_processing_paused())
    {
        return Err("A recuperação do histórico do WhatsApp está pausada.".into());
    }
    if service.history_recovery_running.load(Ordering::Acquire) {
        return Err(
            "A recuperação do histórico está em andamento; a mensagem permanece na fila.".into(),
        );
    }
    if service
        .reimport_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("A recuperação de mensagens incompletas já está em andamento.".into());
    }
    let _reset = WhatsAppReimportReset {
        running: service.reimport_running.clone(),
        active: service.reimport_active.clone(),
    };
    let Some(client) = service.connected_client() else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("A sessão do WhatsApp não está conectada.".into());
    };
    let Some(history_sync_events) = service
        .history_sync_events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("O canal de histórico do WhatsApp ainda não está pronto.".into());
    };
    let executor = executor.inner().clone();
    let points = match whatsapp_reimport_points(
        &executor,
        std::collections::HashSet::new(),
        Some(message_iri.clone()),
    )
    .await
    {
        Ok(points) => points,
        Err(error) => {
            service.reimport_running.store(false, Ordering::Release);
            return Err(error);
        }
    };
    let Some(point) = points
        .into_iter()
        .find(|point| point.target_message_iri == message_iri)
    else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("A mensagem não está pendente de reimportação.".into());
    };
    if point.anchor_message_id.is_none()
        || point.anchor_from_me.is_none()
        || point.anchor_timestamp_ms.is_none()
    {
        service.reimport_running.store(false, Ordering::Release);
        return Ok(serde_json::json!({
            "state": "pending_no_newer_anchor",
            "messageIri": point.target_message_iri,
            "detail": "O histórico por páginas só busca mensagens anteriores; ainda não existe uma âncora mais nova para esta mensagem."
        })
        .to_string());
    }
    let jid = Jid::from_str(&point.conversation_key).map_err(|error| error.to_string())?;
    let mut responses = history_sync_events.subscribe();
    if point.media_pending {
        prepare_whatsapp_media_reimport(&executor, point.target_message_iri.clone()).await?;
    }
    service.reimport_active.store(true, Ordering::Release);
    let request_id = match fetch_history_with_reservation(
        &executor,
        &client,
        &point.conversation_key,
        &jid,
        point.anchor_message_id.as_deref().unwrap_or_default(),
        point.anchor_from_me.unwrap_or_default(),
        point.anchor_timestamp_ms.unwrap_or_default(),
        25,
    )
    .await
    {
        Ok(request_id) => request_id,
        Err(error) => {
            service.reimport_active.store(false, Ordering::Release);
            service.reimport_running.store(false, Ordering::Release);
            if point.media_pending {
                let _ = settle_whatsapp_media_reimport_page(
                    &executor,
                    point.target_message_iri.clone(),
                )
                .await;
            }
            return Err(format!(
                "Não foi possível solicitar a página do histórico: {error}"
            ));
        }
    };
    let page = tokio::time::timeout(HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT, async {
        loop {
            match responses.recv().await {
                Ok(response)
                    if response.request_id.as_deref() == Some(request_id.as_str())
                        && response.processed =>
                {
                    break Ok(response);
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    break Err(format!("o canal perdeu {skipped} eventos de histórico"));
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break Err("o canal de eventos do histórico foi encerrado".into());
                }
            }
        }
    })
    .await;
    service.reimport_active.store(false, Ordering::Release);
    service.reimport_running.store(false, Ordering::Release);
    if point.media_pending {
        settle_whatsapp_media_reimport_page(&executor, point.target_message_iri.clone()).await?;
    }
    let response = match page {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            return Ok(serde_json::json!({
                "state": "retry_pending_no_response",
                "messageIri": point.target_message_iri
            })
            .to_string());
        }
    };
    if !response.succeeded {
        return Ok(serde_json::json!({
            "state": "retry_pending_page_failed",
            "messageIri": point.target_message_iri
        })
        .to_string());
    }
    let (content_pending, media_pending) =
        whatsapp_reimport_target_state(&executor, point.target_message_iri.clone()).await?;
    if content_pending {
        set_whatsapp_extraction_status(
            &executor,
            point.target_message_iri.clone(),
            "unavailable_not_returned_by_history",
        )
        .await?;
    }
    let state = if content_pending {
        "unavailable_not_returned_by_history"
    } else if media_pending {
        "retry_pending_media"
    } else {
        "reimported"
    };
    let result = serde_json::json!({
        "state": state,
        "messageIri": point.target_message_iri,
        "messagesInPage": response.message_count,
        "newMessages": response.inserted_count
    });
    let _ = app;
    Ok(result.to_string())
}

#[tauri::command]
pub async fn whatsapp__get_temporary_message_preview(
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
    message_iri: String,
) -> Result<Option<history_transform::TemporaryWhatsAppPreview>, String> {
    let active = || {
        service
            .connected_client()
            .and_then(|client| client.pn())
            .and_then(normalized_phone_from_pn_jid)
    };
    let Some(account) = active() else {
        return Ok(None);
    };
    let scope =
        crate::whatsapp_store::stable_iri("WhatsAppImportScope", &format!("account-v1\0{account}"));
    let preview =
        history_transform::read_temporary_history_preview(&executor, message_iri, scope, &account)
            .await?;
    if active().as_deref() != Some(account.as_str()) {
        return Ok(None);
    }
    Ok(preview)
}

#[tauri::command]
pub async fn whatsapp__get_saved_message_count(
    executor: State<'_, DbExecutor>,
) -> Result<usize, String> {
    executor
        .read(|conn| {
            crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                .map(|messages| messages.len())
                .map_err(|error| error.to_string())
        })
        .await
}

/// Rechecks existing WhatsApp profile images using the already paired client.
/// It never creates a QR session and runs outside the UI request after returning.
#[tauri::command]
pub async fn whatsapp__repair_profile_images(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let service = service.inner().clone();
    let Some(client) = service.connected_client() else {
        return Err("Conecte o WhatsApp antes de reparar as fotos de perfil.".into());
    };
    if service
        .profile_images_syncing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return serde_json::to_string(&WhatsAppProfileImageBackfillEvent {
            state: "running".into(),
            candidate_groups: 0,
            candidate_identities: 0,
            result: None,
            detail: Some("A verificação das fotos já está em andamento.".into()),
        })
        .map_err(|error| error.to_string());
    }

    let executor = executor.inner().clone();
    let (identities, conversations) = match pending_whatsapp_profile_images(&executor).await {
        Ok(pending) => pending,
        Err(error) => {
            service
                .profile_images_syncing
                .store(false, Ordering::Release);
            return Err(error);
        }
    };
    let event = WhatsAppProfileImageBackfillEvent {
        state: "running".into(),
        candidate_groups: conversations.len(),
        candidate_identities: identities.len(),
        result: None,
        detail: Some("Verificando fotos de perfil já importadas.".into()),
    };
    let _ = app.emit("whatsapp:profile-image-backfill", &event);

    let task_app = app.clone();
    let reset = ProfileImageSyncReset(service.profile_images_syncing.clone());
    tauri::async_runtime::spawn(async move {
        let _reset = reset;
        let result =
            sync_whatsapp_profile_images(&executor, &client, conversations, identities, true).await;
        let event = match result {
            Ok(result) => WhatsAppProfileImageBackfillEvent {
                state: result.state.clone(),
                candidate_groups: result.groups_requested,
                candidate_identities: result.people_requested,
                result: Some(result),
                detail: Some("Verificação das fotos de perfil concluída.".into()),
            },
            Err(error) => WhatsAppProfileImageBackfillEvent {
                state: "failed".into(),
                candidate_groups: 0,
                candidate_identities: 0,
                result: None,
                detail: Some(error),
            },
        };
        let _ = task_app.emit("whatsapp:profile-image-backfill", &event);
    });

    serde_json::to_string(&event).map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__retry_restore(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    service
        .restore_if_paired(app, executor.inner().clone())
        .await?;
    serde_json::to_string(&service.connection_status_snapshot()).map_err(|error| error.to_string())
}

#[tauri::command]
// @story foundation:UserStory_1796129953629
// @ac foundation:AcceptanceCriterion_1796129962474
pub async fn whatsapp__connect(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let snapshot = service.connect(app, executor.inner().clone()).await?;
    serde_json::to_string(&service.reconcile_connection_snapshot(snapshot))
        .map_err(|error| error.to_string())
}

#[tauri::command]
// @story foundation:UserStory_1796129953629
// @ac foundation:AcceptanceCriterion_1796129962474
// @ac foundation:AcceptanceCriterion_1796183185628
pub async fn whatsapp__regenerate_qr(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let snapshot = service.regenerate_qr(app, executor.inner().clone()).await?;
    serde_json::to_string(&service.reconcile_connection_snapshot(snapshot))
        .map_err(|error| error.to_string())
}

#[tauri::command]
// @story foundation:UserStory_1796183135903
// @ac foundation:AcceptanceCriterion_1796183152822
pub async fn whatsapp__disconnect(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let snapshot = service.disconnect(app, executor.inner().clone()).await?;
    serde_json::to_string(&service.reconcile_connection_snapshot(snapshot))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__send_text(
    conversation_iri: String,
    client_request_id: String,
    text: String,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err("Escreva uma mensagem antes de enviar.".into());
    }
    let lookup_iri = conversation_iri.clone();
    let conversation_key =
        executor
            .read(move |conn| {
                crate::owl::with_read_snapshot(conn, |conn, snapshot_tx| {
                    let types = crate::owl::get_property_values_page(
                        conn,
                        &lookup_iri,
                        "rdf:type",
                        8,
                        snapshot_tx,
                        None,
                    )?;
                    if !types.items.iter().any(|value| {
                        value.object.as_iri() == Some("foundation:WhatsAppConversation")
                    }) {
                        return Err("O destino não é uma conversa do WhatsApp.".into());
                    }
                    let key = crate::owl::get_property_values_page(
                        conn,
                        &lookup_iri,
                        "foundation:whatsappConversationKey",
                        2,
                        snapshot_tx,
                        None,
                    )?;
                    if key.has_more || key.items.len() != 1 {
                        return Err("Não foi possível identificar o destino desta conversa.".into());
                    }
                    key.items[0]
                        .object
                        .as_literal()
                        .filter(|value| !value.trim().is_empty())
                        .ok_or_else(|| {
                            "Esta conversa não tem um identificador de destino válido.".into()
                        })
                })
            })
            .await?;
    if conversation_key == "status@broadcast" || conversation_key.ends_with("@broadcast") {
        return Err("Não é possível enviar mensagens para Status do WhatsApp.".into());
    }
    let client = service.send_client().map_err(|reason| {
        crate::diagnostics::log_backend(
            "warn",
            &format!("[whatsapp] send readiness rejected reason={reason}"),
        );
        "O WhatsApp não está conectado. Reconecte para enviar mensagens.".to_string()
    })?;
    let message_sender_key = client
        .pn()
        .or_else(|| client.lid())
        .map(|jid| jid.to_string())
        .ok_or_else(|| {
            "Não foi possível identificar a conta conectada para o envio.".to_string()
        })?;
    let message_id = client.generate_message_id().to_string();
    crate::whatsapp_store::persist_outgoing_whatsapp_text(
        executor.inner(),
        conversation_iri,
        conversation_key,
        message_sender_key,
        client_request_id,
        message_id,
        text,
    )
    .await
}

#[tauri::command]
pub async fn whatsapp__cancel_connect_attempt(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let snapshot = service
        .cancel_connect_attempt(app, executor.inner().clone())
        .await?;
    serde_json::to_string(&service.reconcile_connection_snapshot(snapshot))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) fn normalize_live_message_for_test(
    inbound: &whatsapp_rust::wacore::types::events::InboundMessage,
) -> Option<IncomingWhatsAppMessage> {
    normalize_live_message(inbound)
}

fn normalize_live_message(
    inbound: &whatsapp_rust::wacore::types::events::InboundMessage,
) -> Option<IncomingWhatsAppMessage> {
    let chat = inbound.info.source.chat.to_string();
    if is_whatsapp_status_feed(&chat) {
        return None;
    }
    let sender = inbound.info.source.sender.to_string();
    let sender_identity = inbound
        .info
        .source
        .sender_alt
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| sender.clone());
    let recipient_is_conversation = inbound.info.source.is_group || chat.ends_with("@g.us");
    let recipient_is_self = !recipient_is_conversation && !inbound.info.source.is_from_me;
    let recipient_identity = if recipient_is_conversation {
        chat.clone()
    } else if recipient_is_self {
        "self".to_string()
    } else {
        inbound
            .info
            .source
            .recipient
            .as_ref()
            .unwrap_or(&inbound.info.source.chat)
            .to_string()
    };
    let message_id = inbound.info.id.to_string();
    if message_id.is_empty() {
        return None;
    }
    let source_message = inbound.message.as_ref();
    let raw_payload = source_message.encode_to_vec();
    let message = source_message.get_base_message();
    let payload_type = message_payload_type(message);
    let media = media_source(message);
    let media_type = media_type(message, media.as_ref());
    let content = message
        .text_content()
        .or_else(|| message.get_caption())
        .map(str::to_string)
        .unwrap_or_else(|| structured_message_text(message));
    let extraction_status = message_extraction_status(&payload_type, &content, media.as_ref());
    let sender_name = (!inbound.info.push_name.trim().is_empty())
        .then(|| inbound.info.push_name.trim().to_string());
    let conversation_name = if !recipient_is_conversation && !inbound.info.source.is_from_me {
        sender_name.clone()
    } else {
        None
    };
    Some(IncomingWhatsAppMessage {
        conversation_key: chat.clone(),
        conversation_name,
        message_key: format!(
            "{}|{}|{}",
            message_id, sender, inbound.info.source.is_from_me
        ),
        sender,
        sender_identity,
        sender_name,
        sender_is_self: inbound.info.source.is_from_me,
        direction_observed: None,
        recipient_identity,
        recipient_name: None,
        recipient_is_self,
        recipient_is_conversation,
        content,
        payload_type,
        extraction_status,
        raw_payload: Some(raw_payload),
        timestamp_seconds: inbound.info.timestamp.as_secs(),
        media_type,
        media,
        origin: if inbound.info.is_offline {
            "history"
        } else {
            "live"
        },
    })
}

async fn persist_and_queue_whatsapp_statuses(
    executor: &DbExecutor,
    _client: &Arc<whatsapp_rust::Client>,
    statuses: Vec<IncomingWhatsAppStatus>,
) -> Result<usize, String> {
    if statuses.is_empty() {
        return Ok(0);
    }
    let persisted = persist_whatsapp_statuses(executor, statuses.clone()).await?;
    enqueue_whatsapp_statuses(executor, statuses).await?;
    Ok(persisted)
}

fn normalize_live_status(
    inbound: &whatsapp_rust::wacore::types::events::InboundMessage,
) -> Option<IncomingWhatsAppStatus> {
    if !is_whatsapp_status_feed(&inbound.info.source.chat.to_string()) {
        return None;
    }
    let source_message = &inbound.message;
    let message_id = inbound.info.id.to_string();
    if message_id.is_empty() {
        return None;
    }
    let author = inbound.info.source.sender.to_string();
    let author_identity = inbound
        .info
        .source
        .sender_alt
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| author.clone());
    let payload_type = message_payload_type(source_message);
    let message = source_message.get_base_message();
    let media = media_source(message);
    let media_type = media_type(message, media.as_ref());
    let content = message
        .text_content()
        .or_else(|| message.get_caption())
        .map(str::to_string)
        .unwrap_or_else(|| structured_message_text(message));
    Some(IncomingWhatsAppStatus {
        status_key: format!("{}|{}", message_id, author_identity),
        author_identity,
        author_name: (!inbound.info.push_name.trim().is_empty())
            .then(|| inbound.info.push_name.trim().to_string()),
        author_is_self: inbound.info.source.is_from_me,
        content,
        payload_type,
        raw_payload: Some(source_message.encode_to_vec()),
        timestamp_seconds: inbound.info.timestamp.as_secs(),
        media_type,
        media,
    })
}

fn is_whatsapp_status_feed(chat: &str) -> bool {
    chat == "status@broadcast"
}

fn official_history_payload(
    compressed: bytes::Bytes,
    header: &crate::whatsapp_store::RawHistoryHeader,
) -> Result<Box<whatsapp_rust::wacore::types::events::LazyHistorySync>, String> {
    use std::io::Read as _;
    let sync_type = header
        .history_sync_type
        .ok_or("Official history sync type missing")?;
    let mut decoder = flate2::read::ZlibDecoder::new(compressed.as_ref());
    let mut decompressed_size = 0usize;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = decoder
            .read(&mut buffer)
            .map_err(|_| "Official history chunk decompression failed")?;
        if read == 0 {
            break;
        }
        decompressed_size = decompressed_size
            .checked_add(read)
            .filter(|size| *size <= 64 * 1024 * 1024)
            .ok_or("Official history chunk exceeds decompression limit")?;
    }
    if decompressed_size == 0 {
        return Err("Official history chunk is empty".into());
    }
    Ok(Box::new(
        whatsapp_rust::wacore::types::events::LazyHistorySync::new(
            compressed,
            decompressed_size,
            sync_type,
            header.history_chunk_order,
            header.history_progress,
        )
        .with_peer_data_request_session_id(header.history_request_id.clone()),
    ))
}

async fn process_official_live_capture(
    executor: &DbExecutor,
    capture: crate::whatsapp_store::PendingOfficialRawCapture,
    payload: bytes::Bytes,
) -> Option<bool> {
    use whatsapp_rust::{prelude::MessageExt, waproto::{protobuf::Message as _, whatsapp as wa}};
            let source = match wa::Message::decode_from_slice(&payload) {
                Ok(message) => message,
                Err(_) => {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] official RAW recovery deferred reason=protobuf_invalid",
                    );
                    return None;
                }
            };
            let (Some(chat), Some(message_id), Some(sender), Some(from_me), Some(timestamp_ms)) = (
                capture.header.chat_key.clone(),
                capture.header.message_id.clone(),
                capture.header.participant.clone(),
                capture.header.from_me,
                capture.header.timestamp_ms,
            ) else {
                crate::commands::log_backend(
                    "warn",
                    "[whatsapp] official RAW recovery deferred reason=header_incomplete",
                );
                return None;
            };
            let is_status = capture.kind == "official_status_capture";
            if is_status
                != (capture.header.is_status_stanza == Some(true) || is_whatsapp_status_feed(&chat))
            {
                crate::commands::log_backend(
                    "warn",
                    "[whatsapp] official RAW recovery deferred reason=feed_kind_conflict",
                );
                return None;
            }
            let Some(timestamp) = chrono::DateTime::from_timestamp_millis(timestamp_ms) else {
                crate::commands::log_backend(
                    "warn",
                    "[whatsapp] official RAW recovery deferred reason=timestamp_invalid",
                );
                return None;
            };
            let sender_identity = capture
                .header
                .sender_alt
                .clone()
                .unwrap_or_else(|| sender.clone());
            let base = source.get_base_message();
            if is_status {
                if !is_whatsapp_status_feed(&chat) {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] official RAW recovery deferred reason=status_feed_unexpected",
                    );
                    return None;
                }
                let payload_type = message_payload_type(&source);
                let media = media_source(base);
                let status = IncomingWhatsAppStatus {
                    status_key: format!("{message_id}|{sender_identity}"),
                    author_identity: sender_identity,
                    author_name: capture
                        .header
                        .push_name
                        .clone()
                        .filter(|name| !name.trim().is_empty()),
                    author_is_self: from_me,
                    content: base
                        .text_content()
                        .or_else(|| base.get_caption())
                        .map(str::to_owned)
                        .unwrap_or_else(|| structured_message_text(base)),
                    payload_type,
                    raw_payload: Some(payload.to_vec()),
                    timestamp_seconds: timestamp.timestamp(),
                    media_type: media_type(base, media.as_ref()),
                    media,
                };
                if let Err(_) = crate::whatsapp_store::persist_official_raw_status(
                    executor,
                    capture.event.clone(),
                    capture.scope.clone(),
                    capture.identity.clone(),
                    capture.proof.clone(),
                    status,
                )
                .await
                {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] official status RAW recovery deferred reason=semantic_write_failed",
                    );
                    return None;
                }
                return Some(false);
            }
            if capture.kind != "official_inbound_capture" {
                return None;
            }
            let is_group = capture
                .header
                .is_group
                .unwrap_or_else(|| chat.ends_with("@g.us"));
            let recipient_is_conversation = is_group || chat.ends_with("@g.us");
            let recipient_is_self = !recipient_is_conversation && !from_me;
            let recipient_identity = if recipient_is_conversation {
                chat.clone()
            } else if recipient_is_self {
                "self".to_owned()
            } else {
                capture
                    .header
                    .recipient
                    .clone()
                    .unwrap_or_else(|| chat.clone())
            };
            let payload_type = message_payload_type(base);
            let media = media_source(base);
            let media_type = media_type(base, media.as_ref());
            let content = base
                .text_content()
                .or_else(|| base.get_caption())
                .map(str::to_owned)
                .unwrap_or_else(|| structured_message_text(base));
            let extraction_status =
                message_extraction_status(&payload_type, &content, media.as_ref());
            if !can_persist_inbound_content(&extraction_status) {
                crate::commands::log_backend(
                    "warn",
                    "[whatsapp] official RAW recovery deferred reason=semantics_unclassified",
                );
                return None;
            }
            let sender_name = capture
                .header
                .push_name
                .clone()
                .filter(|name| !name.trim().is_empty());
            let message = IncomingWhatsAppMessage {
                conversation_key: chat.clone(),
                conversation_name: (!recipient_is_conversation && !from_me)
                    .then(|| sender_name.clone())
                    .flatten(),
                message_key: format!("{message_id}|{sender}|{from_me}"),
                sender,
                sender_identity,
                sender_name,
                sender_is_self: from_me,
                direction_observed: None,
                recipient_identity,
                recipient_name: None,
                recipient_is_self,
                recipient_is_conversation,
                content,
                payload_type,
                extraction_status,
                raw_payload: Some(payload.to_vec()),
                timestamp_seconds: timestamp.timestamp(),
                media_type,
                media,
                origin: "live",
            };
            if crate::whatsapp_store::persist_official_raw_message(
                executor,
                capture.event.clone(),
                capture.scope.clone(),
                capture.identity.clone(),
                capture.proof.clone(),
                message,
                capture.header.ephemeral_expiration_seconds,
            )
            .await
            .is_err()
            {
                crate::commands::log_backend(
                    "warn",
                    "[whatsapp] official RAW recovery deferred reason=semantic_write_failed",
                );
                return None;
            }
            Some(true)
}

#[cfg(feature = "synthetic-harness")]
pub(crate) async fn synthetic_consume_official_live(executor: &DbExecutor, scope: String) -> Result<usize, String> {
    let mut cursor = None;
    let mut completed = 0;
    loop {
        let (page, next) = crate::whatsapp_store::pending_official_raw_captures(executor, scope.clone(), cursor, 32).await?;
        for capture in page {
            if !matches!(capture.kind.as_str(), "official_inbound_capture" | "official_status_capture") { continue; }
            let (payload, _lease, _file) = crate::whatsapp_store::load_history_provenance_block(&capture.proof).await?;
            if process_official_live_capture(executor, capture, payload).await.is_some() { completed += 1; }
        }
        match next { Some(value) => cursor = Some(value), None => break }
    }
    Ok(completed)
}

async fn process_pending_official_raw_captures(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    app: &AppHandle,
    scope: &str,
    service: &WhatsAppService,
    history_sync_events: &tokio::sync::broadcast::Sender<HistorySyncPageResult>,
    history_cache_config: &whatsapp_rust::cache_config::CacheConfig,
) -> Result<bool, String> {
    use whatsapp_rust::{
        prelude::MessageExt,
        waproto::{protobuf::Message as _, whatsapp as wa},
    };

    let account = client
        .pn()
        .and_then(normalized_phone_from_pn_jid)
        .ok_or("Authenticated WhatsApp account unavailable")?;
    let active_scope =
        crate::whatsapp_store::ensure_whatsapp_import_scope(executor, &account).await?;
    if active_scope != scope {
        return Err("Official RAW recovery account scope changed".into());
    }

    let mut cursor = None;
    let mut did_work = false;
    loop {
        let (page, next) = crate::whatsapp_store::pending_official_raw_captures(
            executor,
            scope.to_owned(),
            cursor,
            32,
        )
        .await?;
        for capture in page {
            let (payload, _lease, _file) =
                match crate::whatsapp_store::load_history_provenance_block(&capture.proof).await {
                    Ok(block) => block,
                    Err(_) => {
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] official RAW recovery deferred reason=provenance_unavailable",
                        );
                        continue;
                    }
                };
            if capture.kind == "official_history_notification" {
                if crate::whatsapp_store::validate_official_raw_capture_pending(
                    executor,
                    capture.event.clone(),
                    capture.scope.clone(),
                    capture.kind.clone(),
                    capture.identity.clone(),
                    capture.proof.clone(),
                )
                .await
                .is_err()
                {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] official RAW recovery deferred reason=notification_provenance_changed",
                    );
                    continue;
                }
                let (Some(chat), Some(sender), Some(id)) = (
                    capture.header.chat_key.clone(),
                    capture.header.participant.clone(),
                    capture.header.message_id.clone(),
                ) else {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] official RAW recovery deferred reason=notification_identity_incomplete",
                    );
                    continue;
                };
                let key = whatsapp_rust::HistorySyncKey::new(chat, sender, id);
                if client
                    .replay_history_sync_notification(&key, &payload)
                    .await
                    .is_err()
                {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] official RAW recovery deferred reason=notification_replay_incomplete",
                    );
                    continue;
                }
                if crate::whatsapp_store::finish_official_raw_capture(
                    executor,
                    capture.event,
                    capture.scope,
                    capture.kind,
                    capture.identity,
                    capture.proof,
                    Vec::new(),
                )
                .await
                .is_ok()
                {
                    did_work = true;
                }
                continue;
            }
            if capture.kind == "official_history_chunk" {
                if crate::whatsapp_store::validate_official_raw_capture_pending(
                    executor,
                    capture.event.clone(),
                    capture.scope.clone(),
                    capture.kind.clone(),
                    capture.identity.clone(),
                    capture.proof.clone(),
                )
                .await
                .is_err()
                {
                    crate::commands::log_backend(
                        "warn",
                        "[whatsapp] official RAW recovery deferred reason=scope_or_provenance_changed",
                    );
                    continue;
                }
                let lazy_payload = match official_history_payload(payload, &capture.header) {
                    Ok(payload) => payload,
                    Err(_) => {
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] official RAW recovery deferred reason=history_chunk_invalid",
                        );
                        continue;
                    }
                };
                let page = OfficialHistoryPage {
                    capture,
                    payload: lazy_payload,
                };
                let settled = handle_official_history_page(
                    page,
                    service.clone(),
                    app.clone(),
                    executor.clone(),
                    client.clone(),
                    history_sync_events.clone(),
                    history_cache_config.clone(),
                )
                .await;
                did_work |= settled;
                continue;
            }
            let Some(is_message) = process_official_live_capture(executor, capture, payload).await else { continue };
            did_work = true;
            if !is_message { continue; }
            let _ = app.emit(
                "whatsapp:messages-imported",
                serde_json::json!({
                    "persisted": 1,
                    "source": "live"
                }),
            );
        }
        let Some(next) = next else { break };
        cursor = Some(next);
    }
    Ok(did_work)
}

fn stream_history(
    history: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
    sender: tokio::sync::mpsc::Sender<(
        IncomingWhatsAppConversation,
        Vec<IncomingWhatsAppMessage>,
        Vec<IncomingWhatsAppStatus>,
    )>,
    telemetry: Arc<Mutex<HistoryPageParseStats>>,
    source_paths: Arc<Mutex<std::collections::BTreeMap<(String, String), Vec<String>>>>,
    trace: String,
) -> Result<(), String> {
    let started = std::time::Instant::now();
    let compressed_limit = std::env::var("FOUNDATION_WHATSAPP_HISTORY_RAW_MAX_BYTES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(64 * 1024 * 1024);
    let limits = crate::whatsapp_wire_validator::Limits {
        max_bytes: 64 * 1024 * 1024,
        max_depth: 64,
        max_fields: 1_000_000,
    };
    let validation = crate::whatsapp_wire_validator::validate_history_sync_zlib(
        history.compressed_bytes(),
        compressed_limit,
        limits,
    );
    let elapsed = started.elapsed().as_micros();
    if let Err(error) = validation {
        use crate::whatsapp_wire_validator::ValidationError;
        let summary = if matches!(
            error,
            ValidationError::UnknownField | ValidationError::UnknownEnum
        ) {
            let diagnostic_limits = crate::whatsapp_wire_validator::Limits {
                max_bytes: limits.max_bytes.min(8 * 1024 * 1024),
                max_fields: limits.max_fields.min(100_000),
                ..limits
            };
            match crate::whatsapp_wire_validator::summarize_unknown_history_fields(
                history.compressed_bytes(),
                compressed_limit,
                diagnostic_limits,
                4096,
                8,
            ) {
                Ok((paths, omitted)) => format!(" paths={paths:?} omitted={omitted}"),
                Err(diagnostic_error) => format!(" inventory_error={diagnostic_error:?}"),
            }
        } else {
            String::new()
        };
        crate::commands::log_backend(
            "warn",
            &format!("[whatsapp] history_wire_rejected token={trace} reason={error:?}{summary}"),
        );
    }
    let mut stream = history.stream();
    let mut seen_message_identities = std::collections::HashSet::new();
    let mut stats = HistoryPageParseStats::default();
    let mut conversation_ordinal = 0usize;
    let mut paths = std::collections::BTreeMap::<(String, String), Vec<String>>::new();
    stats.wire_structural_valid = Some(validation.is_ok());
    stats.wire_validation_us = Some(elapsed);
    let result = (|| -> Result<(), String> {
        loop {
            let conversation = match stream.next_conversation() {
                Ok(Some(conversation)) => conversation,
                Ok(None) => break,
                Err(error) => return Err(error.to_string()),
            };
            conversation_ordinal += 1;
            let key = conversation
                .new_jid
                .clone()
                .unwrap_or_else(|| conversation.id.clone());
            let name = conversation.name.clone();
            let conversation_record = IncomingWhatsAppConversation {
                key: key.clone(),
                name: name.clone(),
                source_name: conversation.name.clone(),
                display_name: conversation.display_name.clone(),
                history_end_type: conversation
                    .end_of_history_transfer_type
                    .map(|value| value as i32),
            };
            match conversation_record.history_end_type {
                Some(value) => *stats.end_types.entry(value).or_default() += 1,
                None => stats.end_type_absent += 1,
            }
            let mut statuses = Vec::new();
            let mut messages = conversation
                .messages
                .into_iter()
                .enumerate()
                .filter_map(|(message_index, history_message)| {
                    stats.envelopes += 1;
                    let Some(info) = history_message.message.as_option() else {
                        stats.missing_envelope += 1;
                        return None;
                    };
                    let Some(message) = info.message.as_option() else {
                        if info.message_stub_type == Some(whatsapp_rust::waproto::whatsapp::web_message_info::StubType::REVOKE) {
                            stats.ignored_revocations += 1;
                            return None;
                        }
                        record_missing_content_shape(&mut stats, info);
                        if info.message_stub_type.is_some() {
                            stats.missing_content_stub += 1;
                        } else {
                            stats.missing_content_other += 1;
                        }
                        return None;
                    };
                    if message.get_base_message().reaction_message.is_set() {
                        stats.unclassified_payloads += 1;
                        return None;
                    }
                    let Some(key_info) = info.key.as_option() else {
                        stats.missing_key += 1;
                        return None;
                    };
                    let Some(message_id) = key_info.id.as_deref() else {
                        stats.missing_id += 1;
                        return None;
                    };
                    if message_id.is_empty() {
                        stats.empty_id += 1;
                        return None;
                    }
                    let chat = key.clone();
                    let sender_id = info
                        .participant
                        .as_deref()
                        .or(key_info.participant.as_deref())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            if key_info.from_me == Some(true) {
                                "self".to_string()
                            } else {
                                format!("unidentified:{chat}:{message_id}")
                            }
                        });
                    let sender_is_self = key_info.from_me == Some(true);
                    let from_me = sender_is_self;
                    let sender_identity = if sender_is_self {
                        "self".to_string()
                    } else {
                        sender_id.clone()
                    };
                    let is_group = chat.ends_with("@g.us");
                    let recipient_is_self = !is_group && !sender_is_self;
                    let recipient_identity = if is_group {
                        chat.clone()
                    } else if recipient_is_self {
                        "self".to_string()
                    } else {
                        chat.clone()
                    };
                    let message_key = format!("{}|{}|{}", message_id, sender_id, from_me);
                    if !remember_unique_history_message(
                        &mut seen_message_identities,
                        &chat,
                        &message_key,
                    ) {
                        stats.duplicate_identity += 1;
                        return None;
                    }
                    let raw_payload = message.encode_to_vec();
                    let payload_type = message_payload_type(message);
                    let message = message.get_base_message();
                    let media = media_source(message);
                    let media_type = media_type(message, media.as_ref());
                    let content = message
                        .text_content()
                        .or_else(|| message.get_caption())
                        .map(str::to_string)
                        .unwrap_or_else(|| structured_message_text(message));
                    let extraction_status = message_extraction_status(&payload_type, &content, media.as_ref());
                    if matches!(extraction_status.as_str(), "unsupported" | "unavailable") || matches!(payload_type.as_str(), "unknown" | "protocolMessage" | "protocolMessage:Other" | "protocolMessage:Revoke") {
                        stats.unclassified_payloads += 1;
                        return None;
                    }
                    if paths.len() >= 10_000 {
                        stats.source_path_overflow = true;
                    } else {
                        paths.entry((chat.clone(), message_key.clone())).or_default().push(format!("/2:{conversation_ordinal}/2:{}/1:1", message_index + 1));
                    }
                    if is_whatsapp_status_feed(&chat) {
                        stats.decoded_statuses += 1;
                        statuses.push(IncomingWhatsAppStatus {
                            status_key: format!("{}|{}", message_id, sender_id),
                            author_identity: sender_id.clone(),
                            author_name: info
                                .push_name
                                .as_deref()
                                .map(str::trim)
                                .filter(|name| !name.is_empty())
                                .map(str::to_string),
                            author_is_self: sender_is_self,
                            content,
                            payload_type,
                            raw_payload: Some(raw_payload),
                            timestamp_seconds: info.message_timestamp.unwrap_or_default() as i64,
                            media_type,
                            media,
                        });
                        return None;
                    }
                    if extraction_status == "control" {
                        stats.decoded_controls += 1;
                    } else {
                        stats.decoded_messages += 1;
                    }
                    let sender_name = info
                        .push_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string);
                    let conversation_name = if !is_group && !sender_is_self {
                        name.clone().or_else(|| sender_name.clone())
                    } else {
                        name.clone()
                    };
                    Some(IncomingWhatsAppMessage {
                        conversation_key: chat,
                        conversation_name,
                        message_key,
                        sender: sender_id,
                        sender_identity,
                        sender_name,
                        sender_is_self,
                        direction_observed: key_info.from_me,
                        recipient_identity,
                        recipient_name: name.clone(),
                        recipient_is_self,
                        recipient_is_conversation: is_group,
                        content,
                        payload_type,
                        extraction_status,
                        raw_payload: Some(raw_payload),
                        timestamp_seconds: info.message_timestamp.unwrap_or_default() as i64,
                        media_type,
                        media,
                        origin: "history",
                    })
                })
                .collect::<Vec<_>>();
            // Persist each conversation in chronological order even if the wire
            // payload arrives newest-first. Stable message identities make replay
            // and re-pairing idempotent.
            messages.sort_by_key(|message| message.timestamp_seconds);
            let has_statuses = !statuses.is_empty();
            if has_statuses {
                sender
                    .blocking_send((conversation_record.clone(), Vec::new(), statuses))
                    .map_err(|error| error.to_string())?;
            }
            if messages.is_empty()
                && !has_statuses
                && (conversation_record.history_end_type.is_some()
                    || conversation_record
                        .source_name
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
                    || conversation_record
                        .display_name
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty()))
                && !is_whatsapp_status_feed(&key)
            {
                sender
                    .blocking_send((conversation_record.clone(), Vec::new(), Vec::new()))
                    .map_err(|error| error.to_string())?;
            }
            for message_batch in messages.chunks(HISTORY_PERSIST_BATCH_SIZE) {
                sender
                    .blocking_send((
                        conversation_record.clone(),
                        message_batch.to_vec(),
                        Vec::new(),
                    ))
                    .map_err(|error| error.to_string())?;
            }
        }
        let skipped = stream.skipped_conversations();
        stats.skipped_conversations = skipped;
        if skipped > 0 {
            return Err(format!(
                "{skipped} history conversations could not be decoded"
            ));
        }
        Ok(())
    })();
    *telemetry.lock().unwrap_or_else(|error| error.into_inner()) = stats;
    *source_paths
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = paths;
    result
}

fn count_history_messages(
    history: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
) -> Result<usize, String> {
    let mut stream = history.stream();
    let mut seen_message_identities = std::collections::HashSet::new();
    loop {
        let conversation = match stream.next_conversation() {
            Ok(Some(conversation)) => conversation,
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        };
        let conversation_key = conversation
            .new_jid
            .clone()
            .unwrap_or_else(|| conversation.id.clone());
        if is_whatsapp_status_feed(&conversation_key) {
            continue;
        }
        for history_message in &conversation.messages {
            let Some(info) = history_message.message.as_option() else {
                continue;
            };
            let Some(message) = info.message.as_option() else {
                continue;
            };
            if message.get_base_message().reaction_message.is_set() {
                continue;
            }
            let Some(key) = info.key.as_option() else {
                continue;
            };
            let Some(message_id) = key.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            if message_extraction_status(&message_payload_type(message), "", None) == "control" {
                continue;
            }
            let from_me = key.from_me == Some(true);
            let sender_id = info
                .participant
                .as_deref()
                .or(key.participant.as_deref())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if from_me {
                        "self".to_string()
                    } else {
                        format!("unidentified:{conversation_key}:{message_id}")
                    }
                });
            let message_key = format!("{message_id}|{sender_id}|{from_me}");
            remember_unique_history_message(
                &mut seen_message_identities,
                &conversation_key,
                &message_key,
            );
        }
    }
    Ok(seen_message_identities.len())
}

fn media_source(
    message: &whatsapp_rust::waproto::whatsapp::Message,
) -> Option<IncomingWhatsAppMedia> {
    if let Some((sticker, _)) = audio_sticker_parts(message) {
        return Some(IncomingWhatsAppMedia::Sticker(sticker.clone()));
    }
    if let Some(nested) = message
        .lottie_sticker_message
        .as_option()
        .and_then(|wrapper| wrapper.message.as_option())
    {
        if let Some(media) = media_source(nested) {
            return Some(media);
        }
    }
    message
        .image_message
        .as_option()
        .map(|media| IncomingWhatsAppMedia::Image(media.clone()))
        .or_else(|| {
            message
                .video_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Video(media.clone()))
        })
        .or_else(|| {
            message
                .audio_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Audio(media.clone()))
        })
        .or_else(|| {
            message
                .document_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Document(media.clone()))
        })
        .or_else(|| {
            message
                .sticker_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Sticker(media.clone()))
        })
}

fn audio_sticker_parts(
    message: &whatsapp_rust::waproto::whatsapp::Message,
) -> Option<(
    &whatsapp_rust::waproto::whatsapp::message::StickerMessage,
    &whatsapp_rust::waproto::whatsapp::message::AudioMessage,
)> {
    use whatsapp_rust::waproto::whatsapp::message::sticker_message::Audio;
    let sticker = message
        .audio_sticker_message
        .as_option()
        .and_then(|wrapper| wrapper.message.as_option())
        .and_then(|inner| inner.sticker_message.as_option())
        .or_else(|| message.sticker_message.as_option())?;
    let Audio::AudioMessage(audio) = sticker.audio.as_ref()? else {
        return None;
    };
    Some((sticker, audio.as_ref()))
}

async fn persist_and_queue_whatsapp_batch(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
    history_progress: Option<(WhatsAppService, AppHandle)>,
    service: WhatsAppService,
    #[cfg(test)] attachments_override: Option<&std::path::Path>,
) -> Result<(usize, usize, usize, Vec<String>), String> {
    persist_and_queue_whatsapp_batch_inner(
        executor,
        client,
        conversations,
        messages,
        history_progress,
        service,
        None,
        #[cfg(test)]
        attachments_override,
    )
    .await
}

enum GuardedInboundContext {
    #[cfg(any())]
    Signal(whatsapp_rust::types::durability_hook::ReplayDomainContext),
    Bot(crate::whatsapp_store::BotDomainContext),
}

async fn persist_and_queue_whatsapp_batch_inner(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
    history_progress: Option<(WhatsAppService, AppHandle)>,
    service: WhatsAppService,
    inbound_context: Option<GuardedInboundContext>,
    #[cfg(test)] attachments_override: Option<&std::path::Path>,
) -> Result<(usize, usize, usize, Vec<String>), String> {
    let profile_conversations = conversations.clone();
    let profile_messages = messages
        .iter()
        .filter(|message| message.extraction_status != "control")
        .cloned()
        .collect::<Vec<_>>();
    let confirmed_history_messages = confirmed_history_message_count(
        messages
            .iter()
            .map(|message| (message.origin, message.extraction_status.as_str())),
    );
    let confirmed_message_identities =
        confirmed_history_message_identities(messages.iter().map(|message| {
            (
                message.conversation_key.as_str(),
                message.origin,
                message.extraction_status.as_str(),
                message.message_key.as_str(),
            )
        }));
    let media_messages = messages
        .iter()
        .filter(|message| message.media.is_some() && message.extraction_status != "control")
        .cloned()
        .collect::<Vec<_>>();
    let persisted = if let Some(context) = inbound_context {
        if !conversations.is_empty() || messages.len() != 1 {
            return Err("Guarded inbound replay requires one message".into());
        }
        match context {
            #[cfg(any())]
            GuardedInboundContext::Signal(context) => {
                crate::whatsapp_store::persist_whatsapp_message_with_inbound_baseline(
                    executor,
                    messages[0].clone(),
                    context,
                    #[cfg(test)]
                    attachments_override,
                )
                .await?
            }
            GuardedInboundContext::Bot(context) => {
                crate::whatsapp_store::persist_whatsapp_message_with_bot_baseline(
                    executor,
                    messages[0].clone(),
                    context,
                    #[cfg(test)]
                    attachments_override,
                )
                .await?
            }
        }
    } else {
        #[cfg(not(test))]
        {
            persist_whatsapp_batch(executor, conversations, messages.clone()).await?
        }
        #[cfg(test)]
        {
            crate::whatsapp_store::persist_whatsapp_batch_with_failure(
                executor,
                conversations,
                messages.clone(),
                || Ok(()),
                None,
                attachments_override,
            )
            .await?
        }
    };
    let profile_executor = executor.clone();
    let profile_client = client.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = sync_whatsapp_profile_images(
            &profile_executor,
            &profile_client,
            profile_conversations,
            profile_messages
                .iter()
                .flat_map(|message| {
                    [
                        (!message.sender_is_self).then(|| message.sender_identity.clone()),
                        (!message.recipient_is_self && !message.recipient_is_conversation)
                            .then(|| message.recipient_identity.clone()),
                    ]
                    .into_iter()
                    .flatten()
                })
                .collect(),
            false,
        )
        .await
        {
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] profile image sync had errors: {error}"),
            );
        }
    });
    if !media_messages.is_empty() {
        let media_executor = executor.clone();
        let media_client = client.clone();
        let recovery_running = service.history_recovery_running.clone();
        let history_progress = history_progress.filter(|_| {
            media_messages
                .iter()
                .any(|message| message.origin == "history")
        });
        tauri::async_runtime::spawn(async move {
            if recovery_running.load(Ordering::Acquire) {
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[whatsapp] deferred {} media downloads during history recovery; pending status is durable",
                        media_messages.len()
                    ),
                );
                return;
            }
            let mut media_failures = 0usize;
            let media_total = media_messages.len();
            for (index, message) in media_messages.into_iter().enumerate() {
                if recovery_running.load(Ordering::Acquire) {
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] deferred {} remaining media downloads during history recovery; pending status is durable",
                            media_total.saturating_sub(index)
                        ),
                    );
                    break;
                }
                let Some(media) = message.media.as_ref() else {
                    continue;
                };
                let message_iri = crate::whatsapp_store::stable_iri(
                    "WhatsAppMessage",
                    &format!("{}|{}", message.conversation_key, message.message_key),
                );
                let should_download =
                    match claim_whatsapp_media_download(&media_executor, message_iri.clone()).await
                    {
                        Ok(should_download) => should_download,
                        Err(error) => {
                            media_failures += 1;
                            crate::commands::log_backend(
                                "error",
                                &format!(
                                    "[whatsapp] could not claim media download for {}: {error}",
                                    message.message_key
                                ),
                            );
                            continue;
                        }
                    };
                if !should_download {
                    continue;
                }
                if message.payload_type == "audioStickerMessage" {
                    match download_audio_sticker_parts(
                        &media_executor,
                        &media_client,
                        &message,
                        &message_iri,
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => media_failures += 1,
                        Err(error) => {
                            media_failures += 1;
                            let _ = set_whatsapp_media_status_by_iri(
                                &media_executor,
                                message_iri,
                                "retry_pending_persistence",
                            )
                            .await;
                            crate::commands::log_backend(
                                "warn",
                                &format!("[whatsapp] audio sticker processing failed: {error}"),
                            );
                        }
                    }
                    continue;
                }
                match download_media_with_reupload(&media_client, &message, media).await {
                    Ok(bytes) => {
                        match persist_whatsapp_media_attachment(
                            &media_executor,
                            &message,
                            media,
                            bytes,
                        )
                        .await
                        {
                            Ok(_) => {}
                            Err(error) => {
                                media_failures += 1;
                                let _ = set_whatsapp_media_status(
                                    &media_executor,
                                    &message,
                                    "retry_pending_persistence",
                                )
                                .await;
                                crate::commands::log_backend(
                                    "error",
                                    &format!(
                                        "[whatsapp] failed to persist media for message {}: {error}",
                                        message.message_key
                                    ),
                                );
                            }
                        }
                    }
                    Err(error) => {
                        media_failures += 1;
                        let media_status = whatsapp_media_failure_status(&error);
                        if let Err(status_error) =
                            set_whatsapp_media_status(&media_executor, &message, media_status).await
                        {
                            crate::commands::log_backend(
                                "error",
                                &format!(
                                    "[whatsapp] failed to mark media download status: {status_error}"
                                ),
                            );
                        }
                        crate::commands::log_backend(
                            "error",
                            &format!(
                                "[whatsapp] media download failed for message {}: {error}",
                                message.message_key
                            ),
                        );
                    }
                }
            }
            let history_failures = media_failures;
            if history_failures > 0 {
                if let Some((service, app)) = history_progress {
                    let _sync_guard = service.history_sync_lock.lock().await;
                    let mut snapshot = service.snapshot().history_sync;
                    snapshot.media_failures += history_failures;
                    service.set_history_sync(snapshot.clone());
                    if let Err(error) = persist_history_sync(&media_executor, &snapshot).await {
                        crate::commands::log_backend(
                            "error",
                            &format!(
                                "[whatsapp] could not persist async media failure count: {error}"
                            ),
                        );
                    }
                    let _ = app.emit("whatsapp:history-sync", snapshot);
                }
            }
            if media_failures > 0 {
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[whatsapp] async media phase completed with {media_failures} retryable failures"
                    ),
                );
                let history_sync_events = service
                    .history_sync_events
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                if let Some(history_sync_events) = history_sync_events {
                    schedule_whatsapp_media_retry(
                        service,
                        media_executor,
                        media_client,
                        history_sync_events,
                    );
                }
            }
        });
    }
    Ok((
        persisted,
        0,
        confirmed_history_messages,
        confirmed_message_identities,
    ))
}

type MediaReuploadObserver = Arc<dyn Fn(&'static str, &'static str) + Send + Sync>;

async fn media_download_flow<D, DF, R, RF, F, FF>(
    download: D,
    request: R,
    redownload: F,
    observe: MediaReuploadObserver,
) -> Result<Vec<u8>, String>
where
    D: FnOnce() -> DF,
    DF: std::future::Future<Output = Result<Vec<u8>, String>>,
    R: FnOnce(String, MediaReuploadObserver) -> RF,
    RF: std::future::Future<Output = Result<MediaRetryResult, String>>,
    F: FnOnce(String) -> FF,
    FF: std::future::Future<Output = Result<Vec<u8>, String>>,
{
    let original_error = match download().await {
        Ok(bytes) => return Ok(bytes),
        Err(error) if !error.contains("403") => return Err(error),
        Err(error) => error,
    };
    observe("preparing", "http_403");
    let response = request(original_error.clone(), observe.clone()).await;
    let outcome = match &response {
        Ok(MediaRetryResult::Success { .. }) => "accepted",
        Ok(MediaRetryResult::NotFound) => "not_found",
        Ok(MediaRetryResult::DecryptionError) => "decryption_error",
        Ok(MediaRetryResult::GeneralError) => "remote_error",
        Err(error) if error.contains("reupload request timed out") => "timeout",
        Err(error) if error.contains("session is not logged in") => "disconnected",
        Err(_) => "request_error",
    };
    observe("response", outcome);
    let direct_path = match response? {
        MediaRetryResult::Success { direct_path, .. } => direct_path,
        MediaRetryResult::NotFound => {
            return Err("media_retry_not_found: WhatsApp não encontrou a mídia".into());
        }
        MediaRetryResult::DecryptionError => {
            return Err("media_retry_decryption_error: chave recusada pelo WhatsApp".into());
        }
        MediaRetryResult::GeneralError => {
            return Err(format!("media_retry_http_403: {original_error}"));
        }
    };
    observe("downloading", "");
    let result = redownload(direct_path).await;
    observe(
        "finished",
        if result.is_ok() {
            "success"
        } else {
            "download_error"
        },
    );
    result
}

async fn download_media_with_reupload(
    client: &whatsapp_rust::Client,
    message: &IncomingWhatsAppMessage,
    media: &IncomingWhatsAppMedia,
) -> Result<Vec<u8>, String> {
    let started = std::time::Instant::now();
    let observer: MediaReuploadObserver = Arc::new(move |phase, outcome| {
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] media_reupload phase={phase} outcome={outcome} elapsed_ms={}",
                started.elapsed().as_millis()
            ),
        )
    });
    media_download_flow(
        || media.download(client),
        |original_error, observe| async move {
            let downloadable = media.downloadable();
            let media_key = downloadable
                .media_key()
                .ok_or_else(|| format!("media_retry_key_missing: {original_error}"))?;
            downloadable
                .file_sha256()
                .ok_or_else(|| format!("media_retry_key_missing: {original_error}"))?;
            downloadable
                .file_enc_sha256()
                .ok_or_else(|| format!("media_retry_key_missing: {original_error}"))?;
            downloadable
                .file_length()
                .ok_or_else(|| format!("media_retry_key_missing: {original_error}"))?;
            let mut key_parts = message.message_key.split('|');
            let message_id = key_parts.next().unwrap_or_default();
            let from_me = key_parts.nth(1).unwrap_or_default() == "true";
            if message_id.is_empty() {
                return Err(format!("media_retry_key_missing: {original_error}"));
            }
            let chat_jid = Jid::from_str(&message.conversation_key)
                .map_err(|error| format!("media_retry_key_missing: {error}"))?;
            let participant = if message.recipient_is_conversation && !message.sender_is_self {
                Some(
                    Jid::from_str(&message.sender_identity)
                        .map_err(|error| format!("media_retry_key_missing: {error}"))?,
                )
            } else {
                None
            };
            let message_id = whatsapp_rust::MessageId::new(message_id)
                .map_err(|_| format!("media_retry_key_missing: {original_error}"))?;
            let target = whatsapp_rust::MessageRef::new(
                &chat_jid,
                message_id,
                participant.as_ref(),
                from_me,
            )
            .map_err(|_| format!("media_retry_key_missing: {original_error}"))?;
            let media_key: &[u8; 32] = media_key
                .try_into()
                .map_err(|_| format!("media_retry_key_missing: {original_error}"))?;
            observe("requesting", "");
            client
                .media_reupload()
                .request(&MediaReuploadRequest {
                    target,
                    media_key,
                })
                .await
                .map_err(map_media_reupload_error)
        },
        |direct_path| async move {
            let downloadable = media.downloadable();
            let media_key = downloadable.media_key().ok_or("media_retry_key_missing")?;
            let file_sha256 = downloadable
                .file_sha256()
                .ok_or("media_retry_key_missing")?;
            let file_enc_sha256 = downloadable
                .file_enc_sha256()
                .ok_or("media_retry_key_missing")?;
            let file_length = downloadable
                .file_length()
                .ok_or("media_retry_key_missing")?;
            let params = DownloadParams::encrypted(
                direct_path,
                media_key,
                file_sha256,
                file_enc_sha256,
                file_length,
                downloadable.app_info(),
            )
            .map_err(|error| format!("media_retry_http_403: {error}"))?;
            client
                .download(
                    &params,
                    whatsapp_rust::download::DownloadLimits::default(),
                )
                .await
                .map_err(|error| format!("media_retry_http_403: {error}"))
        },
        observer,
    )
    .await
}

fn map_media_reupload_error(error: MediaReuploadError) -> String {
    match error {
        MediaReuploadError::Timeout { .. } => "media_retry_http_403: reupload request timed out".into(),
        MediaReuploadError::NotLoggedIn => {
            "media_retry_pending: WhatsApp session is not logged in".into()
        }
        MediaReuploadError::Client(error) => format!("media_retry_pending: {error}"),
        _ => "media_retry_pending: reupload failed".into(),
    }
}

async fn download_audio_sticker_parts(
    executor: &DbExecutor,
    client: &whatsapp_rust::Client,
    message: &IncomingWhatsAppMessage,
    message_iri: &str,
) -> Result<bool, String> {
    let raw = message
        .raw_payload
        .as_deref()
        .ok_or("Audio sticker source payload missing")?;
    let source = whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(raw)
        .map_err(|_| "Audio sticker source payload invalid")?;
    let (sticker, audio) = audio_sticker_parts(source.get_base_message())
        .ok_or("Audio sticker source components missing")?;
    let pending = whatsapp_audio_sticker_pending_parts(executor, message_iri.to_owned()).await?;
    for role in pending {
        let media = match role {
            "sticker" => IncomingWhatsAppMedia::Sticker(sticker.clone()),
            "audio" => IncomingWhatsAppMedia::Audio(audio.clone()),
            _ => return Err("Invalid audio sticker media role".into()),
        };
        match download_media_with_reupload(client, message, &media).await {
            Ok(bytes) => {
                if let Err(error) = persist_whatsapp_audio_sticker_part(
                    executor,
                    message_iri,
                    message,
                    &media,
                    bytes,
                    role,
                )
                .await
                {
                    set_whatsapp_audio_sticker_part_failure(
                        executor,
                        message_iri.to_owned(),
                        role,
                        "retry_pending_persistence",
                    )
                    .await?;
                    crate::commands::log_backend(
                        "warn",
                        &format!("[whatsapp] audio sticker media persistence failed: {error}"),
                    );
                }
            }
            Err(error) => {
                let status = whatsapp_media_failure_status(&error);
                set_whatsapp_audio_sticker_part_failure(
                    executor,
                    message_iri.to_owned(),
                    role,
                    status,
                )
                .await?;
                crate::commands::log_backend(
                    "warn",
                    &format!("[whatsapp] audio sticker {role} download failed: {error}"),
                );
            }
        }
    }
    reconcile_whatsapp_audio_sticker_status(executor, message_iri.to_owned()).await
}

async fn retry_stored_whatsapp_media(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    message_iri: String,
) -> Result<bool, String> {
    let Some(mut message) =
        load_whatsapp_message_for_media_retry(executor, message_iri.clone()).await?
    else {
        return Ok(false);
    };
    let Some(raw_payload) = message.raw_payload.as_deref() else {
        return Ok(false);
    };
    let raw_message =
        match whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(raw_payload) {
            Ok(raw_message) => raw_message,
            Err(_) => return Ok(false),
        };
    let Some(media) = media_source(raw_message.get_base_message()) else {
        return Ok(false);
    };
    message.media = Some(media.clone());
    if !claim_whatsapp_media_download(executor, message_iri.clone()).await? {
        return Ok(true);
    }
    if message.payload_type == "audioStickerMessage" {
        if let Err(error) =
            download_audio_sticker_parts(executor, client, &message, &message_iri).await
        {
            set_whatsapp_media_status_by_iri(executor, message_iri, "retry_pending_persistence")
                .await?;
            return Err(error);
        }
        return Ok(true);
    }
    match download_media_with_reupload(client, &message, &media).await {
        Ok(bytes) => {
            crate::whatsapp_store::persist_whatsapp_retried_media_attachment(
                executor,
                &message_iri,
                &message,
                &media,
                bytes,
            )
            .await?;
        }
        Err(error) => {
            let status = whatsapp_media_failure_status(&error);
            set_whatsapp_media_status_by_iri(executor, message_iri, status).await?;
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] stored media retry failed: {error}"),
            );
        }
    }
    Ok(true)
}

async fn retry_stored_whatsapp_status_media(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    status_iri: String,
) -> Result<bool, String> {
    let Some(mut status) =
        load_whatsapp_status_for_media_retry(executor, status_iri.clone()).await?
    else {
        set_whatsapp_status_media_status(executor, status_iri, "unavailable_missing_payload")
            .await?;
        return Ok(false);
    };
    let Some(raw_payload) = status.raw_payload.as_deref() else {
        set_whatsapp_status_media_status(executor, status_iri, "unavailable_missing_payload")
            .await?;
        return Ok(false);
    };
    let raw_message =
        match whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(raw_payload) {
            Ok(message) => message,
            Err(error) => {
                set_whatsapp_status_media_status(
                    executor,
                    status_iri,
                    "unavailable_invalid_payload",
                )
                .await?;
                return Err(format!("could not decode stored status payload: {error}"));
            }
        };
    let Some(media) = media_source(raw_message.get_base_message()) else {
        set_whatsapp_status_media_status(executor, status_iri, "unavailable_media_not_found")
            .await?;
        return Ok(false);
    };
    if !claim_whatsapp_status_media_download(executor, status_iri.clone()).await? {
        return Ok(true);
    }
    status.media = Some(media.clone());
    match media.download(client).await {
        Ok(bytes) => {
            persist_whatsapp_status_media_attachment(executor, &status, &media, bytes).await?;
        }
        Err(error) => {
            set_whatsapp_status_media_status(executor, status_iri, "retry_pending_download")
                .await?;
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] status media retry failed: {error}"),
            );
        }
    }
    Ok(true)
}

fn whatsapp_media_failure_status(error: &str) -> &'static str {
    if error.contains("media_retry_not_found") {
        "unavailable_not_found"
    } else if error.contains("media_retry_decryption_error") {
        "unavailable_decryption_error"
    } else if error.contains("media_retry_key_missing") {
        "unavailable_key_missing"
    } else if error.contains("media_retry_unsupported") {
        "unavailable_unsupported"
    } else if error.contains("media_retry_http_403") {
        "retry_pending_http_403"
    } else {
        "retry_pending"
    }
}

async fn sync_whatsapp_profile_images(
    executor: &DbExecutor,
    client: &whatsapp_rust::Client,
    conversations: Vec<IncomingWhatsAppConversation>,
    identities: Vec<String>,
    report_results: bool,
) -> Result<WhatsAppProfileImageBackfillResult, String> {
    let download_client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(3))
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|error| format!("Could not prepare profile image client: {error}"))?;

    let group_keys = conversations
        .iter()
        .filter(|conversation| conversation.key.ends_with("@g.us"))
        .map(|conversation| conversation.key.clone())
        .chain(std::iter::empty())
        .collect::<std::collections::BTreeSet<_>>();
    let group_targets = group_keys
        .into_iter()
        .filter_map(|key| Jid::from_str(&key).ok().map(|jid| (key, jid)))
        .collect::<Vec<_>>();
    let mut missing_group_targets = Vec::new();
    for (key, jid) in group_targets {
        let target_iri = crate::whatsapp_store::stable_iri("WhatsAppConversation", &key);
        if whatsapp_profile_image_needed(executor, target_iri).await? {
            missing_group_targets.push((key, jid));
        }
    }
    let group_targets = missing_group_targets;
    let mut group_requested = 0usize;
    let mut group_pictures_returned = 0usize;
    let mut group_images_saved = 0usize;
    let mut failures = 0usize;
    let mut disconnected = false;
    let mut retry_group_photos = false;
    // Large history batches can contain many groups. Keep protocol requests
    // small because the server timed out on a 20-group IQ in the live session.
    // Stop promptly if a failed request leaves the client disconnected.
    for group_chunk in group_targets.chunks(5) {
        if !client.is_connected() {
            crate::commands::log_backend(
                "warn",
                "[whatsapp] profile image backfill paused because the client disconnected",
            );
            disconnected = true;
            break;
        }
        group_requested += group_chunk.len();
        let group_jids = group_chunk
            .iter()
            .map(|(_, jid)| jid.clone())
            .collect::<Vec<_>>();
        let deadline = whatsapp_rust::wacore::protocol::keepalive::DEAD_SOCKET_TIME / 2;
        match tokio::time::timeout(
            deadline,
            client
                .groups()
                .get_profile_pictures(group_jids, PictureType::Image),
        )
        .await
        {
            Ok(Ok(pictures)) => {
                group_pictures_returned += pictures
                    .iter()
                    .filter(|picture| picture.url.is_some())
                    .count();
                for picture in pictures {
                    let Some(url) = picture.url else {
                        continue;
                    };
                    let target_iri = crate::whatsapp_store::stable_iri(
                        "WhatsAppConversation",
                        &picture.group_jid.to_string(),
                    );
                    if !whatsapp_profile_image_needed(executor, target_iri.clone()).await? {
                        continue;
                    }
                    match download_whatsapp_profile_image(&download_client, &url).await {
                        Ok((mime, bytes)) => {
                            persist_whatsapp_profile_image(
                                executor,
                                target_iri,
                                "Grupo do WhatsApp".into(),
                                mime,
                                bytes,
                            )
                            .await?;
                            group_images_saved += 1;
                        }
                        Err(error) => {
                            failures += 1;
                            crate::commands::log_backend(
                                "warn",
                                &format!(
                                    "[whatsapp] could not download group profile image: {error}"
                                ),
                            );
                        }
                    }
                }
            }
            Ok(Err(error)) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!(
                        "[whatsapp] could not query profile images for a chunk of {} groups: {error}",
                        group_chunk.len()
                    ),
                );
                if !client.is_connected() {
                    break;
                }
            }
            Err(_) => {
                failures += 1;
                retry_group_photos = true;
                crate::commands::log_backend(
                    "warn",
                    "[whatsapp] group profile image query timed out; retry scheduled",
                );
                // Continue with contacts; retry missing groups in the background.
                break;
            }
        }
    }

    if !client.is_connected() {
        if report_results {
            crate::commands::log_backend(
                "info",
                "[whatsapp] contact profile image backfill deferred until the next connection",
            );
        }
        return Ok(WhatsAppProfileImageBackfillResult {
            state: "interrupted".into(),
            groups_requested: group_requested,
            group_urls_returned: group_pictures_returned,
            group_images_saved,
            people_requested: 0,
            people_images_returned: 0,
            people_images_saved: 0,
            failures,
            retry_group_photos,
        });
    }

    let people = resolve_whatsapp_profile_targets(executor, identities).await?;
    let mut people_requested = 0usize;
    let mut people_pictures_returned = 0usize;
    let mut people_images_saved = 0usize;
    for person in people.into_iter().filter(|person| person.needs_image) {
        if !client.is_connected() {
            crate::commands::log_backend(
                "warn",
                "[whatsapp] contact profile image backfill paused because the client disconnected",
            );
            disconnected = true;
            break;
        }
        let Ok(jid) = Jid::from_str(&person.source_identity) else {
            continue;
        };
        people_requested += 1;
        let picture = match client
            .pictures()
            .lookup(whatsapp_rust::ProfilePictureRequest::new(
                whatsapp_rust::ProfilePictureTarget::Contact(&jid),
                whatsapp_rust::ProfilePictureType::Full,
            ))
            .await
        {
            Ok(whatsapp_rust::ProfilePictureLookup::Found(picture)) => picture,
            Ok(whatsapp_rust::ProfilePictureLookup::Unchanged)
            | Ok(whatsapp_rust::ProfilePictureLookup::NotFound)
            | Ok(whatsapp_rust::ProfilePictureLookup::NotAuthorized) => continue,
            Ok(_) => continue,
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!("[whatsapp] could not query a contact profile image: {error}"),
                );
                if !client.is_connected() {
                    break;
                }
                continue;
            }
        };
        match download_whatsapp_profile_image(&download_client, &picture.url).await {
            Ok((mime, bytes)) => {
                people_pictures_returned += 1;
                persist_whatsapp_profile_image(
                    executor,
                    person.iri,
                    person.display_name,
                    mime,
                    bytes,
                )
                .await?;
                people_images_saved += 1;
            }
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!("[whatsapp] could not download a contact profile image: {error}"),
                )
            }
        }
    }
    if report_results {
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] existing profile image backfill: groups {group_requested} requested, {group_pictures_returned} URLs returned, {group_images_saved} saved; people {people_requested} requested, {people_pictures_returned} URLs returned, {people_images_saved} saved"
            ),
        );
    }
    Ok(WhatsAppProfileImageBackfillResult {
        state: if disconnected || !client.is_connected() {
            "interrupted".into()
        } else {
            "completed".into()
        },
        groups_requested: group_requested,
        group_urls_returned: group_pictures_returned,
        group_images_saved,
        people_requested,
        people_images_returned: people_pictures_returned,
        people_images_saved,
        failures,
        retry_group_photos,
    })
}

async fn download_whatsapp_profile_image(
    client: &reqwest::Client,
    url: &str,
) -> Result<(String, Vec<u8>), String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| format!("Invalid profile image URL: {error}"))?;
    if parsed.scheme() != "https" {
        return Err("WhatsApp profile image URL must use HTTPS".into());
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if !(host == "whatsapp.net"
        || host.ends_with(".whatsapp.net")
        || host == "fbcdn.net"
        || host.ends_with(".fbcdn.net"))
    {
        return Err("WhatsApp profile image URL is outside the expected media domains".into());
    }
    let mut response = client
        .get(parsed)
        .send()
        .await
        .map_err(|error| format!("Profile image request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Profile image returned HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > 5 * 1024 * 1024)
    {
        return Err("Profile image exceeds 5 MB".into());
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|mime| {
            matches!(
                *mime,
                "image/jpeg" | "image/png" | "image/webp" | "image/gif"
            )
        })
        .ok_or_else(|| "WhatsApp profile image has an unsupported content type".to_string())?
        .to_string();
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Profile image download failed: {error}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > 5 * 1024 * 1024 {
            return Err("Profile image exceeds 5 MB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err("WhatsApp returned an empty profile image".into());
    }
    Ok((mime, bytes))
}

fn message_payload_type(message: &whatsapp_rust::waproto::whatsapp::Message) -> String {
    if audio_sticker_parts(message.get_base_message()).is_some() {
        return "audioStickerMessage".into();
    }
    let variants = [
        (message.conversation.is_some(), "conversation"),
        (
            message.sender_key_distribution_message.is_set(),
            "senderKeyDistributionMessage",
        ),
        (message.image_message.is_set(), "imageMessage"),
        (message.contact_message.is_set(), "contactMessage"),
        (message.location_message.is_set(), "locationMessage"),
        (
            message.extended_text_message.is_set(),
            "extendedTextMessage",
        ),
        (message.document_message.is_set(), "documentMessage"),
        (message.audio_message.is_set(), "audioMessage"),
        (message.video_message.is_set(), "videoMessage"),
        (message.call.is_set(), "call"),
        (message.chat.is_set(), "chat"),
        (
            message.contacts_array_message.is_set(),
            "contactsArrayMessage",
        ),
        (
            message.highly_structured_message.is_set(),
            "highlyStructuredMessage",
        ),
        (
            message
                .fast_ratchet_key_sender_key_distribution_message
                .is_set(),
            "fastRatchetKeySenderKeyDistributionMessage",
        ),
        (message.send_payment_message.is_set(), "sendPaymentMessage"),
        (
            message.live_location_message.is_set(),
            "liveLocationMessage",
        ),
        (
            message.request_payment_message.is_set(),
            "requestPaymentMessage",
        ),
        (
            message.decline_payment_request_message.is_set(),
            "declinePaymentRequestMessage",
        ),
        (
            message.cancel_payment_request_message.is_set(),
            "cancelPaymentRequestMessage",
        ),
        (message.template_message.is_set(), "templateMessage"),
        (message.sticker_message.is_set(), "stickerMessage"),
        (
            message.audio_sticker_message.is_set(),
            "audioStickerMessage",
        ),
        (message.group_invite_message.is_set(), "groupInviteMessage"),
        (
            message.template_button_reply_message.is_set(),
            "templateButtonReplyMessage",
        ),
        (message.product_message.is_set(), "productMessage"),
        (message.device_sent_message.is_set(), "deviceSentMessage"),
        (message.message_context_info.is_set(), "messageContextInfo"),
        (message.list_message.is_set(), "listMessage"),
        (message.view_once_message.is_set(), "viewOnceMessage"),
        (message.order_message.is_set(), "orderMessage"),
        (
            message.list_response_message.is_set(),
            "listResponseMessage",
        ),
        (message.ephemeral_message.is_set(), "ephemeralMessage"),
        (message.invoice_message.is_set(), "invoiceMessage"),
        (message.buttons_message.is_set(), "buttonsMessage"),
        (
            message.buttons_response_message.is_set(),
            "buttonsResponseMessage",
        ),
        (
            message.payment_invite_message.is_set(),
            "paymentInviteMessage",
        ),
        (message.interactive_message.is_set(), "interactiveMessage"),
        (message.reaction_message.is_set(), "reactionMessage"),
        (
            message.sticker_sync_rmr_message.is_set(),
            "stickerSyncRmrMessage",
        ),
        (
            message.interactive_response_message.is_set(),
            "interactiveResponseMessage",
        ),
        (
            message.poll_creation_message.is_set(),
            "pollCreationMessage",
        ),
        (message.poll_update_message.is_set(), "pollUpdateMessage"),
        (message.keep_in_chat_message.is_set(), "keepInChatMessage"),
        (
            message.document_with_caption_message.is_set(),
            "documentWithCaptionMessage",
        ),
        (
            message.request_phone_number_message.is_set(),
            "requestPhoneNumberMessage",
        ),
        (message.view_once_message_v2.is_set(), "viewOnceMessageV2"),
        (message.enc_reaction_message.is_set(), "encReactionMessage"),
        (message.edited_message.is_set(), "editedMessage"),
        (
            message.view_once_message_v2_extension.is_set(),
            "viewOnceMessageV2Extension",
        ),
        (
            message.poll_creation_message_v2.is_set(),
            "pollCreationMessageV2",
        ),
        (
            message.scheduled_call_creation_message.is_set(),
            "scheduledCallCreationMessage",
        ),
        (
            message.group_mentioned_message.is_set(),
            "groupMentionedMessage",
        ),
        (message.pin_in_chat_message.is_set(), "pinInChatMessage"),
        (
            message.poll_creation_message_v3.is_set(),
            "pollCreationMessageV3",
        ),
        (
            message.scheduled_call_edit_message.is_set(),
            "scheduledCallEditMessage",
        ),
        (message.ptv_message.is_set(), "ptvMessage"),
        (message.bot_invoke_message.is_set(), "botInvokeMessage"),
        (message.call_log_messsage.is_set(), "callLogMesssage"),
        (
            message.message_history_bundle.is_set(),
            "messageHistoryBundle",
        ),
        (message.enc_comment_message.is_set(), "encCommentMessage"),
        (message.bcall_message.is_set(), "bcallMessage"),
        (
            message.lottie_sticker_message.is_set(),
            "lottieStickerMessage",
        ),
        (message.event_message.is_set(), "eventMessage"),
        (
            message.enc_event_response_message.is_set(),
            "encEventResponseMessage",
        ),
        (message.comment_message.is_set(), "commentMessage"),
        (
            message.newsletter_admin_invite_message.is_set(),
            "newsletterAdminInviteMessage",
        ),
        (message.placeholder_message.is_set(), "placeholderMessage"),
        (
            message.secret_encrypted_message.is_set(),
            "secretEncryptedMessage",
        ),
        (message.album_message.is_set(), "albumMessage"),
        (message.event_cover_image.is_set(), "eventCoverImage"),
        (message.sticker_pack_message.is_set(), "stickerPackMessage"),
        (
            message.status_mention_message.is_set(),
            "statusMentionMessage",
        ),
        (
            message.poll_result_snapshot_message.is_set(),
            "pollResultSnapshotMessage",
        ),
        (
            message.poll_creation_option_image_message.is_set(),
            "pollCreationOptionImageMessage",
        ),
        (
            message.associated_child_message.is_set(),
            "associatedChildMessage",
        ),
        (
            message.group_status_mention_message.is_set(),
            "groupStatusMentionMessage",
        ),
        (
            message.poll_creation_message_v4.is_set(),
            "pollCreationMessageV4",
        ),
        (message.status_add_yours.is_set(), "statusAddYours"),
        (message.group_status_message.is_set(), "groupStatusMessage"),
        (
            message.rich_response_message.is_set(),
            "richResponseMessage",
        ),
        (
            message.status_notification_message.is_set(),
            "statusNotificationMessage",
        ),
        (
            message.limit_sharing_message.is_set(),
            "limitSharingMessage",
        ),
        (message.bot_task_message.is_set(), "botTaskMessage"),
        (message.question_message.is_set(), "questionMessage"),
        (
            message.message_history_notice.is_set(),
            "messageHistoryNotice",
        ),
        (
            message.group_status_message_v2.is_set(),
            "groupStatusMessageV2",
        ),
        (
            message.bot_forwarded_message.is_set(),
            "botForwardedMessage",
        ),
        (
            message.status_question_answer_message.is_set(),
            "statusQuestionAnswerMessage",
        ),
        (
            message.question_reply_message.is_set(),
            "questionReplyMessage",
        ),
        (
            message.question_response_message.is_set(),
            "questionResponseMessage",
        ),
        (
            message.status_quoted_message.is_set(),
            "statusQuotedMessage",
        ),
        (
            message.status_sticker_interaction_message.is_set(),
            "statusStickerInteractionMessage",
        ),
        (
            message.poll_creation_message_v5.is_set(),
            "pollCreationMessageV5",
        ),
        (
            message.newsletter_follower_invite_message_v2.is_set(),
            "newsletterFollowerInviteMessageV2",
        ),
        (
            message.poll_result_snapshot_message_v3.is_set(),
            "pollResultSnapshotMessageV3",
        ),
        (
            message.newsletter_admin_profile_message.is_set(),
            "newsletterAdminProfileMessage",
        ),
        (
            message.newsletter_admin_profile_message_v2.is_set(),
            "newsletterAdminProfileMessageV2",
        ),
        (message.spoiler_message.is_set(), "spoilerMessage"),
        (
            message.poll_creation_message_v6.is_set(),
            "pollCreationMessageV6",
        ),
        (
            message.conditional_reveal_message.is_set(),
            "conditionalRevealMessage",
        ),
        (
            message.poll_add_option_message.is_set(),
            "pollAddOptionMessage",
        ),
        (message.event_invite_message.is_set(), "eventInviteMessage"),
        (message.group_root_key_share.is_set(), "groupRootKeyShare"),
        (
            message.payment_reminder_message.is_set(),
            "paymentReminderMessage",
        ),
        (
            message.split_payment_message.is_set(),
            "splitPaymentMessage",
        ),
        (
            message.newsletter_admin_profile_status_message.is_set(),
            "newsletterAdminProfileStatusMessage",
        ),
        (
            message.root_secret_distribute_message.is_set(),
            "rootSecretDistributeMessage",
        ),
        (
            message.protocol_message.is_set(),
            message
                .protocol_message
                .as_option()
                .and_then(|protocol| protocol.r#type)
                .map(protocol_message_payload_type)
                .unwrap_or("protocolMessage"),
        ),
    ];
    variants
        .into_iter()
        .find_map(|(present, kind)| present.then(|| kind.to_string()))
        .unwrap_or_else(|| "unknown".to_string())
}

fn protocol_message_payload_type(
    kind: whatsapp_rust::waproto::whatsapp::message::protocol_message::Type,
) -> &'static str {
    use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type;
    match kind {
        Type::MESSAGE_EDIT => "protocolMessage:MessageEdit",
        Type::GROUP_MEMBER_LABEL_CHANGE => "protocolMessage:GroupMemberLabelChange",
        Type::REVOKE => "protocolMessage:Revoke",
        Type::HISTORY_SYNC_NOTIFICATION => "protocolMessage:HistorySyncNotification",
        Type::APP_STATE_SYNC_KEY_SHARE => "protocolMessage:AppStateSyncKeyShare",
        Type::APP_STATE_SYNC_KEY_REQUEST => "protocolMessage:AppStateSyncKeyRequest",
        Type::PEER_DATA_OPERATION_REQUEST_RESPONSE_MESSAGE => {
            "protocolMessage:PeerDataOperationResponse"
        }
        Type::INITIAL_SECURITY_NOTIFICATION_SETTING_SYNC => {
            "protocolMessage:InitialSecurityNotificationSettingSync"
        }
        _ => "protocolMessage:Other",
    }
}

fn media_type(
    message: &whatsapp_rust::waproto::whatsapp::Message,
    media: Option<&IncomingWhatsAppMedia>,
) -> Option<String> {
    if audio_sticker_parts(message).is_some() {
        return Some("audio_sticker".into());
    }
    match media? {
        IncomingWhatsAppMedia::Image(_) => Some("image".into()),
        IncomingWhatsAppMedia::Video(video) if video.gif_playback == Some(true) => {
            Some("gif".into())
        }
        IncomingWhatsAppMedia::Video(_) if message.ptv_message.is_set() => {
            Some("video_note".into())
        }
        IncomingWhatsAppMedia::Video(_) => Some("video".into()),
        IncomingWhatsAppMedia::Audio(_) => Some("audio".into()),
        IncomingWhatsAppMedia::Document(_) => Some("document".into()),
        IncomingWhatsAppMedia::Sticker(sticker)
            if is_audio_sticker_mime(sticker.mimetype.as_deref().unwrap_or_default()) =>
        {
            Some("audio_sticker".into())
        }
        IncomingWhatsAppMedia::Sticker(_) => Some("sticker".into()),
    }
}

fn is_audio_sticker_mime(mime_type: &str) -> bool {
    mime_type
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().to_ascii_lowercase().starts_with("audio/"))
}

pub(crate) fn group_invite_caption(
    invite: &whatsapp_rust::waproto::whatsapp::message::GroupInviteMessage,
) -> Option<String> {
    let caption = invite.caption.as_ref()?;
    let mut words = caption
        .split_whitespace()
        .filter(|word| !word.to_ascii_lowercase().contains("chat.whatsapp.com/"))
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(code) = invite.invite_code.as_ref().filter(|code| !code.is_empty()) {
        words = words.replace(code, "");
    }
    (!words.trim().is_empty()).then(|| words.trim().to_owned())
}

fn structured_message_text(message: &whatsapp_rust::waproto::whatsapp::Message) -> String {
    if let Some(location) = message.location_message.as_option() {
        let name = location.name.as_deref().unwrap_or_default();
        return match (location.degrees_latitude, location.degrees_longitude) {
            (Some(latitude), Some(longitude)) if name.is_empty() => {
                format!("Localização: {latitude}, {longitude}")
            }
            (Some(latitude), Some(longitude)) => format!("{name} · {latitude}, {longitude}"),
            _ if !name.is_empty() => name.to_string(),
            _ => String::new(),
        };
    }
    if let Some(location) = message.live_location_message.as_option() {
        if let Some(caption) = location
            .caption
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            return caption.to_string();
        }
        if let (Some(latitude), Some(longitude)) =
            (location.degrees_latitude, location.degrees_longitude)
        {
            return format!("Localização: {latitude}, {longitude}");
        }
    }
    if let Some(contact) = message.contact_message.as_option() {
        return contact
            .display_name
            .clone()
            .or_else(|| contact.vcard.clone())
            .unwrap_or_default();
    }
    if let Some(invite) = message.group_invite_message.as_option() {
        return group_invite_caption(invite)
            .or_else(|| invite.group_name.clone())
            .unwrap_or_default();
    }
    if let Some(event) = message.event_message.as_option() {
        return event.name.clone().unwrap_or_default();
    }
    if let Some(product) = message.product_message.as_option() {
        return product
            .product
            .as_option()
            .and_then(|product| product.title.clone())
            .or_else(|| product.body.clone())
            .unwrap_or_default();
    }
    if let Some(order) = message.order_message.as_option() {
        return order
            .order_title
            .clone()
            .or_else(|| order.message.clone())
            .unwrap_or_default();
    }
    if let Some(response) = message.template_button_reply_message.as_option() {
        return response.selected_display_text.clone().unwrap_or_default();
    }
    if let Some(response) = message.list_response_message.as_option() {
        return response.title.clone().unwrap_or_default();
    }
    if let Some(response) = message.interactive_response_message.as_option() {
        return response
            .body
            .as_option()
            .and_then(|body| body.text.clone())
            .unwrap_or_default();
    }
    if let Some(response) = message.buttons_response_message.as_option() {
        return match response.response.as_ref() {
            Some(whatsapp_rust::waproto::whatsapp::message::buttons_response_message::Response::SelectedDisplayText(text)) => text.clone(),
            _ => String::new(),
        };
    }
    if let Some(reaction) = message.reaction_message.as_option() {
        return reaction.text.clone().unwrap_or_default();
    }
    if let Some(poll) = message
        .poll_creation_message
        .as_option()
        .or_else(|| message.poll_creation_message_v2.as_option())
        .or_else(|| message.poll_creation_message_v3.as_option())
        .or_else(|| message.poll_creation_message_v5.as_option())
        .or_else(|| message.poll_creation_message_v6.as_option())
    {
        return poll.name.clone().unwrap_or_default();
    }
    String::new()
}

fn message_extraction_status(
    payload_type: &str,
    content: &str,
    media: Option<&IncomingWhatsAppMedia>,
) -> String {
    if matches!(
        payload_type,
        "locationMessage"
            | "liveLocationMessage"
            | "pollCreationMessage"
            | "pollCreationMessageV2"
            | "pollCreationMessageV3"
            | "pollCreationMessageV5"
            | "pollCreationMessageV6"
    ) {
        return "available".into();
    }
    if !content.trim().is_empty() {
        return "available".into();
    }
    if media.is_some() {
        return "pending_extraction".into();
    }
    if payload_type == "placeholderMessage" {
        return "unavailable".into();
    }
    if matches!(
        payload_type,
        "protocolMessage"
            | "protocolMessage:Revoke"
            | "protocolMessage:HistorySyncNotification"
            | "protocolMessage:AppStateSyncKeyShare"
            | "protocolMessage:AppStateSyncKeyRequest"
            | "protocolMessage:PeerDataOperationResponse"
            | "protocolMessage:InitialSecurityNotificationSettingSync"
            | "protocolMessage:Other"
            | "protocolMessage:MessageEdit"
            | "protocolMessage:GroupMemberLabelChange"
            | "call"
            | "chat"
            | "senderKeyDistributionMessage"
            | "fastRatchetKeySenderKeyDistributionMessage"
            | "messageContextInfo"
            | "keepInChatMessage"
            | "messageHistoryNotice"
    ) {
        return "control".into();
    }
    if payload_type == "unknown" {
        return "unsupported".into();
    }
    "unsupported".into()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn hub_shares_only_overlapping_reads_at_the_same_snapshot() {
        let reads = super::HubConversationReads::default();
        let key = |snapshot_tx, after| super::HubConversationReadKey {
            snapshot_tx,
            after,
            limit: Some(20),
        };
        let (first, shared) = reads.share(key(10, None)).unwrap();
        assert!(!shared);
        let (same, shared) = reads.share(key(10, None)).unwrap();
        assert!(shared);
        assert!(std::sync::Arc::ptr_eq(&first, &same));
        let (_, shared) = reads.share(key(11, None)).unwrap();
        assert!(!shared);
        let after = super::WhatsAppHubCursor {
            sort_value: "2026-01-01".into(),
            subject: "foundation:ExampleConversation".into(),
        };
        let (_, shared) = reads.share(key(10, Some(after))).unwrap();
        assert!(!shared);

        first.get_or_init(|| async { Ok("result".into()) }).await;
        assert_eq!(same.get(), first.get());
        drop(first);
        drop(same);
        let (next, shared) = reads.share(key(10, None)).unwrap();
        assert!(!shared);
        assert!(next.get().is_none());
    }

    #[tokio::test]
    async fn raw_derivation_full_queue_and_transient_failure_keep_acknowledgement() {
        let states = std::sync::Mutex::new(std::collections::HashMap::new());
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let first = ("scope".to_string(), "first".to_string());
        let second = ("scope".to_string(), "second".to_string());
        states
            .lock()
            .unwrap()
            .insert(first.clone(), super::RawDerivationState::Acknowledged);
        states
            .lock()
            .unwrap()
            .insert(second.clone(), super::RawDerivationState::Acknowledged);
        assert!(super::enqueue_raw_derivation(
            &states,
            &tx,
            "first".into(),
            "scope".into(),
            "account".into()
        ));
        assert!(!super::enqueue_raw_derivation(
            &states,
            &tx,
            "second".into(),
            "scope".into(),
            "account".into()
        ));
        assert!(matches!(
            states.lock().unwrap().get(&second),
            Some(super::RawDerivationState::Acknowledged)
        ));
        rx.recv().await.unwrap();
        assert!(super::enqueue_raw_derivation(
            &states,
            &tx,
            "second".into(),
            "scope".into(),
            "account".into()
        ));
        super::settle_raw_derivation(&states, first.clone(), true);
        rx.recv().await.unwrap();
        assert!(super::enqueue_raw_derivation(
            &states,
            &tx,
            "first".into(),
            "scope".into(),
            "account".into()
        ));
        assert!(matches!(
            states.lock().unwrap().get(&first),
            Some(super::RawDerivationState::Queued)
        ));
    }

    #[tokio::test]
    async fn history_staging_precedes_account_and_failure_cannot_produce_proof() {
        let committed = std::sync::atomic::AtomicBool::new(false);
        let staged = super::stage_history_before_account(
            async {
                committed.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok::<_, String>("proof")
            },
            None,
        )
        .await
        .unwrap();
        assert!(committed.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            staged.is_none(),
            "no account must defer without a receipt guard"
        );
        let failed = super::stage_history_before_account(
            async { Err::<(), _>("commit failed".to_string()) },
            Some("account".to_string()),
        )
        .await;
        assert!(
            failed.is_err(),
            "a failed commit must not produce a receipt guard"
        );
    }

    #[test]
    fn connected_snapshot_requires_active_client() {
        assert_eq!(
            super::visible_connection_state("connected".into(), false),
            "disconnected"
        );
        assert_eq!(
            super::visible_connection_state("connected".into(), true),
            "connected"
        );
        assert_eq!(
            super::visible_connection_state("disconnected".into(), false),
            "disconnected"
        );
    }

    #[test]
    fn send_readiness_distinguishes_local_runtime_failures() {
        assert_eq!(
            super::WhatsAppService::default().send_client().err(),
            Some("client_absent")
        );
        assert_eq!(
            super::send_client_readiness(false, true, true),
            Err("supervisor_stopped")
        );
        assert_eq!(
            super::send_client_readiness(true, false, true),
            Err("receiver_stopped")
        );
        assert_eq!(
            super::send_client_readiness(true, true, false),
            Err("transport_disconnected")
        );
        assert_eq!(super::send_client_readiness(true, true, true), Ok(()));
    }

    #[test]
    fn status_event_and_command_snapshot_do_not_report_stale_connected() {
        let service = super::WhatsAppService::default();
        service.state.lock().unwrap().state = "connected".into();
        assert_eq!(service.snapshot().state, "connected");
        assert!(service.connected_client().is_none());
        assert_eq!(service.connection_status_snapshot().state, "disconnected");
        assert_eq!(
            service
                .reconcile_connection_snapshot(service.snapshot())
                .state,
            "disconnected"
        );
        service.state.lock().unwrap().state = "awaiting_qr".into();
        assert_eq!(service.connection_status_snapshot().state, "awaiting_qr");
    }

    #[test]
    fn late_pair_success_cannot_downgrade_connected_or_terminal_state() {
        let mut state = super::SessionState::default();
        state.lifecycle_id = Some("current".into());
        for name in ["connected", "error", "revoked"] {
            state.state = name.into();
            assert!(!super::may_apply_pair_success(&state, "current"));
        }
        state.state = "awaiting_qr".into();
        assert!(super::may_apply_pair_success(&state, "current"));
        assert!(!super::may_apply_pair_success(&state, "old"));
    }
    #[test]
    fn reordered_lifecycle_events_cannot_override_newer_state_or_terminal_error() {
        let mut state = super::SessionState::default();
        state.lifecycle_id = Some("current".into());
        state.state = "connected".into();
        assert!(super::accept_lifecycle_sequence(&mut state, "current", 3));
        state.state = "reconnecting".into();
        assert!(!super::accept_lifecycle_sequence(&mut state, "current", 2));
        assert!(!super::accept_lifecycle_sequence(&mut state, "old", 99));
        assert_eq!(state.state, "reconnecting");
        assert!(super::accept_lifecycle_sequence(&mut state, "current", 4));
        state.state = "connected".into();
        assert!(!super::accept_lifecycle_sequence(&mut state, "current", 3));
        assert_eq!(state.state, "connected");
        for terminal in ["error", "revoked"] {
            assert!(!super::may_reconnect_after_disconnect(terminal));
        }
        assert!(super::may_reconnect_after_disconnect("connected"));
    }

    #[tokio::test]
    async fn client_completion_serializes_effects_with_attempt_replacement() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let service = WhatsAppService::default();
        let reports = AtomicUsize::new(0);
        service.install_lifecycle("old").await;
        service.state.lock().unwrap().state = "reconnecting".into();
        service.install_lifecycle("new").await;
        service.state.lock().unwrap().state = "connected".into();
        assert!(!service
            .complete_client_attempt("old", || async {
                reports.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await
            .unwrap());
        assert_eq!(service.snapshot().state, "connected");
        assert_eq!(reports.load(Ordering::SeqCst), 0);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let completion = service.complete_client_attempt("new", || async {
            reports.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(());
            let _ = release_rx.await;
            Ok(())
        });
        let replacement = async {
            entered_rx.await.unwrap();
            assert_eq!(service.snapshot().state, "error");
            assert!(service.reconnect_transition.try_lock().is_err());
            let _ = release_tx.send(());
            service.install_lifecycle("next").await;
        };
        let (result, ()) = tokio::join!(completion, replacement);
        assert!(result.unwrap());
        assert_eq!(reports.load(Ordering::SeqCst), 1);
        assert_eq!(
            service.state.lock().unwrap().lifecycle_id.as_deref(),
            Some("next")
        );
        assert!(!service
            .complete_client_attempt("new", || async { panic!("stale report") })
            .await
            .unwrap());
    }
    #[test]
    fn reconnect_progress_never_moves_backwards() {
        let waiting = super::ReconnectProgressView {
            attempt: 2,
            stage: "waitingBackoff",
            retry_in_ms: Some(1000),
        };
        assert!(super::reconnect_progress_is_newer(
            Some(&waiting),
            2,
            "connecting"
        ));
        assert!(!super::reconnect_progress_is_newer(
            Some(&waiting),
            1,
            "connecting"
        ));
        let connecting = super::ReconnectProgressView {
            attempt: 2,
            stage: "connecting",
            retry_in_ms: None,
        };
        assert!(!super::reconnect_progress_is_newer(
            Some(&connecting),
            2,
            "waitingBackoff"
        ));
        assert!(super::reconnect_progress_is_newer(
            Some(&connecting),
            3,
            "waitingBackoff"
        ));
    }
    #[test]
    fn raw_occurrence_identity_is_stable_and_preserves_unproven_revisions() {
        use whatsapp_rust::waproto::whatsapp::MessageKey;
        let key = wa_struct!(MessageKey {
            remote_jid: Some("person@s.whatsapp.net".into()),
            id: Some("id".into()),
            from_me: Some(false),
            ..Default::default()
        });
        let identity = |key, bytes: &[u8], page, path| {
            super::history_raw_occurrence_identity("session", "message", key, bytes, page, path)
        };
        assert_eq!(
            identity(Some(&key), b"original", "page-a", "/1"),
            identity(Some(&key), b"original", "page-b", "/9")
        );
        assert_ne!(
            identity(Some(&key), b"original", "page-a", "/1"),
            identity(Some(&key), b"edited", "page-a", "/1")
        );
        assert_ne!(
            identity(None, b"original", "page-a", "/1"),
            identity(None, b"original", "page-b", "/1")
        );
        let mut group = key.clone();
        group.remote_jid = Some("group@g.us".into());
        assert_ne!(
            identity(Some(&group), b"original", "page-a", "/1"),
            identity(Some(&group), b"original", "page-b", "/1")
        );
    }

    #[test]
    fn raw_history_indexes_wire_occurrence_without_interpretation() {
        use std::io::Write;
        use whatsapp_rust::waproto::{
            protobuf::{Message, MessageField},
            whatsapp as wa,
        };
        let message = wa_struct!(wa::WebMessageInfo {
            key: MessageField::some(wa_struct!(wa::MessageKey {
                remote_jid: Some("fixture@s.whatsapp.net".into()),
                id: Some("test-id".into()),
                from_me: Some(false),
                ..Default::default()
            })),
            message: MessageField::some(wa_struct!(wa::Message {
                conversation: Some("test".into()),
                ..Default::default()
            })),
            message_timestamp: Some(1_800_000_000),
            ..Default::default()
        });
        let page = wa_struct!(wa::HistorySync {
            conversations: vec![wa_struct!(wa::Conversation {
                id: "fixture@s.whatsapp.net".into(),
                messages: vec![wa_struct!(wa::HistorySyncMsg {
                    message: MessageField::some(message),
                    ..Default::default()
                })],
                ..Default::default()
            })],
            ..Default::default()
        });
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zlib.write_all(&page.encode_to_vec()).unwrap();
        let raw = zlib.finish().unwrap();
        let (events, conclusive) = super::history_raw_occurrences(&raw, "+15551234567").unwrap();
        assert!(conclusive);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1, "/2:1/2:1/1:1");
        assert_eq!(events[0].4.message_id.as_deref(), Some("test-id"));
        assert_eq!(events[0].4.timestamp_ms, Some(1_800_000_000_000));
    }

    #[test]
    fn raw_history_occurrences_are_sorted_newest_first_with_missing_dates_last() {
        use std::io::Write;
        use whatsapp_rust::waproto::protobuf::Message;
        use whatsapp_rust::waproto::{protobuf::MessageField, whatsapp as wa};
        let message = |id: &str, timestamp: Option<u64>| wa_struct!(wa::HistorySyncMsg {
            message: MessageField::some(wa_struct!(wa::WebMessageInfo {
                key: MessageField::some(wa_struct!(wa::MessageKey {
                    remote_jid: Some("fixture@s.whatsapp.net".into()),
                    id: Some(id.into()),
                    from_me: Some(false),
                    ..Default::default()
                })),
                message_timestamp: timestamp,
                ..Default::default()
            })),
            ..Default::default()
        });
        let page = wa_struct!(wa::HistorySync {
            conversations: vec![wa_struct!(wa::Conversation {
                id: "fixture@s.whatsapp.net".into(),
                messages: vec![
                    message("old", Some(10)),
                    message("unknown", None),
                    message("new", Some(20)),
                ],
                ..Default::default()
            })],
            ..Default::default()
        });
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        zlib.write_all(&page.encode_to_vec()).unwrap();
        let raw = zlib.finish().unwrap();
        let (events, conclusive) = super::history_raw_occurrences(&raw, "+15551234567").unwrap();
        assert!(conclusive);
        let ordered = events
            .iter()
            .map(|event| event.4.message_id.as_deref().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ordered, vec!["new", "old", "unknown"]);
        assert_eq!(events[2].4.timestamp_ms, None);
    }
    #[test]
    fn replay_service_does_not_retain_live_bot_slot() {
        let service = super::WhatsAppService::default();
        let weak_slot = std::sync::Arc::downgrade(&service.bot);
        let replay = service.detached_replay_service();
        assert!(std::sync::Arc::ptr_eq(
            &service.history_recovery_running,
            &replay.history_recovery_running
        ));
        assert!(!std::sync::Arc::ptr_eq(&service.bot, &replay.bot));
        drop(service);
        assert!(weak_slot.upgrade().is_none());
        drop(replay);
    }
    #[test]
    fn inbound_content_requires_an_explicit_persistable_classification() {
        assert!(super::can_persist_inbound_content("available"));
        assert!(super::can_persist_inbound_content("pending_extraction"));
        for status in ["control", "unsupported", "unavailable", "unknown", ""] {
            assert!(!super::can_persist_inbound_content(status));
        }
    }

    #[test]
    fn inbound_plain_text_rejects_additional_fields() {
        let message = wa_struct!(whatsapp_rust::waproto::whatsapp::Message {
            conversation: Some("a".into()),
            ..Default::default()
        });
        assert!(super::is_exact_supported_inbound(
            &[0x0a, 0x01, b'a'],
            &message
        ));
        assert!(!super::is_exact_supported_inbound(
            &[0x0a, 0x01, b'a', 0x10, 0x01],
            &message
        ));
        assert!(!super::is_exact_supported_inbound(
            &[0x0a, 0x01, b'a', 0xb8, 0x3e, 0x01],
            &message
        ));
    }

    #[test]
    fn inbound_media_accepts_single_recognized_payload_and_rejects_mixed() {
        use whatsapp_rust::waproto::protobuf::{Message, MessageField};
        use whatsapp_rust::waproto::whatsapp as wa;
        let image = wa_struct!(wa::message::ImageMessage {
            caption: Some("imagem".into()),
            ..Default::default()
        });
        let mut message = wa_struct!(wa::Message {
            image_message: MessageField::some(image),
            ..Default::default()
        });
        assert!(super::is_exact_supported_inbound(
            &message.encode_to_vec(),
            &message
        ));
        message.conversation = Some("texto extra".into());
        assert!(!super::is_exact_supported_inbound(
            &message.encode_to_vec(),
            &message
        ));
    }

    #[test]
    fn inbound_media_requires_metadata_to_recover_content() {
        use whatsapp_rust::waproto::whatsapp as wa;
        let mut image = wa::message::ImageMessage::default();
        assert!(!super::inbound_media_has_recovery_metadata(
            &super::IncomingWhatsAppMedia::Image(image.clone())
        ));
        image.media_key = Some(vec![1; 32]);
        image.file_sha256 = Some(vec![2; 32]);
        image.file_enc_sha256 = Some(vec![3; 32]);
        image.file_length = Some(32);
        assert!(super::inbound_media_has_recovery_metadata(
            &super::IncomingWhatsAppMedia::Image(image)
        ));
    }

    #[test]
    fn inbound_document_caption_wrapper_accepts_only_its_document() {
        use whatsapp_rust::waproto::protobuf::{Message, MessageField};
        use whatsapp_rust::waproto::whatsapp as wa;
        let document = wa_struct!(wa::Message {
            document_message: MessageField::some(wa_struct!(wa::message::DocumentMessage {
                caption: Some("legenda".into()),
                ..Default::default()
            })),
            ..Default::default()
        });
        let mut wrapper = wa_struct!(wa::Message {
            document_with_caption_message: MessageField::some(wa_struct!(wa::message::FutureProofMessage {
                message: MessageField::some(document),
                ..Default::default()
            })),
            ..Default::default()
        });
        assert!(super::is_exact_supported_inbound(
            &wrapper.encode_to_vec(),
            &wrapper
        ));
        wrapper.conversation = Some("outro conteúdo".into());
        assert!(!super::is_exact_supported_inbound(
            &wrapper.encode_to_vec(),
            &wrapper
        ));
    }

    #[test]
    fn inbound_revoke_is_accepted_only_as_a_pure_control() {
        use wa::message::protocol_message::Type;
        use whatsapp_rust::waproto::protobuf::{Message, MessageField};
        use whatsapp_rust::waproto::whatsapp as wa;
        let protocol = wa_struct!(wa::message::ProtocolMessage {
            r#type: Some(Type::REVOKE),
            ..Default::default()
        });
        let mut message = wa_struct!(wa::Message {
            protocol_message: MessageField::some(protocol),
            ..Default::default()
        });
        assert!(super::is_exact_supported_inbound(
            &message.encode_to_vec(),
            &message
        ));
        message.conversation = Some("outro conteúdo".into());
        assert!(!super::is_exact_supported_inbound(
            &message.encode_to_vec(),
            &message
        ));
    }

    #[test]
    fn inbound_group_label_requires_matching_group_and_participant() {
        use whatsapp_rust::waproto::protobuf::MessageField;
        use whatsapp_rust::waproto::whatsapp as wa;
        let mut protocol = wa_struct!(wa::message::ProtocolMessage {
            r#type: Some(wa::message::protocol_message::Type::GROUP_MEMBER_LABEL_CHANGE),
            key: MessageField::some(wa_struct!(wa::MessageKey {
                remote_jid: Some("123@g.us".into()),
                participant: Some("456@lid".into()),
                ..Default::default()
            })),
            member_label: MessageField::some(wa_struct!(wa::MemberLabel {
                label: Some("nome".into()),
                ..Default::default()
            })),
            ..Default::default()
        });
        assert!(super::valid_group_label_control(&protocol, "123@g.us"));
        assert!(!super::valid_group_label_control(&protocol, "outro@g.us"));
        protocol.key.as_option_mut().unwrap().participant = None;
        assert!(!super::valid_group_label_control(&protocol, "123@g.us"));
    }

    #[tokio::test]
    async fn media_reupload_flow_handles_403_timeout_success_and_rejection() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        };
        let cases = ["timeout", "success", "not_found", "non_403"];
        for case in cases {
            let events = Arc::new(Mutex::new(Vec::new()));
            let captured = events.clone();
            let requests = Arc::new(AtomicUsize::new(0));
            let request_count = requests.clone();
            let downloads = Arc::new(AtomicUsize::new(0));
            let download_count = downloads.clone();
            let result = super::media_download_flow(
                || async move {
                    Err(if case == "non_403" {
                        "network failure"
                    } else {
                        "HTTP 403 private-canary"
                    }
                    .to_owned())
                },
                move |_, observe| async move {
                    request_count.fetch_add(1, Ordering::SeqCst);
                    observe("requesting", "");
                    match case {
                        "timeout" => Err(super::map_media_reupload_error(
                            super::MediaReuploadError::Timeout {
                                phase: whatsapp_rust::MediaReuploadPhase::Notification,
                            },
                        )),
                        "not_found" => Ok(super::MediaRetryResult::NotFound),
                        _ => Ok(super::MediaRetryResult::Success {
                            direct_path: "/fixture".into(),
                            message_secret: None,
                        }),
                    }
                },
                move |path| async move {
                    download_count.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(path, "/fixture");
                    Ok(b"media".to_vec())
                },
                Arc::new(move |phase, outcome| captured.lock().unwrap().push((phase, outcome))),
            )
            .await;
            let events = events.lock().unwrap();
            assert!(!format!("{events:?}").contains("private-canary"));
            match case {
                "timeout" => {
                    assert_eq!(
                        super::whatsapp_media_failure_status(result.as_ref().unwrap_err()),
                        "retry_pending_http_403"
                    );
                    assert_eq!(
                        *events,
                        vec![
                            ("preparing", "http_403"),
                            ("requesting", ""),
                            ("response", "timeout")
                        ]
                    );
                }
                "success" => {
                    assert_eq!(result.unwrap(), b"media");
                    assert_eq!(
                        *events,
                        vec![
                            ("preparing", "http_403"),
                            ("requesting", ""),
                            ("response", "accepted"),
                            ("downloading", ""),
                            ("finished", "success")
                        ]
                    );
                }
                "not_found" => {
                    assert_eq!(
                        super::whatsapp_media_failure_status(result.as_ref().unwrap_err()),
                        "unavailable_not_found"
                    );
                    assert_eq!(
                        *events,
                        vec![
                            ("preparing", "http_403"),
                            ("requesting", ""),
                            ("response", "not_found")
                        ]
                    );
                }
                _ => {
                    assert!(result.is_err());
                    assert!(events.is_empty());
                }
            }
            assert_eq!(
                requests.load(Ordering::SeqCst),
                usize::from(case != "non_403")
            );
            assert_eq!(
                downloads.load(Ordering::SeqCst),
                usize::from(case == "success")
            );
        }
    }

    #[test]
    fn audio_sticker_normalizes_both_parts_as_pending() {
        use whatsapp_rust::waproto::protobuf::Message as _;
        let bytes = [
            0xb2, 0x08, 10, 0x0a, 8, 0xd2, 0x01, 5, 0xd2, 0x01, 2, 0x0a, 0,
        ];
        let message = whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(&bytes).unwrap();
        let payload = super::message_payload_type(&message);
        assert_eq!(payload, "audioStickerMessage");
        let media = super::media_source(&message);
        assert!(matches!(
            &media,
            Some(super::IncomingWhatsAppMedia::Sticker(_))
        ));
        assert!(super::audio_sticker_parts(&message).is_some());
        assert_eq!(
            super::media_type(&message, None).as_deref(),
            Some("audio_sticker")
        );
        assert_eq!(
            super::message_extraction_status(&payload, "", media.as_ref()),
            "pending_extraction"
        );
    }

    #[tokio::test]
    async fn history_notification_fair_step_keeps_pending_moving_and_limits_revalidation() {
        let pending = std::cell::Cell::new(0usize);
        let settled = std::cell::Cell::new(0usize);
        let mut active = None;
        let step = super::history_notification_fair_step(
            &mut active,
            || async {
                pending.set(pending.get() + 1);
                true
            },
            |_| false,
            || async {
                settled.set(settled.get() + 1);
                Some("first".to_string())
            },
        )
        .await;
        assert_eq!(step, (true, false));
        for _ in 0..5 {
            let step = super::history_notification_fair_step(
                &mut active,
                || async {
                    pending.set(pending.get() + 1);
                    true
                },
                |_| true,
                || async {
                    settled.set(settled.get() + 1);
                    Some("unexpected".to_string())
                },
            )
            .await;
            assert_eq!(step, (true, true));
        }
        assert_eq!(settled.get(), 1);
        let step = super::history_notification_fair_step(
            &mut active,
            || async {
                pending.set(pending.get() + 1);
                true
            },
            |_| false,
            || async {
                settled.set(settled.get() + 1);
                Some("second".to_string())
            },
        )
        .await;
        assert_eq!(step, (true, false));
        assert_eq!(pending.get(), 7);
        assert_eq!(settled.get(), 2);
        assert_eq!(active.as_deref(), Some("second"));
    }

    #[test]
    fn history_sync_type_requires_valid_original_wire() {
        use std::io::Write;
        let compress = |wire: &[u8]| {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(wire).unwrap();
            encoder.finish().unwrap()
        };
        assert_eq!(
            super::history_sync_type_from_wire(&compress(&[8, 0])),
            Some(0)
        );
        assert_eq!(
            super::history_sync_type_from_wire(&compress(&[8, 6])),
            Some(6)
        );
        assert_eq!(
            super::history_sync_type_from_wire(&compress(&[8, 127])),
            None
        );
        assert_eq!(super::history_sync_type_from_wire(&compress(&[])), None);
        assert_eq!(
            super::history_sync_type_from_wire(&compress(&[8, 0, 8, 1])),
            None
        );
        assert_eq!(
            super::history_sync_type_from_wire(&compress(&[8, 0, 0xa0, 0x06, 1])),
            None
        );
        assert_eq!(
            super::history_page_metadata_from_wire(&compress(&[8, 0])),
            Some(crate::whatsapp_store::HistoryPageWireMetadata::default())
        );
        assert_eq!(
            super::history_page_metadata_from_wire(&compress(&[8, 0, 40, 0, 48, 0])),
            Some(crate::whatsapp_store::HistoryPageWireMetadata {
                chunk_order: Some(0),
                progress: Some(0)
            })
        );
        assert_eq!(
            super::history_page_metadata_from_wire(&compress(&[8, 0, 48, 0, 48, 1])),
            None
        );
        assert_eq!(
            super::history_page_metadata_from_wire(&compress(&[
                8, 0, 48, 0x80, 0x80, 0x80, 0x80, 0x10
            ])),
            None
        );
    }

    #[test]
    fn history_events_skip_only_envelopes_with_wire_anomalies() {
        use std::io::Write;
        use whatsapp_rust::waproto::{
            protobuf::Message as _, protobuf::MessageField, whatsapp as wa,
        };
        fn field(tag: u8, value: &[u8]) -> Vec<u8> {
            let mut output = vec![(tag << 3) | 2];
            let mut length = value.len();
            while length >= 128 {
                output.push((length as u8 & 0x7f) | 0x80);
                length >>= 7;
            }
            output.push(length as u8);
            output.extend_from_slice(value);
            output
        }
        let info = wa_struct!(wa::WebMessageInfo {
            key: MessageField::some(wa_struct!(wa::MessageKey {
                id: Some(String::new()),
                from_me: Some(false),
                ..Default::default()
            })),
            reactions: vec![wa_struct!(wa::Reaction {
                text: Some(String::new()),
                sender_timestamp_ms: Some(0),
                unread: Some(false),
                ..Default::default()
            })],
            user_receipt: vec![wa_struct!(wa::UserReceipt {
                user_jid: String::new(),
                pending_device_jid: vec!["same".into(), "same".into()],
                ..Default::default()
            })],
            message: MessageField::some(wa_struct!(wa::Message {
                call_log_messsage: MessageField::some(wa_struct!(wa::message::CallLogMessage {
                    is_video: Some(false),
                    duration_secs: Some(0),
                    ..Default::default()
                })),
                ..Default::default()
            })),
            ..Default::default()
        });
        let good = info.encode_to_vec();
        let mut bad = good.clone();
        bad.extend_from_slice(&[0xf8, 0x07, 0x01]);
        let mut conversation = field(1, b"fixture");
        conversation.extend(field(2, &field(1, &good)));
        conversation.extend(field(2, &field(1, &bad)));
        let mut history = vec![0x08, 0x00];
        history.extend(field(2, &conversation));
        let mut compressor =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        compressor.write_all(&history).unwrap();
        let events =
            super::history_events_from_wire(&compressor.finish().unwrap(), "foundation:RawFixture")
                .unwrap();
        assert_eq!(events.len(), 3);
        assert!(events
            .iter()
            .all(|event| event.occurrence_path.starts_with("/2:1/2:1/1:1/")));
        assert!(events
            .iter()
            .any(|event| event.occurrence_path.ends_with("/41:1")));
        assert!(events
            .iter()
            .any(|event| event.occurrence_path.ends_with("/40:1")));
        assert!(events
            .iter()
            .any(|event| event.occurrence_path.ends_with("/2:1/69:1")));
    }
    #[test]
    fn history_rejects_unclassified_payloads_and_revocations() {
        let mut stats = super::HistoryPageParseStats::default();
        assert!(!stats.has_unclassified());
        stats.ignored_revocations = 1;
        assert!(stats.has_unclassified());
        stats.ignored_revocations = 0;
        stats.unclassified_payloads = 1;
        assert!(stats.has_unclassified());
        stats.unclassified_payloads = 0;
        stats.duplicate_identity = 1;
        assert!(stats.has_unclassified());
    }

    #[tokio::test]
    async fn failed_history_page_stages_before_reject_and_never_acks() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ack = calls.clone();
        let reject = calls.clone();
        let stage = calls.clone();
        let payload = Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
            bytes::Bytes::from_static(b"invalid"),
            7,
            0,
            None,
            None,
        ));
        let result = super::process_history_page_with_failure(
            payload,
            super::HistoryPageTelemetry::default(),
            async |mut receiver| {
                while receiver.recv().await.is_some() {}
                None
            },
            || async { Ok(()) },
            || {},
            || async move {
                ack.lock().unwrap().push("ack");
                Ok(())
            },
            || async move {
                reject.lock().unwrap().push("reject");
                Ok(())
            },
            || async move {
                stage.lock().unwrap().push("stage");
            },
        )
        .await
        .unwrap();
        assert!(!result);
        assert_eq!(*calls.lock().unwrap(), vec!["stage", "reject"]);
    }
    #[test]
    fn live_and_pdo_directions_remain_unknown_without_raw_provenance() {
        use whatsapp_rust::wacore::types::{events::InboundMessage, message::MessageInfo};
        use whatsapp_rust::waproto::whatsapp as wa;
        for from_me in [false, true] {
            for pdo in [false, true] {
                let mut info = MessageInfo::default();
                info.id = "fixture".into();
                info.source.chat = "5511999999999@s.whatsapp.net".parse().unwrap();
                info.source.sender = "5511999999999@s.whatsapp.net".parse().unwrap();
                info.source.is_from_me = from_me;
                info.unavailable_request_id = pdo.then(|| "fixture".into());
                let message = wa_struct!(wa::Message {
                    conversation: Some("fixture".into()),
                    ..Default::default()
                });
                let inbound = InboundMessage::builder()
                    .message(std::sync::Arc::new(message))
                    .info(std::sync::Arc::new(info))
                    .build();
                assert_eq!(
                    super::normalize_live_message(&inbound)
                        .unwrap()
                        .direction_observed,
                    None
                );
            }
        }
    }
    #[test]
    fn history_observation_excludes_identifiers_and_preserves_unknown_fields() {
        let payload = whatsapp_rust::wacore::types::events::LazyHistorySync::new(
            bytes::Bytes::from_static(b"private-content-canary"),
            22,
            123,
            None,
            None,
        )
        .with_peer_data_request_session_id(Some("private-request-canary".into()));
        let telemetry = super::HistoryPageTelemetry::default();
        assert!(uuid::Uuid::parse_str(&telemetry.trace).is_ok());
        let mut stats = super::HistoryPageParseStats::default();
        stats.end_type_absent = 1;
        let line = super::history_observation_line(
            &telemetry.trace,
            payload.sync_type(),
            payload.chunk_order(),
            payload.progress(),
            &stats,
            0,
            &super::HistoryPageAccounting::default(),
            "inconclusive",
            "rejected",
            "unknown",
            None,
        );
        assert!(!line.contains("private-content-canary"));
        assert!(!line.contains("private-request-canary"));
        assert!(line.contains("sync_type=123"));
        assert!(line.contains("chunk_order=None"));
        assert!(line.contains("progress=None"));
        assert!(line.contains("end_type_absent=1"));
        assert!(line.contains("settlement=rejected"));
    }
    #[test]
    fn recovery_anchor_requires_one_matching_conversation_and_request() {
        let mut current = None;
        let mut multiple = false;
        super::record_page_conversation(&mut current, &mut multiple, "chat-a");
        super::record_page_conversation(&mut current, &mut multiple, "chat-a");
        let mut response = super::HistorySyncPageResult {
            request_id: Some("request-a".into()),
            processed: true,
            message_count: 2,
            inserted_count: 2,
            succeeded: true,
            oldest_message_anchor: Some((100, "message".into(), false)),
            anchor_conversation: current.clone(),
            multiple_conversations: multiple,
        };
        assert!(super::page_anchor_matches_conversation(
            &response,
            "chat-a",
            "request-a"
        ));
        assert!(!super::page_anchor_matches_conversation(
            &response,
            "chat-b",
            "request-a"
        ));
        assert!(!super::page_anchor_matches_conversation(
            &response,
            "chat-a",
            "request-b"
        ));
        assert!(!super::page_anchor_matches_conversation(
            &response, "chat-a", ""
        ));
        super::record_page_conversation(&mut current, &mut multiple, "chat-b");
        response.multiple_conversations = multiple;
        assert!(!super::page_anchor_matches_conversation(
            &response,
            "chat-a",
            "request-a"
        ));
        response.multiple_conversations = false;
        response.oldest_message_anchor = None;
        assert!(!super::page_anchor_matches_conversation(
            &response,
            "chat-a",
            "request-a"
        ));
    }
    #[test]
    fn empty_page_reconciliation_is_not_attributed_to_page() {
        let mut page = super::HistoryPageAccounting::default();
        assert_eq!(page.reconcile(0, 43), 43);
        assert_eq!(page.reconciliation_increase, 43);
        assert_eq!(page.new_commits_known, 0);
        page.record_success(4, 1);
        assert_eq!((page.new_commits_known, page.existing_or_updated), (1, 3));
        page.record_failure();
        assert!(page.unknown_commits_in_failed_batches);
        assert_eq!(page.new_commits_known, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn history_parser_reports_missing_categories_without_payloads() {
        use whatsapp_rust::waproto::{
            protobuf::Message as _, protobuf::MessageField, whatsapp as wa,
        };
        fn entry(info: wa::WebMessageInfo) -> wa::HistorySyncMsg {
            wa_struct!(wa::HistorySyncMsg {
                message: MessageField::some(info),
                ..Default::default()
            })
        }
        fn info(id: Option<&str>) -> wa::WebMessageInfo {
            wa_struct!(wa::WebMessageInfo {
                key: MessageField::some(wa_struct!(wa::MessageKey {
                    id: id.map(str::to_string),
                    from_me: match id {
                        Some("one") => Some(false),
                        Some("second") => Some(true),
                        _ => None,
                    },
                    ..Default::default()
                })),
                message: MessageField::some(wa_struct!(wa::Message {
                    conversation: Some("fixture".into()),
                    ..Default::default()
                })),
                ..Default::default()
            })
        }
        let missing_content_stub = wa_struct!(wa::WebMessageInfo {
            message_stub_type: Some(Default::default()),
            ..Default::default()
        });
        let missing_key = wa_struct!(wa::WebMessageInfo {
            message: MessageField::some(wa_struct!(wa::Message {
                conversation: Some("fixture".into()),
                ..Default::default()
            })),
            ..Default::default()
        });
        let control = wa_struct!(wa::WebMessageInfo {
            key: MessageField::some(wa_struct!(wa::MessageKey {
                id: Some("control".into()),
                ..Default::default()
            })),
            message: MessageField::some(wa_struct!(wa::Message {
                sender_key_distribution_message: MessageField::some(Default::default()),
                ..Default::default()
            })),
            ..Default::default()
        });
        let reaction = |id: &str, text: &str, simultaneous: bool| wa_struct!(wa::WebMessageInfo {
            key: MessageField::some(wa_struct!(wa::MessageKey {
                id: Some(id.into()),
                ..Default::default()
            })),
            message: MessageField::some(wa_struct!(wa::Message {
                conversation: simultaneous.then(|| "fixture-content".into()),
                reaction_message: MessageField::some(wa_struct!(wa::message::ReactionMessage {
                    text: Some(text.into()),
                    ..Default::default()
                })),
                ..Default::default()
            })),
            ..Default::default()
        });
        let sync = wa_struct!(wa::HistorySync {
            conversations: vec![
                wa_struct!(wa::Conversation {
                    id: "fixture@s.whatsapp.net".into(),
                    messages: vec![
                        wa::HistorySyncMsg::default(),
                        entry(wa::WebMessageInfo::default()),
                        entry(missing_content_stub),
                        entry(wa_struct!(wa::WebMessageInfo {
                            message_stub_type: Some(wa::web_message_info::StubType::REVOKE),
                            ..Default::default()
                        })),
                        entry(missing_key),
                        entry(info(None)),
                        entry(info(Some(""))),
                        entry(info(Some("one"))),
                        entry(info(Some("one"))),
                        entry(control),
                        entry(reaction("reaction", "x", false)),
                        entry(reaction("empty-reaction", "", false)),
                        entry(reaction("mixed-reaction", "x", true)),
                    ],
                    ..Default::default()
                }),
                wa_struct!(wa::Conversation {
                    id: "second@s.whatsapp.net".into(),
                    messages: vec![entry(info(Some("second")))],
                    ..Default::default()
                }),
            ],
            ..Default::default()
        });
        let encoded = sync.encode_to_vec();
        let mut zlib = vec![0x78, 0x01, 0x01];
        let len = encoded.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&encoded);
        let (mut a, mut b) = (1u32, 0u32);
        for byte in &encoded {
            a = (a + u32::from(*byte)) % 65521;
            b = (b + a) % 65521;
        }
        zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
        let count_payload = Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
            bytes::Bytes::from(zlib.clone()),
            encoded.len(),
            0,
            None,
            None,
        ));
        assert_eq!(super::count_history_messages(count_payload).unwrap(), 2);
        let telemetry = super::HistoryPageTelemetry::default();
        let stats = telemetry.parse.clone();
        let source_paths = telemetry.source_paths.clone();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
        let task = tokio::task::spawn_blocking(move || {
            let payload = Box::new(whatsapp_rust::wacore::types::events::LazyHistorySync::new(
                bytes::Bytes::from(zlib),
                encoded.len(),
                0,
                None,
                None,
            ));
            super::stream_history(payload, sender, stats, source_paths, "test".into())
        });
        let mut page_conversation = None;
        let mut multiple = false;
        while let Some((conversation, messages, _)) = receiver.recv().await {
            for message in &messages {
                let expected = if message.message_key.starts_with("one|") {
                    Some(false)
                } else if message.message_key.starts_with("second|") {
                    Some(true)
                } else {
                    None
                };
                assert_eq!(message.direction_observed, expected);
            }
            if messages
                .iter()
                .any(|message| message.extraction_status != "control")
            {
                super::record_page_conversation(
                    &mut page_conversation,
                    &mut multiple,
                    &conversation.key,
                );
            }
        }
        task.await.unwrap().unwrap();
        let stats = telemetry.parse.lock().unwrap().clone();
        assert_eq!(stats.end_type_absent, 2);
        assert_eq!(stats.missing_content_shapes.get(&0), Some(&2));
        assert_eq!(stats.missing_content_stub_types.get(&0), Some(&1));
        assert_eq!(stats.envelopes, 14);
        assert_eq!(stats.unclassified_payloads, 3);
        assert!(stats.has_unclassified());
        let paths = telemetry.source_paths.lock().unwrap();
        assert_eq!(paths.len(), 3);
        assert!(paths.values().any(|value| value == &["/2:1/2:8/1:1"]));
        assert!(paths.values().any(|value| value == &["/2:2/2:1/1:1"]));
        assert!(multiple);
        assert_eq!(stats.ignored_revocations, 1);
        assert_eq!(
            (
                stats.missing_envelope,
                stats.missing_content_stub,
                stats.missing_content_other,
                stats.missing_key,
                stats.missing_id,
                stats.empty_id,
                stats.duplicate_identity
            ),
            (1, 1, 1, 1, 1, 1, 1)
        );
        assert_eq!(
            (
                stats.decoded_messages,
                stats.decoded_controls,
                stats.decoded_statuses
            ),
            (2, 1, 0)
        );
    }

    #[test]
    fn missing_content_diagnostics_record_only_structural_presence() {
        use whatsapp_rust::waproto::{protobuf::MessageField, whatsapp as wa};
        let info = wa_struct!(wa::WebMessageInfo {
            key: MessageField::some(wa_struct!(wa::MessageKey {
                id: Some("private-fixture".into()),
                from_me: Some(false),
                ..Default::default()
            })),
            message_timestamp: Some(1_700_000_000),
            status: Some(wa::web_message_info::Status::READ),
            message_stub_type: Some(wa::web_message_info::StubType::CIPHERTEXT),
            ..Default::default()
        });
        let mut stats = super::HistoryPageParseStats::default();
        super::record_missing_content_shape(&mut stats, &info);
        assert_eq!(stats.missing_content_shapes.get(&31), Some(&1));
        assert_eq!(stats.missing_content_stub_types.get(&2), Some(&1));
        let output = format!(
            "{:?} {:?}",
            stats.missing_content_shapes, stats.missing_content_stub_types
        );
        assert!(!output.contains("private-fixture"));
        assert!(!output.contains("1700000000"));
    }

    #[test]
    fn bootstrap_anchor_ties_are_inconclusive_without_source_order() {
        let mut anchors = std::collections::BTreeMap::new();
        super::record_bootstrap_anchor(&mut anchors, "a", 100, "one", false);
        super::record_bootstrap_anchor(&mut anchors, "a", 100, "two", false);
        assert!(anchors["a"].1);
        super::record_bootstrap_anchor(&mut anchors, "a", 90, "older", false);
        assert!(!anchors["a"].1);
        super::record_bootstrap_anchor(&mut anchors, "a", 90, "older", true);
        assert!(anchors["a"].1);
        super::record_bootstrap_anchor(&mut anchors, "b", 0, "invalid", false);
        assert!(!anchors.contains_key("b"));
    }

    #[tokio::test]
    async fn history_processing_cancels_and_drops_guard_when_bot_stops() {
        struct Guard(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = Guard(dropped.clone());
        let (finished_tx, mut finished) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            super::process_while_history_bot_active(
                async move {
                    let _guard = guard;
                    std::future::pending::<()>().await;
                },
                &mut finished,
            )
            .await
        });
        tokio::task::yield_now().await;
        finished_tx.send(true).unwrap();
        assert!(!task.await.unwrap());
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn history_receiver_stops_with_bot_and_new_receiver_can_run() {
        let (finished_tx, mut finished) = tokio::sync::watch::channel(false);
        let (send, mut receive) = tokio::sync::mpsc::channel::<u32>(1);
        send.send(42).await.unwrap();
        assert!(matches!(
            super::next_history_delivery(async { receive.recv().await.ok_or(()) }, &mut finished)
                .await,
            super::HistoryReceiverStep::Delivery(42)
        ));
        finished_tx.send(true).unwrap();
        assert!(matches!(
            super::next_history_delivery(async { receive.recv().await.ok_or(()) }, &mut finished)
                .await,
            super::HistoryReceiverStep::Stopped
        ));
        let (_new_finished_tx, mut new_finished) = tokio::sync::watch::channel(false);
        let (new_send, mut new_receive) = tokio::sync::mpsc::channel::<u32>(1);
        new_send.send(9).await.unwrap();
        assert!(matches!(
            super::next_history_delivery(
                async { new_receive.recv().await.ok_or(()) },
                &mut new_finished
            )
            .await,
            super::HistoryReceiverStep::Delivery(9)
        ));
        drop(new_send);
        assert!(matches!(
            super::next_history_delivery(
                async { new_receive.recv().await.ok_or(()) },
                &mut new_finished
            )
            .await,
            super::HistoryReceiverStep::Closed
        ));
    }

    #[tokio::test]
    async fn bounded_history_waits_release_local_slots_after_timeout() {
        use futures_util::StreamExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let jobs = futures_util::stream::iter(0..10).map(|id| {
            let active = active.clone();
            let peak = peak.clone();
            async move {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                let waited = tokio::time::timeout(std::time::Duration::from_millis(15), async {
                    if id == 0 {
                        std::future::pending::<()>().await;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                })
                .await;
                active.fetch_sub(1, Ordering::SeqCst);
                (id, waited.is_err())
            }
        });
        let results: Vec<_> = super::bounded_history_jobs(jobs).collect().await;
        assert_eq!(results.len(), 10);
        assert_eq!(peak.load(Ordering::SeqCst), 4);
        assert!(results.contains(&(0, true)));
        assert!(results.iter().any(|(id, timed_out)| *id == 9 && !timed_out));
    }

    #[tokio::test]
    async fn receipt_settlement_waits_for_simulated_transport_and_propagates_failure() {
        let (send, receive) = tokio::sync::oneshot::channel::<Result<(), String>>();
        let settled = tokio::spawn(super::settle_history_page(
            true,
            || async move { receive.await.map_err(|e| e.to_string())? },
            || async { panic!("persisted page must not be rejected") },
        ));
        tokio::task::yield_now().await;
        assert!(!settled.is_finished());
        send.send(Err("simulated transport failure".into()))
            .unwrap();
        assert!(settled.await.unwrap().is_err());
    }

    #[test]
    fn deferred_coverage_deduplicates_chunks_and_rejects_conflicting_signals() {
        let deferred = std::sync::Mutex::new(std::collections::BTreeMap::new());
        let mut first = super::IncomingWhatsAppConversation {
            key: "chat-fixture".into(),
            name: None,
            source_name: None,
            display_name: None,
            history_end_type: Some(1),
        };
        let mut repeated = first.clone();
        let mut conflicting = first.clone();
        conflicting.history_end_type = Some(2);
        super::defer_history_coverage(&mut first, &deferred).unwrap();
        super::defer_history_coverage(&mut repeated, &deferred).unwrap();
        assert_eq!(deferred.lock().unwrap().len(), 1);
        assert!(super::defer_history_coverage(&mut conflicting, &deferred).is_err());
        assert_eq!(
            deferred
                .lock()
                .unwrap()
                .get("chat-fixture")
                .unwrap()
                .history_end_type,
            Some(1)
        );
    }

    #[tokio::test]
    async fn history_pages_share_the_same_serialization_lock() {
        let service = super::WhatsAppService::default();
        let first = service.history_sync_lock.lock().await;
        let other = service.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (entered_tx, mut entered_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = started_tx.send(());
            let _guard = other.history_sync_lock.lock().await;
            let _ = entered_tx.send(());
        });
        started_rx.await.unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut entered_rx)
                .await
                .is_err()
        );
        drop(first);
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
            .await
            .unwrap()
            .unwrap();
        task.await.unwrap();
    }

    use std::{
        collections::{HashMap, HashSet, VecDeque},
        str::FromStr,
        time::{Duration, Instant},
    };

    use super::{
        advance_history_pending_count, can_start_legacy_status_migration,
        canonical_whatsapp_conversation_key, confirmed_history_message_count,
        confirmed_history_message_identities, history_conversation_display_label,
        history_rate_reading, history_recovery_is_complete, history_total_after_page, image_result,
        initial_sync_terminal, is_audio_sticker_mime, is_history_rate_phase,
        is_stale_transient_session_state, is_whatsapp_group_key, is_whatsapp_hub_image_path,
        mark_history_sync_interrupted, normalized_phone_from_pn_jid, pending_after_persisted_batch,
        pending_count_for_page, phone_number_availability, profile_image_owner, progress_percent,
        remember_unique_history_message, remember_unique_history_rate_messages,
        should_record_history_rate, should_resume_history_recovery,
        should_retry_history_recovery_after_error, validate_profile_image_batch,
        whatsapp_group_title_from_result, whatsapp_media_failure_status,
        whatsapp_pairing_device_props, HistoryRateWindow, WhatsAppHistoryCoverageSummary,
        WhatsAppHistorySyncSnapshot, WhatsAppService, HISTORY_RATE_WINDOW,
        HISTORY_RECOVERY_DISCONNECTED_ERROR, HISTORY_RECOVERY_NO_RESPONSE_ERROR,
    };

    #[test]
    fn profile_image_lookup_batch_is_empty_or_at_most_one_hub_page() {
        assert!(validate_profile_image_batch(&[]).is_ok());
        let fifty = (0..50)
            .map(|index| format!("conversation:{index}"))
            .collect::<Vec<_>>();
        let fifty_one = (0..51)
            .map(|index| format!("conversation:{index}"))
            .collect::<Vec<_>>();
        assert!(validate_profile_image_batch(&fifty).is_ok());
        assert!(validate_profile_image_batch(&fifty_one).is_err());
        assert!(validate_profile_image_batch(&["same".into(), "same".into()]).is_err());
    }

    #[test]
    fn hub_image_response_uses_only_one_canonical_key_for_group_type() {
        let group_key = HashSet::from(["120363000000@g.us".to_string()]);
        let direct_key = HashSet::from(["5511999999999@s.whatsapp.net".to_string()]);
        let no_key = HashSet::new();
        let ambiguous_key = HashSet::from([
            "120363000000@g.us".to_string(),
            "5511999999999@s.whatsapp.net".to_string(),
        ]);

        assert!(is_whatsapp_group_key(
            canonical_whatsapp_conversation_key(&group_key).unwrap()
        ));
        assert!(!is_whatsapp_group_key(
            canonical_whatsapp_conversation_key(&direct_key).unwrap()
        ));
        assert_eq!(canonical_whatsapp_conversation_key(&no_key), Err("missing"));
        assert_eq!(
            canonical_whatsapp_conversation_key(&ambiguous_key),
            Err("ambiguous")
        );

        let group_without_photo = serde_json::to_value(image_result(
            "unavailable",
            None,
            Some(is_whatsapp_group_key(
                canonical_whatsapp_conversation_key(&group_key).unwrap(),
            )),
        ))
        .unwrap();
        assert_eq!(group_without_photo["isGroup"], true);
        assert_eq!(group_without_photo["status"], "unavailable");

        let direct_with_photo = serde_json::to_value(image_result(
            "ready",
            Some("/tmp/contact.png".into()),
            Some(is_whatsapp_group_key(
                canonical_whatsapp_conversation_key(&direct_key).unwrap(),
            )),
        ))
        .unwrap();
        assert_eq!(direct_with_photo["isGroup"], false);
        assert_eq!(direct_with_photo["status"], "ready");

        let ambiguous = serde_json::to_value(image_result("error", None, None)).unwrap();
        assert!(ambiguous.get("isGroup").is_none());
        assert_eq!(ambiguous["status"], "error");
        assert!(!is_whatsapp_group_key("Grupo da Família"));
    }

    #[test]
    fn profile_image_resolution_keeps_group_identity_and_requires_one_exact_person() {
        let people_by_key = HashMap::from([
            (
                "contact@s.whatsapp.net".into(),
                HashSet::from(["person:1".into()]),
            ),
            (
                "ambiguous@s.whatsapp.net".into(),
                HashSet::from(["person:2".into(), "person:3".into()]),
            ),
        ]);
        let person_iris = HashSet::from(["person:1".into(), "person:2".into(), "person:3".into()]);

        assert_eq!(
            profile_image_owner(
                "conversation:group",
                "group@g.us",
                &people_by_key,
                &person_iris
            ),
            Some("conversation:group".into())
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "contact@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            Some("person:1".into())
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "Contact@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            None
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "ambiguous@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            None
        );
        assert_eq!(
            profile_image_owner(
                "conversation:contact",
                "missing@s.whatsapp.net",
                &people_by_key,
                &person_iris
            ),
            None
        );
    }

    #[test]
    fn profile_image_path_rejects_unsupported_and_missing_files() {
        let path =
            std::env::temp_dir().join(format!("foundation-profile-{}.png", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"image fixture").expect("write fixture");
        let ready = is_whatsapp_hub_image_path(path.to_str().expect("utf8 path"))
            .expect("supported existing file");
        assert_eq!(ready, path.to_string_lossy());
        assert_eq!(
            is_whatsapp_hub_image_path("/tmp/not-an-image.txt"),
            Err("error")
        );
        assert_eq!(
            is_whatsapp_hub_image_path("/tmp/missing-foundation-profile.png"),
            Err("unavailable")
        );
        std::fs::remove_file(path).expect("remove fixture");
    }

    #[test]
    fn only_full_group_metadata_can_confirm_a_title_or_its_absence() {
        let jid = whatsapp_rust::Jid::from_str("120363000000000000@g.us").expect("valid group jid");
        let mut named = whatsapp_rust::GroupMetadata::new(jid.clone());
        named.subject = Some("Projeto".into());
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(
                whatsapp_rust::GroupLookupResult::Found(Box::new(named))
            )),
            Some(("120363000000000000@g.us".into(), "Projeto".into()))
        );

        let mut absent = whatsapp_rust::GroupMetadata::new(jid.clone());
        absent.subject = Some("  ".into());
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(
                whatsapp_rust::GroupLookupResult::Found(Box::new(absent))
            )),
            None
        );
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(
                whatsapp_rust::GroupLookupResult::Truncated {
                    id: jid.clone(),
                    participant_count: 12,
                }
            )),
            None
        );
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(
                whatsapp_rust::GroupLookupResult::Forbidden(jid.clone())
            )),
            None
        );
        assert_eq!(
            whatsapp_group_title_from_result::<()>(Ok(
                whatsapp_rust::GroupLookupResult::NotFound(jid)
            )),
            None
        );
        assert_eq!(
            whatsapp_group_title_from_result::<&str>(Err("temporary network error")),
            None
        );
    }
    use crate::owl::{Object, RelatedCollectionField, RelatedCollectionFieldKind, Triple};

    #[test]
    fn hub_preview_uneven_fanout_preserves_counts_and_latest_at_snapshot() {
        use std::cell::Cell;
        unsafe extern "C" fn progress(data: *mut std::ffi::c_void) -> std::ffi::c_int {
            let steps = &*(data as *const Cell<usize>);
            steps.set(steps.get() + 1);
            0
        }
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(&directory.path().join("hub-fanout.sqlite")).unwrap();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let lit = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Literal {
            value: v.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let mut triples = Vec::new();
        for i in 0..21 {
            let conversation = format!("test:conversation-{i:02}");
            triples.extend([
                iri(&conversation, "foundation:whatsappConversationSession", crate::core_ontology::whatsapp::SESSION_IRI),
                iri(&conversation, "rdf:type", "foundation:WhatsAppConversation"),
                lit(&conversation, "foundation:whatsappConversationLastActivity", &format!("2026-01-{day:02}T00:00:00Z", day=i+1)),
                lit(&conversation, "rdfs:label", "Synthetic conversation"),
            ]);
            for j in 0..[1, 3, 12, 40, 100][i % 5] {
                let message = format!("test:message-{i:02}-{j:03}");
                let sender = format!("test:sender-{i:02}");
                triples.extend([
                    iri(&message, "foundation:whatsappMessageConversation", &conversation),
                    iri(&message, "rdf:type", "foundation:WhatsAppMessage"),
                    lit(&message, "foundation:whatsappMessageTimestamp", &format!("2026-01-01T00:{minute:02}:{second:02}Z", minute=j/60, second=j%60)),
                    lit(&message, "foundation:whatsappMessageContent", &format!("Synthetic {j}")),
                    iri(&message, "foundation:whatsappMessageSender", &sender),
                ]);
            }
            triples.push(iri(&format!("test:sender-{i:02}"), "rdf:type", "foundation:Person"));
            triples.push(lit(&format!("test:sender-{i:02}"), "rdfs:label", "Synthetic sender"));
        }
        foundation_core::eavto::store::assert_triples(&mut conn, &triples, "fixture").unwrap();
        let snapshot = super::whatsapp_hub_snapshot_tx(&conn).unwrap();
        let steps = Cell::new(0usize);
        unsafe { rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 1000, Some(progress), &steps as *const _ as *mut _); }
        let result = super::whatsapp_hub_conversations_page_read(&conn, Some(snapshot), None, Some(20), "fixture");
        unsafe { rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 0, None, std::ptr::null_mut()); }
        let page: serde_json::Value = serde_json::from_str(&result.unwrap()).unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 20);
        assert_eq!(page["totalCount"], 21);
        assert_eq!(page["hasMore"], true);
        for (index, item) in items.iter().enumerate() {
            let i = 20 - index;
            let count = [1, 3, 12, 40, 100][i % 5];
            assert_eq!(item["iri"], format!("test:conversation-{i:02}"));
            assert_eq!(item["importedMessageCount"], count);
            assert_eq!(item["latestMessage"]["preview"], format!("Synthetic {}", count - 1));
            assert_eq!(item["latestMessage"]["senderLabel"], "Synthetic sender");
        }
        eprintln!("HUB_FANOUT parents=20 progress_callbacks_1000_vm_steps={}", steps.get());
        let conversations = items.iter().map(|item| item["iri"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        steps.set(0);
        unsafe { rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 1000, Some(progress), &steps as *const _ as *mut _); }
        let pages = crate::owl::get_related_collection_pages(
            &conn, &conversations, "foundation:whatsappMessageConversation", "incoming",
            "foundation:WhatsAppMessage", "foundation:whatsappMessageTimestamp", "desc", &[],
            &[RelatedCollectionField { key: "content".into(), predicate: "foundation:whatsappMessageContent".into(), kind: RelatedCollectionFieldKind::Literal }], 1, snapshot,
        ).unwrap();
        unsafe { rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 0, None, std::ptr::null_mut()); }
        eprintln!("HUB_FANOUT latest parents={} returned={} counted={} progress_callbacks_1000_vm_steps={}", pages.len(), pages.iter().map(|p| p.items.len()).sum::<usize>(), pages.iter().map(|p| p.total_count).sum::<usize>(), steps.get());
        let messages = pages.iter().flat_map(|p| p.items.iter().map(|m| m.related_entity_iri.clone())).collect::<Vec<_>>();
        steps.set(0);
        unsafe { rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 1000, Some(progress), &steps as *const _ as *mut _); }
        let senders = crate::owl::get_related_projection_page(
            &conn, &messages, "foundation:whatsappMessageSender", "outgoing", "foundation:Person", "rdfs:label", "asc",
            &[crate::owl::RelatedProjectionField { key: "label".into(), predicate: "rdfs:label".into() }], 1, snapshot,
        ).unwrap();
        unsafe { rusqlite::ffi::sqlite3_progress_handler(conn.handle(), 0, None, std::ptr::null_mut()); }
        eprintln!("HUB_FANOUT senders parents={} returned={} progress_callbacks_1000_vm_steps={}", messages.len(), senders.len(), steps.get());
        assert_eq!(senders.len(), 20);
    }

    #[test]
    fn audio_sticker_classification_uses_declared_mime_type() {
        assert!(is_audio_sticker_mime("audio/ogg; codecs=opus"));
        assert!(is_audio_sticker_mime(" AUDIO/MP4 "));
        assert!(!is_audio_sticker_mime("image/webp"));
        assert!(!is_audio_sticker_mime("application/octet-stream"));
    }

    #[test]
    fn hub_basic_page_preserves_order_cursor_and_snapshot_without_preview() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("basic.sqlite")).unwrap();
        let iri = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Iri(v.into()));
        let lit = |s: &str, p: &str, v: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: v.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let mut rows = Vec::new();
        for i in 0..3 {
            let conversation = format!("test:c{i}");
            rows.extend([
                iri(&conversation, "rdf:type", "foundation:WhatsAppConversation"),
                iri(
                    &conversation,
                    "foundation:whatsappConversationSession",
                    crate::core_ontology::whatsapp::SESSION_IRI,
                ),
                lit(&conversation, "rdfs:label", "Synthetic"),
                lit(
                    &conversation,
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-01T00:00:00Z",
                ),
            ]);
        }
        crate::eavto::store::assert_triples(&mut conn, &rows, "fixture").unwrap();
        crate::owl::with_read_snapshot(&conn, |conn, tx| {
            let first: serde_json::Value = serde_json::from_str(
                &super::whatsapp_hub_conversations_basic_read(conn, tx, None, Some(2))?,
            )
            .unwrap();
            assert_eq!(first["items"].as_array().unwrap().len(), 2);
            assert!(first["items"][0]["latestMessage"].is_null());
            let cursor = serde_json::from_value(first["nextCursor"].clone()).unwrap();
            let second: serde_json::Value = serde_json::from_str(
                &super::whatsapp_hub_conversations_basic_read(conn, tx, Some(cursor), Some(2))?,
            )
            .unwrap();
            assert_eq!(second["items"].as_array().unwrap().len(), 1);
            assert_eq!(first["snapshotTx"], second["snapshotTx"]);
            assert_ne!(first["items"][1]["iri"], second["items"][0]["iri"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn hub_preview_sql_statement_count_fixture() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn trace(
            _: std::ffi::c_uint,
            _: *mut std::ffi::c_void,
            _: *mut std::ffi::c_void,
            _: *mut std::ffi::c_void,
        ) -> std::ffi::c_int {
            COUNT.fetch_add(1, Ordering::Relaxed);
            0
        }
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("hub-count.sqlite"))
                .unwrap();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let lit = |s: &str, p: &str, v: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: v.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let mut triples = Vec::new();
        for i in 0..20 {
            let c = format!("test:conversation-{i}");
            let m = format!("test:message-{i}");
            let p = format!("test:person-{i}");
            triples.extend([
                iri(
                    &c,
                    "foundation:whatsappConversationSession",
                    crate::core_ontology::whatsapp::SESSION_IRI,
                ),
                iri(&c, "rdf:type", "foundation:WhatsAppConversation"),
                lit(
                    &c,
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-01T00:00:00Z",
                ),
                lit(&c, "rdfs:label", "Conversation"),
                iri(&m, "foundation:whatsappMessageConversation", &c),
                iri(&m, "rdf:type", "foundation:WhatsAppMessage"),
                lit(
                    &m,
                    "foundation:whatsappMessageTimestamp",
                    "2026-01-01T00:00:00Z",
                ),
                lit(&m, "foundation:whatsappMessageContent", "Synthetic"),
                iri(&m, "foundation:whatsappMessageSender", &p),
                iri(&p, "rdf:type", "foundation:Person"),
                lit(&p, "rdfs:label", "Sender"),
            ]);
        }
        crate::eavto::store::assert_triples(&mut conn, &triples, "fixture").unwrap();
        for n in [1, 5, 20] {
            COUNT.store(0, Ordering::Relaxed);
            unsafe {
                rusqlite::ffi::sqlite3_trace_v2(
                    conn.handle(),
                    rusqlite::ffi::SQLITE_TRACE_STMT as u32,
                    Some(trace),
                    std::ptr::null_mut(),
                );
            }
            let json =
                super::whatsapp_hub_conversations_page_read(&conn, None, None, Some(n), "fixture")
                    .unwrap();
            unsafe {
                rusqlite::ffi::sqlite3_trace_v2(conn.handle(), 0, None, std::ptr::null_mut());
            }
            let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed["items"].as_array().unwrap().len(), n);
            for item in parsed["items"].as_array().unwrap() {
                assert_eq!(item["latestMessage"]["senderLabel"], "Sender");
                assert_eq!(item["latestMessage"]["preview"], "Synthetic");
                assert!(
                    item.get("importedMessageCount").is_none(),
                    "unknown count must not be reported as zero"
                );
            }
            eprintln!(
                "HUB_SQL_COUNT n={n} statements={}",
                COUNT.load(Ordering::Relaxed)
            );
        }
        let snapshot = super::whatsapp_hub_snapshot_tx(&conn).unwrap();
        let mut counts = Vec::new();
        for n in [1, 20] {
            let parents = (0..n)
                .map(|i| format!("test:message-{i}"))
                .collect::<Vec<_>>();
            COUNT.store(0, Ordering::Relaxed);
            unsafe {
                rusqlite::ffi::sqlite3_trace_v2(
                    conn.handle(),
                    rusqlite::ffi::SQLITE_TRACE_STMT as u32,
                    Some(trace),
                    std::ptr::null_mut(),
                );
            }
            let rows = crate::owl::get_related_projection_page(
                &conn,
                &parents,
                "foundation:whatsappMessageSender",
                "outgoing",
                "foundation:Person",
                "rdfs:label",
                "asc",
                &[crate::owl::RelatedProjectionField {
                    key: "label".into(),
                    predicate: "rdfs:label".into(),
                }],
                1,
                snapshot,
            )
            .unwrap();
            unsafe {
                rusqlite::ffi::sqlite3_trace_v2(conn.handle(), 0, None, std::ptr::null_mut());
            }
            assert_eq!(rows.len(), n);
            counts.push(COUNT.load(Ordering::Relaxed));
        }
        assert_eq!(
            counts[0], counts[1],
            "sender projection must use a bounded number of statements"
        );
    }

    #[tokio::test]
    async fn hub_preview_uses_ready_ordered_index() {
        use foundation_core::owl::{
            start_current_relationship_projection_worker, OrderedRelationshipRule,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("indexed.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&path).unwrap();
        // Keep the disposable fixture small enough for a complete index build.
        conn.execute_batch("DELETE FROM triples").unwrap();
        let iri = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Iri(v.into()));
        let lit = |s: &str, p: &str, v: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: v.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let session = crate::core_ontology::whatsapp::SESSION_IRI;
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                iri("test:a", "rdf:type", "foundation:WhatsAppConversation"),
                iri("test:b", "rdf:type", "foundation:WhatsAppConversation"),
                iri("test:a", "foundation:whatsappConversationSession", session),
                iri("test:b", "foundation:whatsappConversationSession", session),
                lit(
                    "test:a",
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-02T00:00:00Z",
                ),
                lit(
                    "test:b",
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-01T00:00:00Z",
                ),
                iri("test:m", "rdf:type", "foundation:WhatsAppMessage"),
                iri("test:m", "foundation:whatsappMessageConversation", "test:a"),
                lit(
                    "test:m",
                    "foundation:whatsappMessageTimestamp",
                    "2026-01-01T00:00:00Z",
                ),
                lit("test:m", "foundation:whatsappMessageContent", "Synthetic"),
            ],
            "fixture",
        )
        .unwrap();
        let executor = foundation_core::eavto::DbExecutor::new(conn, path.clone());
        start_current_relationship_projection_worker(
            executor.clone(),
            vec![OrderedRelationshipRule {
                relation_predicate: "foundation:whatsappMessageConversation".into(),
                related_class_iri: "foundation:WhatsAppMessage".into(),
                order_predicate: "foundation:whatsappMessageTimestamp".into(),
            }],
        );
        let readiness = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                let ready = executor
                    .read(|conn| {
                        crate::owl::with_read_snapshot(conn, |conn, _| {
                            Ok(crate::owl::current_relationship_projections_ready(conn))
                        })
                    })
                    .await
                    .unwrap();
                if ready {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await;
        if readiness.is_err() {
            let diagnostic = executor
                .read(|conn| {
                    let manifest = conn
                        .query_row(
                            "SELECT state,generation,schema_cookie FROM current_links_manifest",
                            [],
                            |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, i64>(1)?,
                                    r.get::<_, i64>(2)?,
                                ))
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    let cookie: i64 = conn
                        .query_row("PRAGMA schema_version", [], |r| r.get(0))
                        .map_err(|e| e.to_string())?;
                    Ok(format!("{manifest:?} cookie={cookie}"))
                })
                .await;
            panic!("index not ready: {diagnostic:?}");
        }
        static SQL: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut reader = crate::owl::Connection::open(&path).unwrap();
        reader
            .trace_v2(
                rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|event: rusqlite::trace::TraceEvent<'_>| {
                    if let rusqlite::trace::TraceEvent::Stmt(_, sql) = event {
                        SQL.lock().unwrap().push(sql.to_owned());
                    }
                }),
            )
            .unwrap();
        crate::owl::with_read_snapshot(&reader, |conn, tx| {
            SQL.lock().unwrap().clear();
            let page = super::whatsapp_hub_conversations_page_read(conn, Some(tx), None, Some(2), "fixture")?;
            let statements = SQL.lock().unwrap().clone();
            assert!(statements.iter().any(|sql| sql.contains("FROM current_links_ordered INDEXED BY current_links_ordered_cover")));
            assert!(!page.is_empty());
            assert!(crate::owl::current_relationship_projections_ready(conn));
            let registered: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM current_links_rules WHERE relation=?1 AND class=?2 AND ordering=?3)",
                ["foundation:whatsappMessageConversation", "foundation:WhatsAppMessage", "foundation:whatsappMessageTimestamp"], |r| r.get(0)
            ).unwrap();
            assert!(registered);
            let plan: String = conn.query_row(
                "EXPLAIN QUERY PLAN SELECT subject FROM current_links_ordered INDEXED BY current_links_ordered_cover WHERE generation=1 AND relation=?1 AND class=?2 AND ordering=?3 AND target=?4 ORDER BY sort DESC,subject ASC LIMIT 1",
                ["foundation:whatsappMessageConversation", "foundation:WhatsAppMessage", "foundation:whatsappMessageTimestamp", "test:a"], |r| r.get(3)
            ).unwrap();
            assert!(plan.contains("current_links_ordered_cover"));
            let parents = vec!["test:a".into(), "test:b".into()];
            let fields = [crate::owl::RelatedProjectionField { key: "content".into(), predicate: "foundation:whatsappMessageContent".into() }];
            let indexed = crate::owl::get_current_incoming_top_one(conn, &parents, "foundation:whatsappMessageConversation", "foundation:WhatsAppMessage", "foundation:whatsappMessageTimestamp", &fields, tx)?;
            let reference = crate::owl::get_related_projection_page(conn, &parents, "foundation:whatsappMessageConversation", "incoming", "foundation:WhatsAppMessage", "foundation:whatsappMessageTimestamp", "desc", &fields, 1, tx)?;
            assert_eq!(indexed.len(), 1);
            assert_eq!(indexed[0].parent_iri, reference[0].parent_iri);
            assert_eq!(indexed[0].related_entity_iri, reference[0].related_entity_iri);
            assert_eq!(indexed[0].fields["content"].value, reference[0].fields["content"].value);
            let page: serde_json::Value = serde_json::from_str(&super::whatsapp_hub_conversations_page_read(conn, Some(tx), None, Some(2), "fixture")?).unwrap();
            let items = page["items"].as_array().unwrap();
            assert_eq!(items.iter().find(|v| v["iri"] == "test:a").unwrap()["latestMessage"]["preview"], "Synthetic");
            assert!(items.iter().find(|v| v["iri"] == "test:b").unwrap()["latestMessage"].is_null());
            Ok(())
        }).unwrap();
        let historical_snapshot = crate::owl::current_snapshot_tx(&reader).unwrap();
        executor
            .write(|conn| {
                crate::owl::retract_raw_triples(
                    conn,
                    &[Triple::new(
                        "test:m",
                        "foundation:whatsappMessageConversation",
                        Object::Iri("test:a".into()),
                    )],
                    "fixture",
                )
                .map_err(|e| e.to_string())?;
                crate::eavto::store::assert_triples(
                    conn,
                    &[Triple::new(
                        "test:m",
                        "foundation:whatsappMessageConversation",
                        Object::Iri("test:b".into()),
                    )],
                    "fixture",
                )
                .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        // The idle worker polls every 15 seconds. Wait for actual readiness.
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                if executor
                    .read(|conn| {
                        crate::owl::with_read_snapshot(conn, |conn, _| {
                            Ok(crate::owl::current_relationship_projections_ready(conn))
                        })
                    })
                    .await
                    .unwrap()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("incremental index did not become ready");
        crate::owl::with_read_snapshot(&reader, |conn, tx| {
            assert!(crate::owl::current_relationship_projections_ready(conn));
            SQL.lock().unwrap().clear();
            let page: serde_json::Value =
                serde_json::from_str(&super::whatsapp_hub_conversations_page_read(
                    conn,
                    Some(tx),
                    None,
                    Some(2),
                    "fixture",
                )?)
                .unwrap();
            assert!(SQL.lock().unwrap().iter().any(|sql| {
                sql.contains("FROM current_links_ordered INDEXED BY current_links_ordered_cover")
            }));
            let items = page["items"].as_array().unwrap();
            assert!(
                items.iter().find(|v| v["iri"] == "test:a").unwrap()["latestMessage"].is_null()
            );
            assert_eq!(
                items.iter().find(|v| v["iri"] == "test:b").unwrap()["latestMessage"]["preview"],
                "Synthetic"
            );
            SQL.lock().unwrap().clear();
            let historical: serde_json::Value =
                serde_json::from_str(&super::whatsapp_hub_conversations_page_read(
                    conn,
                    Some(historical_snapshot),
                    None,
                    Some(2),
                    "fixture",
                )?)
                .unwrap();
            assert!(!SQL.lock().unwrap().iter().any(|sql| {
                sql.contains("FROM current_links_ordered INDEXED BY current_links_ordered_cover")
            }));
            assert_eq!(
                historical["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["iri"] == "test:a")
                    .unwrap()["latestMessage"]["preview"],
                "Synthetic"
            );
            Ok(())
        })
        .unwrap();
        executor
            .write(|conn| {
                foundation_core::owl::disable_current_relationship_projections(conn)
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        crate::owl::with_read_snapshot(&reader, |conn, tx| {
            assert!(!crate::owl::current_relationship_projections_ready(conn));
            SQL.lock().unwrap().clear();
            let page: serde_json::Value =
                serde_json::from_str(&super::whatsapp_hub_conversations_page_read(
                    conn,
                    Some(tx),
                    None,
                    Some(2),
                    "fixture",
                )?)
                .unwrap();
            assert!(!SQL.lock().unwrap().iter().any(|sql| {
                sql.contains("FROM current_links_ordered INDEXED BY current_links_ordered_cover")
            }));
            assert_eq!(
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["iri"] == "test:b")
                    .unwrap()["latestMessage"]["preview"],
                "Synthetic"
            );
            Ok(())
        })
        .unwrap();
        reader
            .trace_v2(
                rusqlite::trace::TraceEventCodes::empty(),
                None::<fn(rusqlite::trace::TraceEvent<'_>)>,
            )
            .unwrap();
    }

    #[test]
    fn hub_preview_respects_movement_retraction_and_historical_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("movement.sqlite")).unwrap();
        let iri = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Iri(v.into()));
        let lit = |s: &str, p: &str, v: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: v.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let session = crate::core_ontology::whatsapp::SESSION_IRI;
        let relation = "foundation:whatsappMessageConversation";
        let old_link = iri("test:m", relation, "test:a");
        let date = lit(
            "test:m",
            "foundation:whatsappMessageTimestamp",
            "2026-01-01T00:00:00Z",
        );
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                iri("test:a", "rdf:type", "foundation:WhatsAppConversation"),
                iri("test:b", "rdf:type", "foundation:WhatsAppConversation"),
                iri("test:a", "foundation:whatsappConversationSession", session),
                iri("test:b", "foundation:whatsappConversationSession", session),
                lit(
                    "test:a",
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-01T00:00:00Z",
                ),
                lit(
                    "test:b",
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-02T00:00:00Z",
                ),
                iri("test:m", "rdf:type", "foundation:WhatsAppMessage"),
                old_link.clone(),
                date.clone(),
                lit("test:m", "foundation:whatsappMessageContent", "Synthetic"),
            ],
            "fixture",
        )
        .unwrap();
        let read = |conn: &crate::owl::Connection, tx| {
            let json = super::whatsapp_hub_conversations_page_read(
                conn,
                Some(tx),
                None,
                Some(2),
                "fixture",
            )
            .unwrap();
            serde_json::from_str::<serde_json::Value>(&json).unwrap()
        };
        let preview = |page: &serde_json::Value, id: &str| {
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["iri"] == id)
                .unwrap()["latestMessage"]
                .clone()
        };
        let before = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert_eq!(
            preview(&read(&conn, before), "test:a")["preview"],
            "Synthetic"
        );
        crate::owl::retract_raw_triples(&mut conn, &[old_link], "fixture").unwrap();
        crate::eavto::store::assert_triples(
            &mut conn,
            &[iri("test:m", relation, "test:b")],
            "fixture",
        )
        .unwrap();
        let moved = crate::owl::current_snapshot_tx(&conn).unwrap();
        let page = read(&conn, moved);
        assert!(preview(&page, "test:a").is_null());
        assert_eq!(preview(&page, "test:b")["preview"], "Synthetic");
        assert_eq!(
            preview(&read(&conn, before), "test:a")["preview"],
            "Synthetic"
        );
        crate::owl::retract_raw_triples(&mut conn, &[date], "fixture").unwrap();
        let removed = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(preview(&read(&conn, removed), "test:b").is_null());
        assert_eq!(
            preview(&read(&conn, moved), "test:b")["preview"],
            "Synthetic"
        );
    }

    #[test]
    fn hub_relation_projection_preserves_incoming_relations_order_count_and_cursor() {
        let directory = tempfile::tempdir().unwrap();
        let image_path = directory.path().join("status.png");
        std::fs::write(&image_path, b"image fixture").unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("hub-test.sqlite"))
                .unwrap();
        let empty: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(&conn, None, None, Some(1), "test")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(empty["items"].as_array().unwrap().len(), 0);
        assert_eq!(empty["totalCount"], 0);
        let session = crate::core_ontology::whatsapp::SESSION_IRI;
        let iri = |subject: &str, predicate: &str, object: &str| {
            Triple::new(subject, predicate, Object::Iri(object.to_string()))
        };
        let literal = |subject: &str, predicate: &str, value: &str| {
            Triple::new(
                subject,
                predicate,
                Object::Literal {
                    value: value.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )
        };
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                iri(
                    "test:conversation-a",
                    "foundation:whatsappConversationSession",
                    session,
                ),
                iri(
                    "test:conversation-b",
                    "foundation:whatsappConversationSession",
                    session,
                ),
                iri(
                    session,
                    "foundation:whatsappConversationSession",
                    "test:opposite-direction-conversation",
                ),
                iri(
                    "test:conversation-a",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                iri(
                    "test:conversation-b",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                iri(
                    "test:opposite-direction-conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                iri(
                    session,
                    "test:conversationSessionOppositeOnly",
                    "test:only-opposite-conversation",
                ),
                iri(
                    "test:only-opposite-conversation",
                    "rdf:type",
                    "foundation:WhatsAppConversation",
                ),
                literal(
                    "test:conversation-a",
                    "foundation:whatsappConversationLastActivity",
                    "2026-01-01T00:00:00Z",
                ),
                literal(
                    "test:conversation-b",
                    "foundation:whatsappConversationLastActivity",
                    "2026-02-01T00:00:00Z",
                ),
                literal("test:conversation-a", "rdfs:label", "Conversa A"),
                literal("test:conversation-b", "rdfs:label", "Conversa B"),
                iri("test:message-a", "rdf:type", "foundation:WhatsAppMessage"),
                iri(
                    "test:message-a",
                    "foundation:whatsappMessageConversation",
                    "test:conversation-b",
                ),
                literal(
                    "test:message-a",
                    "foundation:whatsappMessageTimestamp",
                    "2026-01-01T00:00:00Z",
                ),
                literal(
                    "test:message-a",
                    "foundation:whatsappMessageContent",
                    "Older",
                ),
                iri("test:message-b", "rdf:type", "foundation:WhatsAppMessage"),
                iri(
                    "test:message-b",
                    "foundation:whatsappMessageConversation",
                    "test:conversation-b",
                ),
                literal(
                    "test:message-b",
                    "foundation:whatsappMessageTimestamp",
                    "2026-02-01T00:00:00Z",
                ),
                literal(
                    "test:message-b",
                    "foundation:whatsappMessageContent",
                    "Latest",
                ),
                literal(
                    "test:opposite-direction-conversation",
                    "foundation:whatsappConversationLastActivity",
                    "2026-03-01T00:00:00Z",
                ),
                literal(
                    "test:opposite-direction-conversation",
                    "rdfs:label",
                    "Conversa no sentido oposto",
                ),
                iri("test:status-a", "foundation:whatsappStatusSession", session),
                iri("test:status-b", "foundation:whatsappStatusSession", session),
                iri("test:status-a", "rdf:type", "foundation:WhatsAppStatus"),
                iri("test:status-b", "rdf:type", "foundation:WhatsAppStatus"),
                iri(
                    session,
                    "foundation:whatsappStatusSession",
                    "test:opposite-direction-status",
                ),
                iri(
                    "test:opposite-direction-status",
                    "rdf:type",
                    "foundation:WhatsAppStatus",
                ),
                literal(
                    "test:status-a",
                    "foundation:whatsappStatusPublishedAt",
                    "2026-03-01T00:00:00Z",
                ),
                literal(
                    "test:status-b",
                    "foundation:whatsappStatusPublishedAt",
                    "2026-04-01T00:00:00Z",
                ),
                literal(
                    "test:opposite-direction-status",
                    "foundation:whatsappStatusPublishedAt",
                    "2026-05-01T00:00:00Z",
                ),
                literal("test:status-a", "rdfs:label", "Status A"),
                literal("test:status-b", "rdfs:label", "Status B"),
                literal(
                    "test:status-b",
                    "foundation:whatsappStatusContent",
                    "Texto do status",
                ),
                iri(
                    "test:status-b",
                    "foundation:whatsappStatusAttachment",
                    "test:image",
                ),
                iri("test:image", "rdf:type", "foundation:File"),
                literal(
                    "test:image",
                    "foundation:filePath",
                    image_path.to_str().unwrap(),
                ),
                iri(
                    "test:status-a",
                    "foundation:whatsappStatusAttachment",
                    "test:invalid-file",
                ),
                literal(
                    "test:invalid-file",
                    "foundation:filePath",
                    image_path.to_str().unwrap(),
                ),
                literal(
                    "test:opposite-direction-status",
                    "rdfs:label",
                    "Status no sentido oposto",
                ),
            ],
            "whatsapp_hub_page_test",
        )
        .unwrap();
        let snapshot_tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        let previews = crate::owl::get_current_incoming_top_one(
            &conn,
            &["test:conversation-a".into(), "test:conversation-b".into()],
            "foundation:whatsappMessageConversation",
            "foundation:WhatsAppMessage",
            "foundation:whatsappMessageTimestamp",
            &[crate::owl::RelatedProjectionField {
                key: "content".into(),
                predicate: "foundation:whatsappMessageContent".into(),
            }],
            snapshot_tx,
        )
        .unwrap();
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].parent_iri, "test:conversation-b");
        assert_eq!(previews[0].related_entity_iri, "test:message-b");
        assert_eq!(previews[0].fields["content"].value, "Latest");
        let fields = [RelatedCollectionField {
            key: "label".into(),
            predicate: "rdfs:label".into(),
            kind: RelatedCollectionFieldKind::Literal,
        }];

        let first = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappConversationSession",
            "foundation:WhatsAppConversation",
            "foundation:whatsappConversationLastActivity",
            snapshot_tx,
            None,
            Some(1),
            &fields,
        )
        .unwrap();
        assert_eq!(first.total_count, 2);
        assert!(first.has_more);
        assert_eq!(first.items[0].related_entity_iri, "test:conversation-b");
        assert_eq!(
            super::related_literal(&first.items[0], "label").as_deref(),
            Some("Conversa B")
        );
        assert!(!first
            .items
            .iter()
            .any(|item| item.related_entity_iri == "test:opposite-direction-conversation"));

        let second = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappConversationSession",
            "foundation:WhatsAppConversation",
            "foundation:whatsappConversationLastActivity",
            snapshot_tx,
            super::whatsapp_hub_next_projected_cursor(&first),
            Some(1),
            &fields,
        )
        .unwrap();
        assert_eq!(second.total_count, 2);
        assert!(!second.has_more);
        assert_eq!(second.items[0].related_entity_iri, "test:conversation-a");

        let status_page = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappStatusSession",
            "foundation:WhatsAppStatus",
            "foundation:whatsappStatusPublishedAt",
            snapshot_tx,
            None,
            Some(10),
            &fields,
        )
        .unwrap();
        assert_eq!(status_page.total_count, 2);
        assert_eq!(status_page.items.len(), 2);
        assert_eq!(status_page.items[0].related_entity_iri, "test:status-b");
        assert_eq!(status_page.items[1].related_entity_iri, "test:status-a");
        let content_fields = [RelatedCollectionField {
            key: "content".into(),
            predicate: "foundation:whatsappStatusContent".into(),
            kind: RelatedCollectionFieldKind::Literal,
        }];
        let status_first = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappStatusSession",
            "foundation:WhatsAppStatus",
            "foundation:whatsappStatusPublishedAt",
            snapshot_tx,
            None,
            Some(1),
            &content_fields,
        )
        .unwrap();
        assert_eq!(
            super::related_literal(&status_first.items[0], "content").as_deref(),
            Some("Texto do status")
        );
        assert!(status_first.has_more);
        let status_second = super::whatsapp_hub_relation_page(
            &conn,
            "foundation:whatsappStatusSession",
            "foundation:WhatsAppStatus",
            "foundation:whatsappStatusPublishedAt",
            snapshot_tx,
            super::whatsapp_hub_next_projected_cursor(&status_first),
            Some(1),
            &content_fields,
        )
        .unwrap();
        assert_eq!(status_second.items[0].related_entity_iri, "test:status-a");
        assert!(!status_second.has_more);
        let images = super::whatsapp_hub_status_images(
            &conn,
            &["test:status-a".into(), "test:status-b".into()],
        )
        .unwrap();
        assert_eq!(
            images.get("test:status-b").map(String::as_str),
            image_path.to_str()
        );
        assert!(!images.contains_key("test:status-a"));
        assert!(!status_page
            .items
            .iter()
            .any(|item| item.related_entity_iri == "test:opposite-direction-status"));

        let opposite_only_page = super::whatsapp_hub_relation_page(
            &conn,
            "test:conversationSessionOppositeOnly",
            "foundation:WhatsAppConversation",
            "foundation:whatsappConversationLastActivity",
            snapshot_tx,
            None,
            Some(10),
            &fields,
        )
        .unwrap();
        assert_eq!(opposite_only_page.total_count, 0);
        assert!(opposite_only_page.items.is_empty());
        assert!(!opposite_only_page.has_more);

        let first_json: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(
                &conn,
                Some(snapshot_tx),
                None,
                Some(1),
                "test",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(first_json["totalCount"], 2);
        assert_eq!(first_json["hasMore"], true);
        assert_eq!(first_json["items"][0]["iri"], "test:conversation-b");
        assert_eq!(first_json["items"][0]["latestMessage"]["preview"], "Latest");
        assert!(first_json["items"][0].get("importedMessageCount").is_none());
        let cursor: super::WhatsAppHubCursor =
            serde_json::from_value(first_json["nextCursor"].clone()).unwrap();
        let second_json: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(
                &conn,
                Some(snapshot_tx),
                Some(cursor),
                Some(1),
                "test",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(second_json["items"][0]["iri"], "test:conversation-a");
        assert_eq!(second_json["hasMore"], false);
        crate::eavto::store::assert_triples(
            &mut conn,
            &[literal(
                "test:conversation-b",
                "rdfs:label",
                "Conversa alterada",
            )],
            "whatsapp_hub_page_test",
        )
        .unwrap();
        let historical: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(
                &conn,
                Some(snapshot_tx),
                None,
                Some(1),
                "test",
            )
            .unwrap(),
        )
        .unwrap();
        let current: serde_json::Value = serde_json::from_str(
            &super::whatsapp_hub_conversations_page_read(&conn, None, None, Some(1), "test")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(historical["items"][0]["label"], "Conversa B");
        assert_eq!(current["items"][0]["label"], "Conversa alterada");
    }

    #[test]
    fn authenticated_phone_jid_is_normalized_without_exposing_jid_suffix() {
        let jid = whatsapp_rust::Jid::pn("5511999999999");
        assert_eq!(
            normalized_phone_from_pn_jid(jid),
            Some("+5511999999999".into())
        );
    }

    #[test]
    fn invalid_or_non_phone_jid_segments_are_not_exposed() {
        assert_eq!(
            normalized_phone_from_pn_jid(whatsapp_rust::Jid::pn("5511abc999999")),
            None
        );
        assert_eq!(
            normalized_phone_from_pn_jid(whatsapp_rust::Jid::pn("01199999999")),
            None
        );
        assert_eq!(
            normalized_phone_from_pn_jid(whatsapp_rust::Jid::new(
                "5511999999999",
                whatsapp_rust::Server::Lid,
            )),
            None
        );
    }

    #[test]
    fn phone_availability_distinguishes_unauthenticated_and_missing_phone() {
        assert_eq!(phone_number_availability(false, None), "unauthenticated");
        assert_eq!(phone_number_availability(true, None), "unavailable");
        assert_eq!(
            phone_number_availability(true, Some("+5511999999999")),
            "available"
        );
    }

    #[test]
    fn hub_snapshot_exposes_snapshot_tx_for_follow_up_pages() {
        let snapshot = super::WhatsAppHubSnapshot {
            snapshot_tx: 42,
            session_iri: crate::core_ontology::whatsapp::SESSION_IRI,
            connection_state: "connected".into(),
            phone_number: Some("+5511999999999".into()),
            phone_number_availability: "available",
            import_state: "idle".into(),
            import_phase: "idle".into(),
            import_scope_iri: Some("foundation:WhatsAppImportScope_test".into()),
            imported_message_count: Some(7),
            oldest_imported_message_at: None,
            pending_message_count: Some(0),
            active_conversation_label: None,
            active_conversation_discovered_count: 0,
            media_failures: 0,
            ingestion_paused: true,
        };

        let value = serde_json::to_value(super::WhatsAppHubSnapshotRead {
            snapshot,
            first_pages: None,
        })
        .expect("serialize hub snapshot");
        assert_eq!(value["snapshotTx"], 42);
        assert_eq!(value["phoneNumber"], "+5511999999999");
        assert_eq!(value["phoneNumberAvailability"], "available");
        assert!(value.get("firstPages").is_none());
    }

    #[test]
    fn legacy_status_migration_requires_completed_idle_history_with_no_pending_messages() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "conversation_recovery".into(),
            progress: None,
            imported_count: 100,
            total_count: 100,
            pending_count: 0,
            media_failures: 0,
            messages_per_minute: None,
            rate_window_seconds: 0,
            rate_status: "calculating".into(),
            active_conversation_label: None,
            active_conversation_discovered_count: 0,
        };
        assert!(!can_start_legacy_status_migration(&snapshot));

        snapshot.state = "completed".into();
        snapshot.phase = "idle".into();
        assert!(can_start_legacy_status_migration(&snapshot));

        snapshot.pending_count = 1;
        assert!(!can_start_legacy_status_migration(&snapshot));
    }

    #[test]
    fn whatsapp_pairing_requests_foundation_identity_and_full_history() {
        let props = whatsapp_pairing_device_props();
        assert_eq!(props.os.as_deref(), Some("Foundation"));
        assert_eq!(
            props.platform_type,
            Some(whatsapp_rust::waproto::whatsapp::device_props::PlatformType::UWP)
        );
        assert_eq!(props.require_full_sync, Some(true));
        let history = props.history_sync_config.expect("history sync config");
        assert_eq!(history.full_sync_days_limit, Some(365));
        assert_eq!(history.on_demand_ready, Some(true));
        assert_eq!(history.complete_on_demand_ready, Some(true));
    }

    #[test]
    fn media_reupload_distinguishes_retryable_403_from_terminal_payload_failures() {
        assert_eq!(
            whatsapp_media_failure_status("media_retry_http_403: expired URL"),
            "retry_pending_http_403"
        );
        assert_eq!(
            whatsapp_media_failure_status("media_retry_not_found: missing"),
            "unavailable_not_found"
        );
        assert_eq!(
            whatsapp_media_failure_status("media_retry_key_missing: no key"),
            "unavailable_key_missing"
        );
    }

    #[test]
    fn transient_recovery_failure_retries_only_after_connection_is_restored() {
        assert!(should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_DISCONNECTED_ERROR),
            "connected"
        ));
        assert!(should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR),
            "connected"
        ));
        assert!(!should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_DISCONNECTED_ERROR),
            "reconnecting"
        ));
        assert!(!should_retry_history_recovery_after_error(
            Some("provider request failed"),
            "connected"
        ));
    }

    #[test]
    fn failed_incomplete_history_import_retries_on_existing_connection() {
        let failed = WhatsAppHistorySyncSnapshot {
            state: "error".into(),
            phase: "conversation_recovery".into(),
            progress: Some(67),
            imported_count: 3_327,
            total_count: 4_966,
            media_failures: 1,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        assert!(should_resume_history_recovery(&failed));

        let interrupted = WhatsAppHistorySyncSnapshot {
            state: "interrupted".into(),
            ..failed.clone()
        };
        assert!(should_resume_history_recovery(&interrupted));

        let completed = WhatsAppHistorySyncSnapshot {
            state: "completed".into(),
            phase: "idle".into(),
            imported_count: 4_966,
            ..failed
        };
        assert!(!should_resume_history_recovery(&completed));
    }

    #[test]
    fn socket_disconnect_marks_active_history_as_interrupted_and_preserves_progress() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "conversation_recovery".into(),
            progress: Some(95),
            imported_count: 7_653,
            total_count: 7_993,
            media_failures: 10,
            ..WhatsAppHistorySyncSnapshot::default()
        };

        assert!(mark_history_sync_interrupted(&mut snapshot));
        assert_eq!(snapshot.state, "interrupted");
        assert_eq!(snapshot.imported_count, 7_653);
        assert_eq!(snapshot.total_count, 7_993);
        assert_eq!(snapshot.progress, Some(95));
        assert!(should_resume_history_recovery(&snapshot));
        assert!(!mark_history_sync_interrupted(&mut snapshot));
    }

    #[test]
    fn initial_history_phase_blocks_recovery_until_confirmed_terminal_page() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "initial_sync".into(),
            imported_count: 25_505,
            total_count: 27_244,
            ..WhatsAppHistorySyncSnapshot::default()
        };

        assert!(!should_resume_history_recovery(&snapshot));
        snapshot.state = "interrupted".into();
        assert!(should_resume_history_recovery(&snapshot));
        assert_eq!(snapshot.imported_count, 25_505);
        assert_eq!(snapshot.total_count, 27_244);
        assert!(!initial_sync_terminal(None, Some(99), true));
        assert!(!initial_sync_terminal(
            Some("recovery-request"),
            Some(100),
            true
        ));
        assert!(!initial_sync_terminal(None, Some(100), false));
        assert!(should_resume_history_recovery(&snapshot));

        assert!(initial_sync_terminal(None, Some(100), true));
        snapshot.phase = "conversation_recovery".into();
        assert!(should_resume_history_recovery(&snapshot));
        assert!(snapshot.imported_count < snapshot.total_count);

        let exhausted_known_chats = WhatsAppHistoryCoverageSummary {
            discovered: 1,
            exhausted: 1,
            ..WhatsAppHistoryCoverageSummary::default()
        };
        assert!(!history_recovery_is_complete(
            &snapshot,
            exhausted_known_chats,
            false
        ));
        snapshot.imported_count = snapshot.total_count;
        assert!(history_recovery_is_complete(
            &snapshot,
            exhausted_known_chats,
            false
        ));
        assert!(!history_recovery_is_complete(
            &snapshot,
            exhausted_known_chats,
            true
        ));
        let with_reservation = WhatsAppHistoryCoverageSummary {
            unresolved_requests: true,
            ..exhausted_known_chats
        };
        assert!(!history_recovery_is_complete(
            &snapshot,
            with_reservation,
            false
        ));
    }

    #[test]
    fn incomplete_recovery_resumes_only_in_recovery_phase() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "incomplete".into(),
            phase: "conversation_recovery".into(),
            ..WhatsAppHistorySyncSnapshot::default()
        };
        assert!(should_resume_history_recovery(&snapshot));
        snapshot.phase = "initial_sync".into();
        assert!(!should_resume_history_recovery(&snapshot));
        snapshot.phase = "idle".into();
        assert!(!should_resume_history_recovery(&snapshot));
        snapshot.phase = "conversation_recovery".into();
        snapshot.state = "waiting_for_whatsapp".into();
        assert!(should_resume_history_recovery(&snapshot));
        assert!(super::waiting_history_may_resume(&snapshot, &Ok(false)));
        assert!(!super::waiting_history_may_resume(&snapshot, &Ok(true)));
        assert!(!super::waiting_history_may_resume(
            &snapshot,
            &Err("unavailable".into())
        ));
        snapshot.phase = "initial_sync".into();
        assert!(!should_resume_history_recovery(&snapshot));
        assert!(!super::waiting_history_may_resume(&snapshot, &Ok(false)));
        snapshot.phase = "conversation_recovery".into();
        for state in ["completed", "disconnected"] {
            snapshot.state = state.into();
            assert!(!should_resume_history_recovery(&snapshot));
        }
    }

    #[test]
    fn history_rate_counts_confirmed_history_upserts_and_expires_each_sample() {
        assert!(is_history_rate_phase("initial_sync"));
        assert!(is_history_rate_phase("conversation_recovery"));
        assert!(!is_history_rate_phase("idle"));
        assert!(should_record_history_rate("initial_sync", 12));
        assert!(should_record_history_rate("conversation_recovery", 12));
        assert!(!should_record_history_rate("idle", 12));
        assert!(!should_record_history_rate("conversation_recovery", 0));
        assert_eq!(
            confirmed_history_message_count(
                [
                    ("history", "available"),
                    ("live", "available"),
                    ("history", "control"),
                    ("history", "pending_extraction"),
                ]
                .into_iter(),
            ),
            2
        );

        let start = Instant::now();
        let mut rate = HistoryRateWindow {
            started_at: Some(start),
            confirmed_history_messages: VecDeque::from([
                (start + Duration::from_secs(10), 12),
                (start + Duration::from_secs(30), 5),
            ]),
            seen_message_identities: HashSet::new(),
        };
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(45), true),
            (None, "calculating")
        );
        assert_eq!(
            history_rate_reading(&rate, start + HISTORY_RATE_WINDOW, true),
            (Some(17), "available")
        );
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(70), true),
            (Some(5), "available")
        );
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(90), true),
            (None, "searching")
        );
        assert_eq!(history_rate_reading(&rate, start, false), (None, "idle"));

        rate = HistoryRateWindow::default();
        assert_eq!(
            history_rate_reading(&rate, Instant::now(), true),
            (None, "searching")
        );
    }

    #[test]
    fn history_rate_counts_each_committed_message_identity_once_across_replayed_pages() {
        let identities = confirmed_history_message_identities(
            [
                ("chat-a", "history", "available", "message-1|sender-a|false"),
                (
                    "chat-a",
                    "history",
                    "pending_extraction",
                    "message-2|sender-a|false",
                ),
                ("chat-a", "history", "control", "event-1|sender-a|false"),
                ("chat-a", "live", "available", "message-3|sender-a|false"),
            ]
            .into_iter(),
        );
        assert_eq!(identities.len(), 2);

        let mut seen = HashSet::new();
        assert_eq!(
            remember_unique_history_rate_messages(&mut seen, &identities),
            2
        );
        assert_eq!(
            remember_unique_history_rate_messages(&mut seen, &identities),
            0
        );

        let upserted_identity = vec!["chat-a|message-1|sender-a|false".to_string()];
        assert_eq!(
            remember_unique_history_rate_messages(&mut seen, &upserted_identity),
            0,
            "an upsert of an already imported source identity is not counted twice"
        );
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn known_pending_history_only_decreases_after_persist_confirmation() {
        assert_eq!(advance_history_pending_count(20, 7), 13);
        assert_eq!(advance_history_pending_count(7, 20), 0);
        assert_eq!(advance_history_pending_count(20, 0), 20);
        assert_eq!(pending_count_for_page(0, 100), 100);
        assert_eq!(pending_count_for_page(25, 100), 25);
        assert_eq!(pending_after_persisted_batch(25, 50, 0, true), 25);
        assert_eq!(pending_after_persisted_batch(25, 50, 25, true), 0);
        assert_eq!(pending_after_persisted_batch(100, 50, 25, false), 50);
    }

    #[test]
    fn duplicate_message_ids_in_a_conversation_are_counted_once() {
        let mut seen = std::collections::HashSet::new();
        assert!(remember_unique_history_message(
            &mut seen,
            "family@g.us",
            "msg-1|participant@lid|false"
        ));
        assert!(!remember_unique_history_message(
            &mut seen,
            "family@g.us",
            "msg-1|participant@lid|false"
        ));
        assert!(remember_unique_history_message(
            &mut seen,
            "other-chat@g.us",
            "msg-1|participant@lid|false"
        ));
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn active_conversation_label_never_exposes_machine_identifiers() {
        assert_eq!(
            history_conversation_display_label("family@g.us", Some("  Família  ")),
            "Família"
        );
        assert_eq!(
            history_conversation_display_label("family@g.us", Some("family@g.us")),
            "Grupo do WhatsApp"
        );
        assert_eq!(
            history_conversation_display_label("5511999999999@s.whatsapp.net", None),
            "Conversa do WhatsApp"
        );
    }

    #[test]
    fn history_progress_contract_omits_unstable_global_total_and_percent() {
        let snapshot = WhatsAppHistorySyncSnapshot {
            imported_count: 120,
            pending_count: 8,
            progress: Some(63),
            total_count: 190,
            active_conversation_label: Some("Família".into()),
            active_conversation_discovered_count: 15,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        let value = serde_json::to_value(snapshot).expect("serialize progress contract");
        assert_eq!(value["importedCount"], 120);
        assert_eq!(value["pendingCount"], 8);
        assert_eq!(value["activeConversationLabel"], "Família");
        assert_eq!(value["activeConversationDiscoveredCount"], 15);
        assert!(value.get("totalCount").is_none());
        assert!(value.get("progress").is_none());
    }

    #[test]
    fn recovery_progress_uses_persisted_messages_not_provider_sync_percent() {
        assert_eq!(progress_percent(0, 4_966), 0);
        assert_eq!(progress_percent(840, 4_966), 16);
        assert_eq!(progress_percent(4_966, 4_966), 100);
        assert_eq!(progress_percent(5_000, 4_966), 100);
        assert_eq!(progress_percent(10, 0), 0);
    }

    #[test]
    fn recovered_history_pages_extend_total_without_overcounting_duplicates() {
        assert_eq!(history_total_after_page(4_966, 5_025, 50), 5_075);
        assert_eq!(history_total_after_page(5_075, 5_075, 0), 5_075);
        assert_eq!(history_total_after_page(4_966, 4_950, 10), 4_976);
    }

    #[test]
    fn interrupted_recovery_resumes_regardless_of_dynamic_total() {
        let snapshot = WhatsAppHistorySyncSnapshot {
            state: "interrupted".into(),
            phase: "conversation_recovery".into(),
            progress: Some(100),
            imported_count: 5_025,
            total_count: 4_966,
            media_failures: 6,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        assert!(should_resume_history_recovery(&snapshot));
    }

    #[test]
    fn protocol_retry_allowlist_rejects_permanent_identity_and_parse_errors() {
        for error in [
            "logical message is already being processed",
            "Signal conflict retry limit reached",
            "Signal snapshot failed: temporary",
            "Signal storage failed: temporary",
            "Inbound stanza file read failed",
        ] {
            assert!(super::retryable_protocol_recovery_error(error));
        }
        for error in [
            "Inbound stanza identity conflict",
            "Inbound stanza digest conflict",
            "stanza metadata invalid",
            "Signal decrypt failed: invalid",
            "protocol key job identity conflict",
        ] {
            assert!(!super::retryable_protocol_recovery_error(error));
        }
    }

    #[test]
    fn protocol_recovery_requires_scope_and_progress_before_continuing() {
        assert!(!super::protocol_recovery_should_continue(
            false, false, true, false, false
        ));
        assert!(!super::protocol_recovery_should_continue(
            true, false, true, false, false
        ));
        assert!(super::protocol_recovery_should_continue(
            true, true, true, false, false
        ));
        assert!(super::protocol_recovery_should_continue(
            true, true, false, false, true
        ));
        assert!(!super::protocol_recovery_should_continue(
            true, true, false, false, false
        ));
    }

    #[test]
    fn protocol_attention_is_bounded_deduplicated_and_signals_overflow() {
        let service = WhatsAppService::default();
        super::enqueue_protocol_attention(&service, ("record-0".into(), "scope".into()));
        super::enqueue_protocol_attention(&service, ("record-0".into(), "scope".into()));
        for i in 1..129 {
            super::enqueue_protocol_attention(&service, (format!("record-{i}"), "scope".into()));
        }
        assert_eq!(service.protocol_attention.lock().unwrap().len(), 128);
        assert!(service
            .protocol_attention_overflow
            .load(std::sync::atomic::Ordering::Acquire));
    }

    #[tokio::test]
    async fn cancel_waits_for_both_shutdown_confirmations_and_rejects_closed_channel() {
        let (finished_tx, mut finished) = tokio::sync::watch::channel(false);
        let (receiver_tx, mut receiver) = tokio::sync::watch::channel(false);
        finished_tx.send(true).unwrap();
        drop(receiver_tx);
        assert!(super::wait_for_bot_shutdown(&mut finished, &mut receiver)
            .await
            .is_err());
        let (receiver_tx, mut receiver) = tokio::sync::watch::channel(false);
        receiver_tx.send(true).unwrap();
        assert!(super::wait_for_bot_shutdown(&mut finished, &mut receiver)
            .await
            .is_ok());
    }

    #[test]
    fn disconnect_reservation_blocks_late_connected_and_duplicate_unlink() {
        let mut state = super::SessionState::default();
        state.state = "connected".into();
        state.lifecycle_id = Some("old".into());
        assert!(super::reserve_disconnect(&mut state).unwrap());
        assert_eq!(state.state, "disconnecting");
        assert!(!super::is_current_attempt(&state, "old"));
        assert!(!super::may_publish_connection_state(&state, "connected"));
        assert!(!super::reserve_disconnect(&mut state).unwrap());
        state.state = "disconnect_failed".into();
        assert!(super::reserve_disconnect(&mut state).unwrap());
        assert!(!super::may_publish_connection_state(&state, "awaiting_qr"));
    }

    #[tokio::test]
    async fn cancel_reservation_preempts_connected_while_lifecycle_is_busy() {
        let lifecycle = tokio::sync::Mutex::new(());
        let held = lifecycle.lock().await;
        let mut state = super::SessionState::default();
        state.state = "reconnecting".into();
        state.lifecycle_id = Some("old".into());
        assert!(super::reserve_connection_cancel(&mut state));
        assert!(!super::may_publish_connection_state(&state, "connected"));
        assert!(!super::is_current_attempt(&state, "old"));
        drop(held);
        let _released = lifecycle.lock().await;
        assert_eq!(state.state, "canceling");
        let mut connected = super::SessionState::default();
        connected.state = "connected".into();
        assert!(!super::reserve_connection_cancel(&mut connected));
        assert_eq!(connected.state, "connected");
    }

    #[test]
    fn cancel_invalidates_attempt_and_remains_retryable_on_failure() {
        let mut state = super::SessionState::default();
        state.state = "awaiting_qr".into();
        state.lifecycle_id = Some("old".into());
        assert!(super::may_cancel_connection(&state.state));
        state.lifecycle_id = None;
        state.state = "canceling".into();
        assert!(!super::is_current_attempt(&state, "old"));
        assert!(!super::may_reconnect_after_disconnect("canceling"));
        assert!(super::may_cancel_connection("cancel_failed"));
        assert!(!super::may_cancel_connection("disconnected"));
    }

    #[test]
    fn initial_session_state_is_disconnected_without_qr() {
        let snapshot = WhatsAppService::default().snapshot();
        assert_eq!(snapshot.state, "disconnected");
        assert_eq!(snapshot.qr_code, None);
        assert_eq!(snapshot.qr_expires_at, None);
    }

    #[test]
    fn app_session_starts_restoring_without_qr() {
        let service = WhatsAppService::restoring();
        let snapshot = service.snapshot();
        assert_eq!(snapshot.state, "restoring");
        assert!(snapshot.qr_code.is_none());
        assert!(snapshot.qr_expires_at.is_none());
    }

    #[test]
    fn transient_pairing_states_are_cleared_after_process_restart() {
        for state in ["awaiting_qr", "connecting", "reconnecting"] {
            assert!(is_stale_transient_session_state(Some(state)));
        }
        for state in [
            None,
            Some("disconnected"),
            Some("connected"),
            Some("revoked"),
        ] {
            assert!(!is_stale_transient_session_state(state));
        }
    }
}
