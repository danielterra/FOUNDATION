use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::{protobuf::Message as _, whatsapp as wa};

use crate::owl::DbExecutor;
use crate::whatsapp_store::{
    self as store, EncryptedRawPollVote, HistoryEventData, HistoryEventObservation,
    HistoryReactionTarget, HistoryTransformSource, IncomingWhatsAppMessage, IncomingWhatsAppStatus,
    PendingWhatsAppTransform, RawPollVote, RawProtocolEffect,
};
use crate::whatsapp_wire_validator::{extract_history_occurrences, HistoryOccurrences, Limits};
use tauri::Manager;

#[cfg(test)]
use super::live_transform::CaptureScan;
use super::live_transform::LiveTransform;
use super::WhatsAppClientExt;
use super::{history_event_key, history_raw_occurrence_identity, protocol_message_payload_type};

const WIRE_LIMITS: Limits = Limits {
    max_bytes: 64 * 1024 * 1024,
    max_depth: 64,
    max_fields: 1_000_000,
};
static RAW_PROTOCOL_FAILURE_LOG_BUDGET: AtomicUsize = AtomicUsize::new(10);
const IDLE_MIN: Duration = Duration::from_secs(5);
const IDLE_MAX: Duration = Duration::from_secs(60);

const TRANSFORM_PAGE_CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;
static LOGGED_UNCLASSIFIED_ERRORS: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();
static RAW_SAMPLE_COUNTS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

fn log_raw_sample(event: &str, reason: &str, detail: Option<&str>) {
    if !matches!(
        reason,
        "message_locator_missing"
            | "message_type_not_supported"
            | "message_metadata_or_identity_incomplete"
            | "live_stanza_marker_missing"
            | "reference_target_pending"
            | "reaction_target"
            | "unclassified_27654458fd852d5b"
            | "inbound_payload_unvalidated"
            | "live_raw_revision_changed"
    ) {
        return;
    }
    let Ok(mut counts) = RAW_SAMPLE_COUNTS.get_or_init(Default::default).lock() else {
        return;
    };
    let count = counts.entry(reason.to_owned()).or_default();
    if *count >= 5 {
        return;
    }
    *count += 1;
    crate::diagnostics::log_backend(
        "info",
        &format!(
            "[whatsapp] RAW transform sample event={event} reason={reason} detail={}",
            detail.unwrap_or("")
        ),
    );
}

pub(super) fn spawn(
    app: tauri::AppHandle,
    executor: DbExecutor,
    backend: Arc<store::OntologyWhatsAppBackend>,
    client: Arc<whatsapp_rust::Client>,
    service: super::WhatsAppService,
    history_events: tokio::sync::broadcast::Sender<super::HistorySyncPageResult>,
    history_cache_config: whatsapp_rust::cache_config::CacheConfig,
    mut finished: tokio::sync::watch::Receiver<bool>,
    running: Arc<AtomicBool>,
    wake: Arc<tokio::sync::Notify>,
) {
    tauri::async_runtime::spawn(async move {
        crate::diagnostics::log_backend(
            "info",
            "[whatsapp] RAW transformation worker task started",
        );
        let mut identity_wait_reported = false;
        while !*finished.borrow() {
            // The paired PN is persisted in the client's device snapshot and
            // remains available while its socket is offline. Local RAW history
            // must keep transforming in that state; only live capture promotion
            // and encrypted operations require an active connection.
            let paired_phone = client.pn();
            if let Some(account) = paired_phone.and_then(super::normalized_phone_from_pn_jid) {
                identity_wait_reported = false;
                if running
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let _guard = super::HistoryNotificationWorkerGuard(running.clone());
                    match store::ensure_whatsapp_import_scope(&executor, &account).await {
                        Ok(scope) => {
                            crate::diagnostics::log_backend(
                                "info",
                                &format!(
                                    "[whatsapp] RAW transformation worker started mode={}",
                                    if client.is_connected() {
                                        "connected"
                                    } else {
                                        "offline"
                                    }
                                ),
                            );
                            let live = LiveTransform {
                                executor: &executor,
                                backend: &backend,
                                client: &client,
                                account: &account,
                                scope: &scope,
                                service: &service,
                                history_events: &history_events,
                                history_cache_config: &history_cache_config,
                            };
                            run(app.clone(), live, finished, &wake).await;
                            break;
                        }
                        Err(_) => {
                            crate::diagnostics::log_backend(
                                "warn",
                                "[whatsapp] RAW transformation worker waiting reason=scope_setup_failed",
                            );
                        }
                    }
                }
            } else if !identity_wait_reported {
                crate::diagnostics::log_backend(
                    "info",
                    "[whatsapp] RAW transformation worker waiting reason=paired_phone_unavailable",
                );
                identity_wait_reported = true;
            }
            tokio::select! {
                biased;
                _ = finished.changed() => break,
                _ = tokio::time::sleep(IDLE_MIN) => {}
            }
        }
    });
}

struct Page {
    record: String,
    occurrences: HistoryOccurrences,
    paths: HashMap<String, usize>,
    // Keep the verified file protected while committing its derived facts.
    _lease: crate::core_ontology::file_protection::FileReadLease,
    _file: std::fs::File,
}

fn source_failure_reason(error: &str) -> &'static str {
    match error {
        "History provenance file unavailable" => "file_unavailable",
        "History provenance file size conflict" => "size_mismatch",
        "History provenance file hash conflict" => "digest_mismatch",
        "History provenance read failed" => "read_task",
        "RAW transform page format unrecognized" => "invalid_wire",
        "RAW transform page task failed" => "decode_task",
        _ => "provenance_or_file_access",
    }
}

fn deferred_reason(error: &str) -> String {
    if is_missing_control_target(error) {
        return "control_target_missing".into();
    }
    if error.starts_with("Inbound attempt protobuf not fully validated") {
        return "inbound_payload_unvalidated".into();
    }
    if error.starts_with("Verified live RAW source changed") {
        return "live_raw_revision_changed".into();
    }
    match error {
        "RAW reaction target is missing or ambiguous"
        | "Ambiguous RAW reaction target"
        | "RAW reaction target is missing" => return "reaction_target".into(),
        "Existing RAW message type conflict" => return "domain_type_conflict".into(),
        "Existing RAW message timestamp conflict" => return "domain_timestamp_conflict".into(),
        "Existing RAW message key conflict" => return "domain_key_conflict".into(),
        "Existing RAW message conversation conflict" => {
            return "domain_conversation_conflict".into();
        }
        "Existing RAW message sender conflict" => return "domain_sender_conflict".into(),
        "Existing RAW message sender origin conflict" => {
            return "domain_sender_origin_conflict".into();
        }
        "Live RAW message identity conflict" | "Live RAW text identity conflict" => {
            return "domain_identity_conflict".into();
        }
        "Inbound stanza marker missing" => return "live_stanza_marker_missing".into(),
        "Live inbound stanza marker missing; automatic repair disabled" => {
            return "live_inbound_marker_missing_repair_disabled".into();
        }
        "Live RAW settled without atomic domain linkage; automatic repair disabled" => {
            return "live_raw_settled_without_atomic_linkage".into();
        }
        "Live RAW has no unique verified message" => return "live_domain_unverified".into(),
        "RAW message reference target pending" | "RAW edit target not yet imported" => {
            return "reference_target_pending".into();
        }
        "RAW transform context preparation failed" => return "context_preparation".into(),
        "RAW transform media preparation failed" => return "media_preparation".into(),
        "Live RAW message already being processed" => return "live_lease_busy".into(),
        "WhatsApp account changed" => return "account_changed".into(),
        _ => {}
    }

    // Report only stable failure classes and schema property names. Error text
    // can include user supplied content, locators, or message identifiers.
    if error.starts_with("Validation error:") {
        return safe_error_property(error, "Property '")
            .or_else(|| safe_error_property(error, "property '"))
            .map(|property| format!("ontology_validation:{property}"))
            .unwrap_or_else(|| "ontology_validation".into());
    }
    if let Some((_, rest)) = error.split_once("Inherited restriction on ") {
        if let Some(property) = rest
            .split_whitespace()
            .next()
            .filter(|value| safe_schema_iri(value))
        {
            return format!("ontology_restriction_review:{property}");
        }
        return "ontology_restriction_review".into();
    }
    if error.contains("UNIQUE constraint failed") || error.contains("FOREIGN KEY constraint failed")
    {
        return "storage_constraint".into();
    }
    if error.contains("database is locked") || error.contains("SQLITE_BUSY") {
        return "storage_busy".into();
    }
    let fingerprint = safe_error_fingerprint(error);
    let logged = LOGGED_UNCLASSIFIED_ERRORS.get_or_init(|| Mutex::new(HashSet::new()));
    let should_log = logged
        .lock()
        .map(|mut fingerprints| {
            if fingerprints.contains(&fingerprint) || fingerprints.len() >= 64 {
                false
            } else {
                fingerprints.insert(fingerprint);
                true
            }
        })
        .unwrap_or(false);
    if should_log {
        let detail: String = error.chars().take(1200).collect();
        crate::diagnostics::log_backend(
            "warn",
            &format!(
                "[whatsapp] RAW transform unclassified error fingerprint={fingerprint:016x}: {detail}"
            ),
        );
    }
    format!("unclassified_{fingerprint:016x}")
}

fn is_missing_control_target(error: &str) -> bool {
    error == "RAW control target missing" || error.starts_with("RAW control target missing:")
}

#[cfg(test)]
mod deferred_reason_tests {
    use super::*;

    #[test]
    fn live_marker_inconsistencies_remain_visible_without_repair() {
        assert_eq!(
            deferred_reason("Live inbound stanza marker missing; automatic repair disabled"),
            "live_inbound_marker_missing_repair_disabled"
        );
        assert_eq!(
            deferred_reason(
                "Live RAW settled without atomic domain linkage; automatic repair disabled"
            ),
            "live_raw_settled_without_atomic_linkage"
        );
    }

    #[test]
    fn missing_edit_target_is_classified_as_pending_reference() {
        assert_eq!(
            deferred_reason("RAW edit target not yet imported"),
            "reference_target_pending"
        );
    }

    #[test]
    fn enriched_missing_control_target_is_classified_without_losing_detail() {
        let error = "RAW control target missing: protocol_type=Some(GROUP_MEMBER_LABEL_CHANGE) chat=example";
        assert!(is_missing_control_target(error));
        assert_eq!(deferred_reason(error), "control_target_missing");
        assert!(is_missing_control_target("RAW control target missing"));
        assert!(!is_missing_control_target("RAW control target missingness"));
    }

    #[test]
    fn text_with_known_reel_preview_keeps_nonempty_canonical_url_pending() {
        use whatsapp_rust::waproto::protobuf::MessageField;
        let mut message = wa::Message {
            extended_text_message: MessageField::some(wa::message::ExtendedTextMessage {
                text: Some("https://example.test/reel".into()),
                canonical_url: Some(String::new()),
                invite_link_group_type_v2: Some(
                    wa::message::extended_text_message::InviteLinkGroupType::DEFAULT,
                ),
                link_preview_metadata: MessageField::some(wa::message::LinkPreviewMetadata {
                    fb_experiment_id: Some(0),
                    link_media_duration: Some(30),
                    social_media_post_type: Some(
                        wa::message::link_preview_metadata::SocialMediaPostType::REEL,
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(crate::whatsapp_wire_validator::validate_message_payload(
            &message.encode_to_vec(),
            WIRE_LIMITS
        )
        .is_ok());
        assert!(extended_text(&message).is_some());
        message
            .extended_text_message
            .as_option_mut()
            .unwrap()
            .canonical_url = Some("https://different.example".into());
        assert!(extended_text(&message).is_none());
    }

    #[test]
    fn old_path_identity_remains_valid_after_message_key_becomes_readable() {
        use whatsapp_rust::waproto::protobuf::MessageField;
        let info = wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some("15551234567@s.whatsapp.net".into()),
                id: Some("message-1".into()),
                from_me: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        let account = "+15550000000";
        let digest = "sha256:page";
        let path = "/2:3/2:1/1:1";
        let payload = b"exact retained occurrence";
        let identity =
            history_raw_occurrence_identity(account, "message", None, payload, digest, path);
        let event = store::stable_iri(
            "WhatsAppRawEvent",
            &format!(
                "{}\0{identity}",
                crate::core_ontology::whatsapp::SESSION_IRI
            ),
        );
        assert!(matches_history_identity(
            &event,
            Some(&identity),
            digest,
            path,
            account,
            "message",
            &info,
            payload
        ));
        assert!(!matches_history_identity(
            &event,
            Some(&identity),
            digest,
            "/2:4/2:1/1:1",
            account,
            "message",
            &info,
            payload
        ));
        assert!(!matches_history_identity(
            &event,
            Some(&identity),
            digest,
            path,
            account,
            "message",
            &info,
            b"different"
        ));
    }
}

fn safe_error_property(error: &str, marker: &str) -> Option<String> {
    let property = error.split_once(marker)?.1.split('\'').next()?;
    safe_schema_iri(property).then(|| property.to_owned())
}

fn safe_schema_iri(value: &str) -> bool {
    value.starts_with("foundation:")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'))
}

fn safe_error_fingerprint(error: &str) -> u64 {
    // A fingerprint helps group identical errors without putting their text in
    // logs, where it may contain private message content or file locations.
    error.bytes().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

impl Page {
    async fn open(executor: &DbExecutor, source: &HistoryTransformSource) -> Result<Self, String> {
        Self::open_profiled(executor, source)
            .await
            .map(|(page, _)| page)
    }

    async fn open_profiled(
        executor: &DbExecutor,
        source: &HistoryTransformSource,
    ) -> Result<(Self, PageOpenMetrics), String> {
        let verify_started = std::time::Instant::now();
        store::verify_history_transform_page(executor, source.clone()).await?;
        let verify_ms = verify_started.elapsed().as_millis();
        let file_load_started = std::time::Instant::now();
        let (bytes, lease, file) = store::load_history_provenance_block(&source.proof).await?;
        let file_load_ms = file_load_started.elapsed().as_millis();
        let page_bytes = bytes.len() as u64;
        let extract_started = std::time::Instant::now();
        let (occurrences, paths) = tauri::async_runtime::spawn_blocking(move || {
            let occurrences = extract_history_occurrences(
                &bytes,
                bytes.len(),
                WIRE_LIMITS,
                &[&[2, 1], &[2, 2, 1], &[3], &[13]],
                100_000,
            )
            .map_err(|_| "RAW transform page format unrecognized")?;
            let paths = occurrences
                .occurrences()
                .iter()
                .enumerate()
                .filter(|(_, item)| !item.local_anomaly() && !item.ancestor_anomaly())
                .map(|(index, item)| {
                    let path = item
                        .path()
                        .iter()
                        .map(|part| format!("/{}:{}", part.tag, part.ordinal))
                        .collect::<String>();
                    (path, index)
                })
                .collect();
            Ok::<_, String>((occurrences, paths))
        })
        .await
        .map_err(|_| "RAW transform page task failed")??;
        Ok((
            Self {
                record: source.proof.record.clone(),
                occurrences,
                paths,
                _lease: lease,
                _file: file,
            },
            PageOpenMetrics {
                verify_ms,
                file_load_ms,
                extract_ms: extract_started.elapsed().as_millis(),
                bytes: page_bytes,
            },
        ))
    }

    fn bytes_at(&self, path: &str) -> Option<&[u8]> {
        self.occurrences.payload(*self.paths.get(path)?)
    }

    fn retained_bytes(&self) -> usize {
        self.occurrences.retained_memory_bytes()
            + self.paths.capacity() * std::mem::size_of::<(String, usize)>()
            + self.paths.keys().map(String::capacity).sum::<usize>()
    }

    fn message_at(
        &self,
        source: &HistoryTransformSource,
        account: &str,
    ) -> Option<(wa::WebMessageInfo, String)> {
        if !source.path.starts_with("/2:") {
            return None;
        }
        let payload = self.bytes_at(&source.path)?;
        let (conversation_path, _) = source.path[1..].split_once('/')?;
        let conversation_locator = format!("/{conversation_path}/1:1");
        let info = wa::WebMessageInfo::decode_from_slice(payload).ok()?;
        let chat = match self.bytes_at(&conversation_locator) {
            Some(bytes) => std::str::from_utf8(bytes).ok()?.to_owned(),
            None => history_message_chat(&info)?.to_owned(),
        };
        if source.identity.is_none()
            || !matches_history_source_identity(source, account, "message", &info, payload)
        {
            return None;
        }
        Some((info, chat))
    }

    fn action(&self, source: &HistoryTransformSource, account: &str) -> Option<Action> {
        let payload = self.bytes_at(&source.path)?;
        if source.path.starts_with("/13:") {
            let identity = call_occurrence_identity(
                &source.scope,
                &source.proof.digest,
                &source.path,
                payload,
            );
            let event = store::stable_iri(
                "WhatsAppRawEvent",
                &format!(
                    "{}\0{identity}",
                    crate::core_ontology::whatsapp::SESSION_IRI
                ),
            );
            if source.event != event || source.identity.as_deref() != Some(identity.as_str()) {
                return None;
            }
            let call = wa::CallLogRecord::decode_from_slice(payload).ok()?;
            return (call.encode_to_vec() == payload).then_some(Action::CallRecord(call));
        }
        let status_location = source.path.starts_with("/3:");
        let info = wa::WebMessageInfo::decode_from_slice(payload).ok()?;
        let conversation = if status_location {
            "status@broadcast"
        } else {
            let (conversation_path, _) = source.path[1..].split_once('/')?;
            let conversation_locator = format!("/{conversation_path}/1:1");
            match self.bytes_at(&conversation_locator) {
                Some(bytes) => std::str::from_utf8(bytes).ok()?,
                // Some authenticated history occurrences omit the enclosing
                // Conversation.id field. The message key carries the chat
                // identity; use it only when the locator is absent, never when
                // a present locator conflicts with the message key.
                None => history_message_chat(&info)?,
            }
        };
        if !matches_history_source_identity(
            source,
            account,
            if status_location { "status" } else { "message" },
            &info,
            payload,
        ) {
            return None;
        }
        classify(
            &info,
            conversation,
            &source.proof.record,
            &source.path,
            account,
        )
    }

    fn action_rejection_reason(&self, source: &HistoryTransformSource) -> &'static str {
        if source.path.starts_with("/13:") {
            let Some(payload) = self.bytes_at(&source.path) else {
                return "call_locator_missing";
            };
            if wa::CallLogRecord::decode_from_slice(payload).is_err() {
                return "call_payload_unrecognized";
            }
            return "call_identity_unverified";
        }
        if source.path.starts_with("/3:") {
            return "status_unrecognized_or_incomplete";
        }
        let Some(payload) = self.bytes_at(&source.path) else {
            return "message_locator_missing";
        };
        let Ok(info) = wa::WebMessageInfo::decode_from_slice(payload) else {
            return "message_payload_unrecognized";
        };
        let Some((conversation_path, _)) = source.path[1..].split_once('/') else {
            return "message_locator_unrecognized";
        };
        let conversation_locator = format!("/{conversation_path}/1:1");
        let chat = match self.bytes_at(&conversation_locator) {
            Some(bytes) => match std::str::from_utf8(bytes) {
                Ok(chat) => chat,
                Err(_) => return "message_conversation_locator_invalid_utf8",
            },
            None => match history_message_chat(&info) {
                Some(chat) => chat,
                None => return "message_conversation_and_key_missing",
            },
        };
        let Some(key) = info.key.as_option() else {
            return "message_key_missing";
        };
        if key.remote_jid.as_deref() != Some(chat) {
            return "message_conversation_mismatch";
        }
        let Some(message) = info.message.as_option() else {
            return "message_stub_or_empty";
        };
        if key.id.as_deref().is_none_or(|id| !usable_key(id)) {
            return "message_id_missing_or_invalid";
        }
        let group = chat.ends_with("@g.us");
        if !group && !user_jid(chat) {
            return "message_conversation_kind_unsupported";
        }
        if sender_identity(&info, key, chat, group).is_none() {
            return "message_sender_identity_incomplete";
        }
        if info.message_timestamp.is_none() {
            return "message_timestamp_missing";
        }
        if super::live_transform::protected_temporary_kind(message).is_none()
            && super::live_transform::supported_media(message).is_none()
            && super::live_transform::supported_structured_message(message).is_none()
            && message.conversation.is_none()
            && extended_text(message).is_none()
            && message.reaction_message.as_option().is_none()
            && super::live_transform::supported_protocol(message).is_none()
            && super::live_transform::supported_call_log(message).is_none()
        {
            return "message_type_not_supported";
        }
        "message_metadata_or_identity_incomplete"
    }
}

fn matches_history_source_identity(
    source: &HistoryTransformSource,
    account: &str,
    kind: &str,
    info: &wa::WebMessageInfo,
    payload: &[u8],
) -> bool {
    matches_history_identity(
        &source.event,
        source.identity.as_deref(),
        &source.proof.digest,
        &source.path,
        account,
        kind,
        info,
        payload,
    )
}

fn matches_history_identity(
    event: &str,
    stored_identity: Option<&str>,
    digest: &str,
    path: &str,
    account: &str,
    kind: &str,
    info: &wa::WebMessageInfo,
    payload: &[u8],
) -> bool {
    // An earlier parser can have indexed an unknown occurrence by immutable
    // page/path/payload rather than by its then-unreadable message key. Both
    // identities must be derived from this verified source, never invented.
    [info.key.as_option(), None].into_iter().any(|key| {
        let identity = history_raw_occurrence_identity(account, kind, key, payload, digest, path);
        event
            == store::stable_iri(
                "WhatsAppRawEvent",
                &format!(
                    "{}\0{identity}",
                    crate::core_ontology::whatsapp::SESSION_IRI
                ),
            )
            && stored_identity.is_none_or(|value| value == identity)
    })
}

fn history_message_chat(info: &wa::WebMessageInfo) -> Option<&str> {
    let remote_jid = info.key.as_option()?.remote_jid.as_deref()?;
    let valid_group =
        remote_jid.ends_with("@g.us") && remote_jid.parse::<whatsapp_rust::Jid>().is_ok();
    (valid_group || user_jid(remote_jid)).then_some(remote_jid)
}

#[derive(Default)]
struct PageOpenMetrics {
    verify_ms: u128,
    file_load_ms: u128,
    extract_ms: u128,
    bytes: u64,
}

enum Action {
    Message(
        IncomingWhatsAppMessage,
        Vec<HistoryEventObservation>,
        Vec<RawPollVote>,
    ),
    Status(IncomingWhatsAppStatus),
    Call(HistoryEventObservation),
    CallRecord(wa::CallLogRecord),
    Protocol(RawProtocolEffect),
    EncryptedVote(EncryptedRawPollVote),
    EncryptedEventResponse(store::EncryptedRawEventResponse),
    Reaction(HistoryEventObservation, HistoryReactionTarget),
    SkipOperational,
}

fn user_jid(value: &str) -> bool {
    value.parse::<whatsapp_rust::Jid>().is_ok()
        && (value.ends_with("@s.whatsapp.net") || value.ends_with("@lid"))
}

fn usable_key(value: &str) -> bool {
    !value.is_empty() && !value.contains('|') && value.trim() == value
}

pub(super) fn extended_text(message: &wa::Message) -> Option<&wa::message::ExtendedTextMessage> {
    let text = message.extended_text_message.as_option()?;
    let mut recognized = whatsapp_rust::waproto::proto!(wa::message::ExtendedTextMessage {
        text: text.text.clone(),
        context_info: text.context_info.clone(),
        matched_text: text.matched_text.clone(),
        title: text.title.clone(),
        description: text.description.clone(),
        preview_type: text.preview_type,
        jpeg_thumbnail: text.jpeg_thumbnail.clone(),
        text_argb: text.text_argb,
        background_argb: text.background_argb,
        font: text.font,
        do_not_play_inline: text.do_not_play_inline,
        ..Default::default()
    });
    if text.invite_link_group_type_v2
        == Some(wa::message::extended_text_message::InviteLinkGroupType::DEFAULT)
    {
        recognized.invite_link_group_type_v2 = text.invite_link_group_type_v2;
    }
    if let Some(preview) = text.link_preview_metadata.as_option() {
        let understood = whatsapp_rust::waproto::proto!(wa::message::LinkPreviewMetadata {
            fb_experiment_id: preview.fb_experiment_id.filter(|value| *value == 0),
            link_media_duration: preview.link_media_duration,
            social_media_post_type: preview.social_media_post_type.filter(|value| {
                *value == wa::message::link_preview_metadata::SocialMediaPostType::REEL
            }),
            ..Default::default()
        });
        if understood.encode_to_vec() == preview.encode_to_vec() {
            recognized.link_preview_metadata = text.link_preview_metadata.clone();
        }
    }
    (recognized.encode_to_vec() == text.encode_to_vec()
        && store::supported_message_context(message).is_ok())
    .then_some(text)
}

fn classify(
    info: &wa::WebMessageInfo,
    chat: &str,
    raw_record: &str,
    source_path: &str,
    account: &str,
) -> Option<Action> {
    // @story foundation:UserStory_1796129943147
    // @ac foundation:AcceptanceCriterion_1796129963253
    // @ac foundation:AcceptanceCriterion_1796129973026
    // @ac foundation:AcceptanceCriterion_1796129973119
    if chat == "status@broadcast" {
        return classify_status(info, account).map(Action::Status);
    }
    let group = chat.ends_with("@g.us") && chat.parse::<whatsapp_rust::Jid>().is_ok();
    if !group && !user_jid(chat) {
        return None;
    }
    let key = info.key.as_option()?;
    if key.remote_jid.as_deref() != Some(chat) {
        return None;
    }
    let Some(message) = info.message.as_option() else {
        return (info.reactions.is_empty()
            && info.message_stub_type == Some(wa::web_message_info::StubType::REVOKE))
        .then_some(Action::SkipOperational);
    };
    if let Some(update) = super::live_transform::supported_encrypted_event_response(message) {
        let (responder, from_me) = sender_identity(info, key, chat, group)?;
        let id = key.id.as_deref().filter(|id| usable_key(id))?;
        let target = reaction_target(update.event_creation_message_key.as_option()?, chat)?;
        return (info.reactions.is_empty() && info.poll_updates.is_empty()).then(|| {
            Action::EncryptedEventResponse(store::EncryptedRawEventResponse {
                target,
                responder: responder.into(),
                from_me,
                id: id.into(),
                encrypted: update.clone(),
            })
        });
    }
    if let Some(update) = super::live_transform::supported_encrypted_vote(message) {
        let (voter, from_me) = sender_identity(info, key, chat, group)?;
        let id = key.id.as_deref().filter(|id| usable_key(id))?;
        let target = reaction_target(update.poll_creation_message_key.as_option()?, chat)?;
        let encrypted = update.vote.as_option()?.clone();
        return (info.reactions.is_empty() && info.poll_updates.is_empty()).then(|| {
            Action::EncryptedVote(EncryptedRawPollVote {
                target,
                voter: voter.into(),
                from_me,
                id: id.into(),
                sent_at_ms: update.sender_timestamp_ms,
                encrypted,
            })
        });
    }
    if let Some(protocol) = super::live_transform::supported_protocol(message) {
        let (actor, from_me) = sender_identity(info, key, chat, group)?;
        return info.reactions.is_empty().then(|| {
            Action::Protocol(RawProtocolEffect {
                protocol: protocol.clone(),
                chat: chat.into(),
                actor: actor.into(),
                from_me,
            })
        });
    }
    let mut recognized = whatsapp_rust::waproto::proto!(wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    });
    if let Some(call) = super::live_transform::supported_call_log(message) {
        let (sender, from_me) = sender_identity(info, key, chat, group)?;
        let id = key.id.as_deref().filter(|id| usable_key(id))?;
        return (info.reactions.is_empty() && info.poll_updates.is_empty()).then(|| {
            Action::Call(HistoryEventObservation {
                raw_record: raw_record.to_owned(),
                occurrence_path: format!("{source_path}/2:1/69:1"),
                version: "v1".into(),
                envelope_key: Some(store::HistoryEventKey {
                    id: Some(id.to_owned()),
                    remote_jid: Some(chat.to_owned()),
                    participant: Some(sender.to_owned()),
                    from_me: Some(from_me),
                }),
                data: call,
            })
        });
    }
    if let Some(reaction) = message.reaction_message.as_option() {
        // The context is metadata. Other meaningful payloads can add outputs
        // in a later classifier and keep this occurrence pending until then.
        recognized.reaction_message = message.reaction_message.clone();
        if !info.reactions.is_empty() || recognized.encode_to_vec() != message.encode_to_vec() {
            return None;
        }
        let target_key = reaction.key.as_option()?;
        let (sender, from_me) = sender_identity(info, key, chat, group)?;
        if !key.id.as_deref().is_some_and(usable_key) {
            return None;
        }
        let target = reaction_target(target_key, chat)?;
        let event = HistoryEventObservation {
            raw_record: raw_record.to_owned(),
            occurrence_path: format!("{source_path}/2:1/46:1"),
            version: "v1".into(),
            envelope_key: Some(store::HistoryEventKey {
                participant: Some(if from_me { "self" } else { sender }.to_owned()),
                ..history_event_key(key)
            }),
            data: HistoryEventData::Reaction {
                key: Some(history_event_key(target_key)),
                text: reaction.text.clone(),
                grouping_key: reaction.grouping_key.clone(),
                timestamp_ms: reaction.sender_timestamp_ms,
                unread: None,
            },
        };
        return Some(Action::Reaction(event, target));
    }

    let temporary = super::live_transform::protected_temporary_kind(message);
    let media = temporary
        .is_none()
        .then(|| super::live_transform::supported_media(message))
        .flatten();
    let structured = super::live_transform::supported_structured_message(message);
    let structured_text = structured.map(|_| super::structured_message_text(message));
    let content = if let Some(kind) = temporary {
        // @story foundation:UserStory_1796129943147
        // @ac foundation:AcceptanceCriterion_1797335080221
        recognized = message.clone();
        Some((
            super::live_transform::retained_ephemeral_text(message).unwrap_or_default(),
            kind,
        ))
    } else if let Some(kind) = structured {
        recognized = message.clone();
        Some((structured_text.as_deref().unwrap_or_default(), kind))
    } else if let Some((kind, contents)) = media.as_ref() {
        recognized = message.clone();
        Some((contents.get_caption().unwrap_or_default(), *kind))
    } else if let Some(content) = message.conversation.as_deref() {
        recognized.conversation = message.conversation.clone();
        Some((content, "conversation"))
    } else if let Some(extended) = extended_text(message) {
        recognized.extended_text_message = message.extended_text_message.clone();
        extended
            .text
            .as_deref()
            .map(|text| (text, "extendedTextMessage"))
    } else {
        None
    };
    if let Some((text, payload_type)) = content {
        if (text.trim().is_empty()
            && media.is_none()
            && structured.is_none()
            && temporary.is_none())
            || recognized.encode_to_vec() != message.encode_to_vec()
        {
            return None;
        }
        let message_id = key.id.as_deref().filter(|value| usable_key(value))?;
        let (sender, from_me) = sender_identity(info, key, chat, group)?;
        let timestamp_seconds = i64::try_from(info.message_timestamp?).ok()?;
        chrono::DateTime::from_timestamp(timestamp_seconds, 0)?;
        let sender_name = info
            .push_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let recipient_is_self = !group && !from_me;
        let conversation_name = if !group && !from_me {
            sender_name.clone()
        } else {
            None
        };
        let reactions = info
            .reactions
            .iter()
            .enumerate()
            .map(|(index, reaction)| {
                let key = reaction.key.as_option()?;
                if !key.id.as_deref().is_some_and(usable_key)
                    || key
                        .remote_jid
                        .as_deref()
                        .is_some_and(|remote| remote != chat)
                {
                    return None;
                }
                let envelope = store::HistoryEventKey {
                    remote_jid: Some(chat.to_owned()),
                    from_me: key.from_me,
                    id: key.id.clone(),
                    participant: key.participant.clone(),
                };
                Some(HistoryEventObservation {
                    raw_record: raw_record.to_owned(),
                    occurrence_path: format!("{source_path}/41:{}", index + 1),
                    version: "v1".into(),
                    envelope_key: Some(envelope),
                    data: HistoryEventData::Reaction {
                        key: Some(store::HistoryEventKey {
                            remote_jid: Some(chat.to_owned()),
                            from_me: Some(from_me),
                            id: Some(message_id.to_owned()),
                            participant: Some(if from_me { "self" } else { sender }.to_owned()),
                        }),
                        text: reaction.text.clone(),
                        grouping_key: reaction.grouping_key.clone(),
                        timestamp_ms: reaction.sender_timestamp_ms,
                        unread: reaction.unread,
                    },
                })
            })
            .collect::<Option<Vec<_>>>()?;
        if !info.poll_updates.is_empty() && !payload_type.starts_with("pollCreationMessage") {
            return None;
        }
        let poll_votes = info
            .poll_updates
            .iter()
            .map(|update| {
                let key = update.poll_update_message_key.as_option()?;
                if key
                    .remote_jid
                    .as_deref()
                    .is_some_and(|remote| remote != chat)
                {
                    return None;
                }
                let id = key.id.as_deref().filter(|id| usable_key(id))?;
                let from_me = key.from_me?;
                let voter = match key.participant.as_deref() {
                    Some(voter) if user_jid(voter) => voter,
                    None if from_me => "self",
                    None if !group => chat,
                    _ => return None,
                };
                Some(RawPollVote {
                    id: id.into(),
                    voter: voter.into(),
                    from_me,
                    sent_at_ms: update.sender_timestamp_ms,
                    options: update.vote.as_option()?.selected_options.clone(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let media = media.and_then(|(_, contents)| super::media_source(contents));
        let media_type = super::media_type(message, media.as_ref());
        let media_available = media.is_some();
        return Some(Action::Message(
            IncomingWhatsAppMessage {
                conversation_key: chat.to_string(),
                conversation_name,
                message_key: format!("{message_id}|{sender}|{from_me}"),
                sender: sender.to_string(),
                sender_identity: if from_me {
                    "self".into()
                } else {
                    sender.to_string()
                },
                sender_name,
                sender_is_self: from_me,
                direction_observed: Some(from_me),
                recipient_identity: if recipient_is_self {
                    "self".into()
                } else {
                    chat.to_string()
                },
                recipient_name: None,
                recipient_is_self,
                recipient_is_conversation: group,
                content: text.to_string(),
                payload_type: payload_type.into(),
                extraction_status: if temporary.is_some() && text.is_empty() {
                    "restricted"
                } else {
                    "available"
                }
                .into(),
                raw_payload: (media_available
                    || structured.is_some()
                    || temporary.is_some()
                    || store::album_association(message).ok().flatten().is_some()
                    || message
                        .extended_text_message
                        .as_option()
                        .is_some_and(|text| text.context_info.is_set()))
                .then(|| message.encode_to_vec()),
                timestamp_seconds,
                media_type,
                media,
                origin: "history",
            },
            reactions,
            poll_votes,
        ));
    }

    (info.reactions.is_empty() && is_operational_message(message))
        .then_some(Action::SkipOperational)
}

fn classify_status(info: &wa::WebMessageInfo, account: &str) -> Option<IncomingWhatsAppStatus> {
    // @story foundation:UserStory_1796129943147
    // @ac foundation:AcceptanceCriterion_1796129973026
    // @ac foundation:AcceptanceCriterion_1796129973119
    let key = info.key.as_option()?;
    let message = info.message.as_option()?;
    if key
        .remote_jid
        .as_deref()
        .is_some_and(|chat| chat != "status@broadcast")
        || !info.reactions.is_empty()
    {
        return None;
    }
    let id = key.id.as_deref().filter(|value| usable_key(value))?;
    let (author, from_me) = sender_identity(info, key, "status@broadcast", true)?;
    let author = if from_me && author == "self" {
        format!("{}@s.whatsapp.net", account.trim_start_matches('+'))
    } else {
        author.to_owned()
    };
    if !user_jid(&author) {
        return None;
    }
    let timestamp_seconds = i64::try_from(info.message_timestamp?).ok()?;
    chrono::DateTime::from_timestamp(timestamp_seconds, 0)?;
    let payload = super::live_transform::supported_media(message);
    let (payload_type, content, media) = match payload {
        Some((kind, contents))
            if !matches!(
                kind,
                "audioStickerMessage" | "stickerMessage" | "lottieStickerMessage"
            ) =>
        {
            (
                kind,
                contents.get_caption().unwrap_or_default(),
                super::media_source(contents),
            )
        }
        None if super::live_transform::supports_text(&message.encode_to_vec(), message, false) => {
            let content = message
                .conversation
                .as_deref()
                .or_else(|| extended_text(message).and_then(|value| value.text.as_deref()))?;
            (
                if message.conversation.is_some() {
                    "conversation"
                } else {
                    "extendedTextMessage"
                },
                content,
                None,
            )
        }
        _ => return None,
    };
    Some(IncomingWhatsAppStatus {
        status_key: format!("{id}|{author}"),
        author_identity: author,
        author_name: info
            .push_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        author_is_self: from_me,
        content: content.to_owned(),
        payload_type: payload_type.to_owned(),
        raw_payload: media.is_some().then(|| message.encode_to_vec()),
        timestamp_seconds,
        media_type: super::media_type(message, media.as_ref()),
        media,
    })
}

pub(crate) fn reaction_target(key: &wa::MessageKey, chat: &str) -> Option<HistoryReactionTarget> {
    if key
        .remote_jid
        .as_deref()
        .is_some_and(|remote| remote != chat)
    {
        return None;
    }
    let group = chat.ends_with("@g.us") && chat.parse::<whatsapp_rust::Jid>().is_ok();
    if !group && !user_jid(chat) {
        return None;
    }
    let message_id = key.id.as_deref().filter(|value| usable_key(value))?;
    let from_me = key.from_me?;
    let participant = match key.participant.as_deref() {
        Some(value) if user_jid(value) => value,
        Some(_) => return None,
        None if from_me => "self",
        None if !group => chat,
        None => return None,
    };
    Some(HistoryReactionTarget {
        conversation: chat.into(),
        message_id: message_id.into(),
        participant: participant.into(),
        from_me,
    })
}

pub(super) fn is_operational_message(message: &wa::Message) -> bool {
    let mut recognized = whatsapp_rust::waproto::proto!(wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    });
    let operational_protocol = message
        .protocol_message
        .as_option()
        .and_then(|protocol| protocol.r#type)
        .is_some_and(|kind| {
            matches!(
                protocol_message_payload_type(kind),
                "protocolMessage:Revoke"
                    | "protocolMessage:HistorySyncNotification"
                    | "protocolMessage:AppStateSyncKeyShare"
                    | "protocolMessage:AppStateSyncKeyRequest"
                    | "protocolMessage:PeerDataOperationResponse"
                    | "protocolMessage:InitialSecurityNotificationSettingSync"
            )
        });
    if operational_protocol {
        recognized.protocol_message = message.protocol_message.clone();
    }
    recognized.sender_key_distribution_message = message.sender_key_distribution_message.clone();
    recognized.fast_ratchet_key_sender_key_distribution_message = message
        .fast_ratchet_key_sender_key_distribution_message
        .clone();
    recognized.message_history_notice = message.message_history_notice.clone();
    let operational = operational_protocol
        || recognized.sender_key_distribution_message.is_set()
        || recognized
            .fast_ratchet_key_sender_key_distribution_message
            .is_set()
        || recognized.message_history_notice.is_set();
    operational && recognized.encode_to_vec() == message.encode_to_vec()
}

fn sender_identity<'a>(
    info: &'a wa::WebMessageInfo,
    key: &'a wa::MessageKey,
    chat: &'a str,
    group: bool,
) -> Option<(&'a str, bool)> {
    let from_me = key.from_me?;
    let participant = info
        .participant
        .as_deref()
        .filter(|value| !value.is_empty());
    let key_participant = key.participant.as_deref().filter(|value| !value.is_empty());
    if participant
        .zip(key_participant)
        .is_some_and(|(left, right)| left != right)
    {
        return None;
    }
    if let Some(sender) = participant
        .or(key_participant)
        .filter(|value| user_jid(value))
    {
        Some((sender, from_me))
    } else if from_me {
        Some(("self", true))
    } else if !group && participant.or(key_participant).is_none() {
        Some((chat, false))
    } else {
        None
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemporaryWhatsAppPreview {
    text: String,
    expires_at_ms: i64,
}

fn temporary_history_preview(
    info: &wa::WebMessageInfo,
    chat: &str,
    now: i64,
) -> Option<(TemporaryWhatsAppPreview, HistoryReactionTarget)> {
    let wrapper = info.message.as_option()?;
    if super::live_transform::protected_temporary_kind(wrapper) != Some("ephemeralMessage") {
        return None;
    }
    let key = info.key.as_option()?;
    if key.remote_jid.as_deref() != Some(chat) {
        return None;
    }
    let (participant, from_me) = sender_identity(info, key, chat, chat.ends_with("@g.us"))?;
    let id = key.id.as_deref().filter(|id| usable_key(id))?;
    // The original envelope gives a time anchored to the same verified
    // second-resolution message timestamp and an explicit duration.
    let start = info.ephemeral_start_timestamp?;
    if start != info.message_timestamp? {
        return None;
    }
    let duration = u64::from(info.ephemeral_duration.filter(|duration| *duration > 0)?);
    let expiry = start.checked_add(duration)?;
    if info
        .ephemeral_expiration_timestamp
        .is_some_and(|explicit| explicit != expiry)
    {
        return None;
    }
    let expiry = i64::try_from(expiry).ok()?;
    if expiry <= now || i64::try_from(start).ok()? > now {
        return None;
    }
    let text = wrapper.get_base_message().text_content()?.trim();
    if text.is_empty() || text.len() > 16 * 1024 {
        return None;
    }
    Some((
        TemporaryWhatsAppPreview {
            text: text.to_owned(),
            expires_at_ms: expiry.checked_mul(1000)?,
        },
        HistoryReactionTarget {
            conversation: chat.into(),
            message_id: id.into(),
            participant: participant.into(),
            from_me,
        },
    ))
}

pub(crate) async fn read_temporary_history_preview(
    executor: &DbExecutor,
    message: String,
    scope: String,
    account: &str,
) -> Result<Option<TemporaryWhatsAppPreview>, String> {
    let Some(source) =
        store::protected_temporary_history_source(executor, message.clone(), scope).await?
    else {
        return Ok(None);
    };
    let page = Page::open(executor, &source).await?;
    let Some((info, chat)) = page.message_at(&source, account) else {
        return Ok(None);
    };
    let Some((preview, target)) =
        temporary_history_preview(&info, &chat, chrono::Utc::now().timestamp())
    else {
        return Ok(None);
    };
    if !store::check_temporary_preview_message(executor, message, target).await?
        || preview.expires_at_ms <= chrono::Utc::now().timestamp_millis()
    {
        return Ok(None);
    }
    Ok(Some(preview))
}

fn call_occurrence_identity(scope: &str, digest: &str, path: &str, payload: &[u8]) -> String {
    let payload_digest = crate::files::sha256_hex(payload);
    let identity = serde_json::json!(["whatsapp-call-log-v1", scope, digest, path, payload_digest]);
    crate::files::sha256_hex(identity.to_string().as_bytes())
}

pub(crate) async fn discover_history_calls(
    executor: &DbExecutor,
    scope: &str,
    cursor: &mut Option<String>,
) -> Result<bool, String> {
    let (pages, next) =
        store::unindexed_history_call_pages(executor, scope.to_owned(), cursor.clone()).await?;
    let mut failed = false;
    for proof in pages {
        if index_history_calls(executor, scope, proof).await.is_err() {
            failed = true;
        }
        tokio::task::yield_now().await;
    }
    *cursor = next;
    if failed {
        return Err("One or more RAW call history pages remain pending".into());
    }
    Ok(cursor.is_some())
}

async fn index_history_calls(
    executor: &DbExecutor,
    scope: &str,
    proof: store::HistoryRawProof,
) -> Result<(), String> {
    let (bytes, _lease, _file) = store::load_history_provenance_block(&proof).await?;
    let digest = proof.digest.clone();
    let indexed_scope = scope.to_owned();
    let occurrences = tokio::task::spawn_blocking(move || {
        let extracted =
            extract_history_occurrences(&bytes, bytes.len(), WIRE_LIMITS, &[&[13]], 100_000)
                .map_err(|_| "RAW call history wire invalid")?;
        if extracted.inconclusive() {
            return Err("RAW call history wire remains inconclusive");
        }
        extracted
            .occurrences()
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                if entry.local_anomaly() || entry.ancestor_anomaly() {
                    return Err("RAW call locator remains inconclusive");
                }
                let path = entry
                    .path()
                    .iter()
                    .map(|segment| format!("/{}:{}", segment.tag, segment.ordinal))
                    .collect::<String>();
                let payload = extracted.payload(index).ok_or("RAW call payload missing")?;
                Ok((
                    call_occurrence_identity(&indexed_scope, &digest, &path, payload),
                    path,
                ))
            })
            .collect::<Result<Vec<_>, _>>()
    })
    .await
    .map_err(|_| "RAW call history indexing task failed")??;
    for (identity, path) in occurrences {
        store::persist_history_raw_occurrence(
            executor,
            proof.clone(),
            identity,
            path,
            "call_log".into(),
            true,
            store::RawHistoryHeader::default(),
            scope.to_owned(),
        )
        .await?;
    }
    store::mark_history_call_page_indexed(executor, scope.to_owned(), proof).await
}

async fn run(
    app: tauri::AppHandle,
    live: LiveTransform<'_>,
    mut finished: tokio::sync::watch::Receiver<bool>,
    wake: &tokio::sync::Notify,
) {
    let mut idle = IDLE_MIN;
    let mut call_page_cursor = None;
    while !*finished.borrow() {
        let result = tokio::select! {
            biased;
            _ = finished.changed() => break,
            result = async {
                let cycle_started = std::time::Instant::now();
                let official_capture_started = std::time::Instant::now();
                let official_capture = super::process_pending_official_raw_captures(
                    live.executor,
                    live.client,
                    &app,
                    live.scope,
                    live.service,
                    live.history_events,
                    live.history_cache_config,
                ).await;
                let official_capture_ms = official_capture_started.elapsed().as_millis();
                if official_capture.is_err() {
                    crate::diagnostics::log_backend("warn", "[whatsapp] official RAW recovery scan will retry");
                }
                let call_discovery_started = std::time::Instant::now();
                let call_index = discover_history_calls(live.executor, live.scope, &mut call_page_cursor).await;
                let call_discovery_ms = call_discovery_started.elapsed().as_millis();
                if call_index.is_err() {
                    crate::diagnostics::log_backend("warn", "[whatsapp] RAW call discovery will retry");
                }
                let scan_started = std::time::Instant::now();
                let transformed = scan_supported(live.executor, live.account, live.scope, |_| true, Some(&live), Some(&app), Some(wake)).await?;
                let scan_ms = scan_started.elapsed().as_millis();
                let cycle_ms = cycle_started.elapsed().as_millis();
                if official_capture_ms >= 50 || call_discovery_ms >= 50 || cycle_ms >= 1_000 {
                    crate::diagnostics::log_backend("info", &format!(
                        "[whatsapp] RAW transformation cycle official_capture_recovery_ms={official_capture_ms} call_discovery_ms={call_discovery_ms} scan_ms={scan_ms} total_ms={cycle_ms} call_index_more={}",
                        call_index.as_ref().copied().unwrap_or(false),
                    ));
                }
                Ok::<_, String>(transformed || call_index.unwrap_or(false) || official_capture.unwrap_or(false))
            } => result,
        };
        match result {
            Ok(true) => idle = IDLE_MIN,
            Ok(false) => idle = (idle * 2).min(IDLE_MAX),
            Err(_) => {
                crate::diagnostics::log_backend(
                    "warn",
                    "[whatsapp] RAW transformation scan will retry",
                );
                idle = (idle * 2).min(IDLE_MAX);
            }
        }
        let Some(new_raw_arrived) = wait_for_next_cycle(&mut finished, wake, idle).await else { break };
        if new_raw_arrived {
            idle = IDLE_MIN;
        }
    }
}

pub(crate) async fn wait_for_next_cycle(
    finished: &mut tokio::sync::watch::Receiver<bool>,
    wake: &tokio::sync::Notify,
    idle: Duration,
) -> Option<bool> {
    tokio::select! {
        biased;
        _ = finished.changed() => None,
        _ = wake.notified() => Some(true),
        _ = tokio::time::sleep(idle) => Some(false),
    }
}

#[cfg(test)]
pub(crate) async fn scan(
    executor: &DbExecutor,
    account: &str,
    scope: &str,
) -> Result<bool, String> {
    scan_supported(executor, account, scope, |_| true, None, None, None).await
}

// Compare a worker release with fewer recognizers to the current one using
// the same stored bytes, including the durable outcomes left in the store.
#[cfg(test)]
pub(crate) async fn scan_before_conversation_support(
    executor: &DbExecutor,
    account: &str,
    scope: &str,
) -> Result<bool, String> {
    scan_supported(
        executor,
        account,
        scope,
        |action| match action {
            Action::SkipOperational => false,
            Action::Message(message, _, _) => message.payload_type != "conversation",
            _ => true,
        },
        None,
        None,
        None,
    )
    .await
}

// Poll the notification without waiting for it, at each history page boundary.
#[cfg(test)]
async fn consume_ready_wake(wake: &tokio::sync::Notify) -> bool {
    tokio::select! {
        biased;
        _ = wake.notified() => true,
        _ = std::future::ready(()) => false,
    }
}

// Coalesce wakes while a snapshot is being drained. The next pass sees
// arrivals committed after that snapshot without resetting the current cursor.
#[cfg(test)]
#[derive(Default)]
struct NewestCaptureSchedule {
    scan: Option<CaptureScan>,
    pending: bool,
    reusable: Option<CaptureScan>,
}

#[cfg(test)]
impl NewestCaptureSchedule {
    fn observe_wake(&mut self, wake: bool) {
        self.pending |= wake;
    }

    fn step(&mut self, floor: Option<i64>, allow_start: bool) -> Option<&mut CaptureScan> {
        if self.scan.as_ref().is_some_and(|scan| scan.done) {
            self.reusable = self.scan.take();
        }
        if self.scan.is_none() && self.pending && allow_start {
            let mut scan = self
                .reusable
                .take()
                .unwrap_or_else(CaptureScan::newest_pass);
            scan.restart_newest(floor);
            self.scan = Some(scan);
            self.pending = false;
        }
        self.scan.as_mut()
    }

    fn current_done(&self) -> bool {
        self.scan.as_ref().is_none_or(|scan| scan.done)
    }

    fn defer_active(&mut self) {
        if let Some(scan) = &mut self.scan {
            scan.defer_pass();
        }
        self.pending = false;
    }
}

async fn scan_supported(
    executor: &DbExecutor,
    account: &str,
    scope: &str,
    supported: impl Fn(&Action) -> bool,
    live: Option<&LiveTransform<'_>>,
    app: Option<&tauri::AppHandle>,
    _wake: Option<&tokio::sync::Notify>,
) -> Result<bool, String> {
    let mut cursor = None;
    let mut page_cache = VecDeque::<Page>::new();
    let mut page_cache_bytes = 0usize;
    let mut phone_index = None;
    let mut transformed = 0usize;
    let mut recognized = 0usize;
    let mut deferred = 0usize;
    let mut unsupported = 0usize;
    let mut source_failures = 0usize;
    let mut sources_scanned = 0usize;
    let mut source_page_records = 0usize;
    let mut page_open_count = 0usize;
    let mut page_cache_hits = 0usize;
    let mut page_cache_evictions = 0usize;
    let mut page_verify_ms = 0u128;
    let mut page_file_load_ms = 0u128;
    let mut page_extract_ms = 0u128;
    let mut page_bytes = 0u64;
    let mut page_open_ms = 0u128;
    let mut candidate_scan_ms = 0u128;
    let mut action_ms = 0u128;
    let mut persistence_ms = 0u128;
    let mut counter_schedule_ms = 0u128;
    let mut counter_schedule_calls = 0usize;
    let mut source_reasons = BTreeMap::new();
    let mut deferred_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut source_kinds = BTreeMap::new();
    let mut unsupported_reasons = BTreeMap::new();
    let mut next_report = std::time::Instant::now();
    let mut raw_scan_done = false;
    let scan_started = std::time::Instant::now();
    loop {
        let (sources, next) = if raw_scan_done {
            (Vec::new(), None)
        } else {
            let scan_started = std::time::Instant::now();
            let result =
                store::pending_history_transforms(executor, scope.to_owned(), cursor.take())
                    .await?;
            candidate_scan_ms += scan_started.elapsed().as_millis();
            result
        };
        sources_scanned += sources.len();
        source_page_records += sources
            .iter()
            .filter_map(|source| match source {
                PendingWhatsAppTransform::History(source) => Some(source.proof.record.as_str()),
                PendingWhatsAppTransform::Live { .. } => None,
            })
            .collect::<HashSet<_>>()
            .len();
        for source in sources {
            let source = match source {
                PendingWhatsAppTransform::History(source) => source,
                PendingWhatsAppTransform::Live {
                    event,
                    job,
                    settled,
                } => {
                    let event_for_count = event.clone();
                    if settled {
                        let result = match live.as_ref() {
                            Some((live, _)) => async {
                                live.repair_marker_for_settled_live_raw(&event, &job)
                                    .await?;
                                store::link_live_domain_transform(
                                    executor,
                                    event,
                                    job,
                                    scope.to_owned(),
                                )
                                .await
                            }
                            .await,
                            None => {
                                store::link_live_domain_transform(
                                    executor,
                                    event,
                                    job,
                                    scope.to_owned(),
                                )
                                .await
                            }
                        };
                        match result {
                            Ok(()) => {
                                transformed += 1;
                                schedule_import_scope_counts(
                                    app,
                                    executor,
                                    &event_for_count,
                                )
                                .await;
                            }
                            Err(error) => {
                                deferred += 1;
                                log_raw_sample(
                                    &event_for_count,
                                    &deferred_reason(&error),
                                    Some(&error),
                                );
                                *deferred_reasons
                                    .entry(deferred_reason(&error))
                                    .or_insert(0usize) += 1;
                            }
                        }
                    } else {
                        deferred += 1;
                        *deferred_reasons
                            .entry("legacy_signal_replay_unavailable".to_string())
                            .or_insert(0usize) += 1;
                    }
                    continue;
                }
            };
            let kind = match source.kind.as_str() {
                "message" => "message",
                "status" => "status",
                "call_log" => "call_log",
                _ => "other",
            };
            *source_kinds.entry(kind).or_insert(0usize) += 1;
            let cached_page = page_cache
                .iter()
                .position(|page| page.record == source.proof.record);
            let mut uncached_page = None;
            if let Some(index) = cached_page {
                if let Some(page) = page_cache.remove(index) {
                    page_cache.push_back(page);
                    page_cache_hits += 1;
                }
            } else {
                let page_started = std::time::Instant::now();
                page_open_count += 1;
                match Page::open_profiled(executor, &source).await {
                    Ok((opened, metrics)) => {
                        page_verify_ms += metrics.verify_ms;
                        page_file_load_ms += metrics.file_load_ms;
                        page_extract_ms += metrics.extract_ms;
                        page_bytes = page_bytes.saturating_add(metrics.bytes);
                        let retained_bytes = opened.retained_bytes();
                        if retained_bytes <= TRANSFORM_PAGE_CACHE_MAX_BYTES {
                            while page_cache_bytes.saturating_add(retained_bytes)
                                > TRANSFORM_PAGE_CACHE_MAX_BYTES
                            {
                                let Some(evicted) = page_cache.pop_front() else {
                                    break;
                                };
                                page_cache_bytes =
                                    page_cache_bytes.saturating_sub(evicted.retained_bytes());
                                page_cache_evictions += 1;
                            }
                            page_cache_bytes += retained_bytes;
                            page_cache.push_back(opened);
                        } else {
                            uncached_page = Some(opened);
                        }
                    }
                    Err(error) => {
                        let elapsed = page_started.elapsed();
                        page_open_ms += elapsed.as_millis();
                        if elapsed >= Duration::from_secs(1) {
                            crate::diagnostics::log_backend(
                                "warn",
                                &format!(
                                    "[whatsapp] RAW transform page open result=failed elapsed_ms={}",
                                    elapsed.as_millis()
                                ),
                            );
                        }
                        source_failures += 1;
                        *source_reasons
                            .entry(source_failure_reason(&error))
                            .or_insert(0usize) += 1;
                        continue;
                    }
                }
                let elapsed = page_started.elapsed();
                page_open_ms += elapsed.as_millis();
                if elapsed >= Duration::from_secs(1) {
                    crate::diagnostics::log_backend(
                        "warn",
                        &format!(
                            "[whatsapp] RAW transform page open result=ok elapsed_ms={}",
                            elapsed.as_millis()
                        ),
                    );
                }
            }
            let action_started = std::time::Instant::now();
            let page = uncached_page.as_ref().or_else(|| page_cache.back());
            let action = page.and_then(|page| page.action(&source, account));
            let Some(action) = action.filter(&supported) else {
                let reason = page
                    .map(|page| page.action_rejection_reason(&source))
                    .unwrap_or("page_cache_invariant");
                log_raw_sample(&source.event, reason, None);
                *unsupported_reasons.entry(reason).or_insert(0usize) += 1;
                action_ms += action_started.elapsed().as_millis();
                unsupported += 1;
                continue;
            };
            action_ms += action_started.elapsed().as_millis();
            recognized += 1;
            let event_for_count = source.event.clone();
            let event_for_diagnostic = source.event.clone();
            let protocol_diagnostic = match &action {
                Action::Protocol(effect) => Some((
                    effect.protocol.r#type.map(|kind| format!("{kind:?}")),
                    effect.protocol.key.as_option().is_some(),
                )),
                _ => None,
            };
            let persist_started = std::time::Instant::now();
            let outcome = match action {
                Action::Message(message, reactions, poll_votes) => {
                    if phone_index.is_none() {
                        phone_index = Some(store::history_transform_phone_index(executor).await?);
                    }
                    // History envelopes can carry the duration outside ContextInfo.
                    // Preserve only the reported value; never infer a deadline.
                    let ephemeral_duration = if message.payload_type == "ephemeralMessage" {
                        page.and_then(|page| page.message_at(&source, account))
                            .and_then(|(info, _)| {
                                let context_expiration = info
                                    .message
                                    .as_option()
                                    .and_then(|source| {
                                        store::supported_message_context(source).ok().flatten()
                                    })
                                    .and_then(|context| context.expiration);
                                context_expiration
                                    .is_none()
                                    .then_some(info.ephemeral_duration)
                                    .flatten()
                            })
                            .filter(|seconds| *seconds > 0)
                    } else {
                        None
                    };
                    store::persist_history_transform_message(
                        executor,
                        source,
                        message,
                        reactions,
                        poll_votes,
                        ephemeral_duration,
                        phone_index.clone().unwrap_or_default(),
                    )
                    .await
                }
                Action::Reaction(event, target) => {
                    store::persist_history_transform_reaction(executor, source, event, target).await
                }
                Action::CallRecord(call) => {
                    store::persist_history_call_record(executor, source, call).await
                }
                Action::Call(observation) => {
                    store::persist_history_transform_call(executor, source, observation).await
                }
                Action::Status(status) => {
                    store::persist_history_transform_status(executor, source, status).await
                }
                Action::Protocol(effect) => {
                    store::persist_history_protocol_effect(executor, source, effect).await
                }
                Action::EncryptedEventResponse(input) => match live {
                    Some(live) => match live.decrypt_event_response(input).await {
                        Ok((target, response)) => {
                            store::persist_history_event_response(
                                executor, source, target, response,
                            )
                            .await
                        }
                        Err(error) => Err(error),
                    },
                    None => Err("RAW encrypted event response requires a connected account".into()),
                },
                Action::EncryptedVote(vote) => match live {
                    Some(live) => match live.decrypt_poll_vote(vote).await {
                        Ok((target, vote)) => {
                            store::persist_history_poll_vote(executor, source, target, vote).await
                        }
                        Err(error) => Err(error),
                    },
                    None => Err("RAW encrypted poll requires a connected account".into()),
                },
                Action::SkipOperational => store::skip_history_transform(executor, source).await,
            };
            persistence_ms += persist_started.elapsed().as_millis();
            match outcome {
                Ok(()) => {
                    transformed += 1;
                    let counter_started = std::time::Instant::now();
                    schedule_import_scope_counts(app, executor, &event_for_count).await;
                    counter_schedule_ms += counter_started.elapsed().as_millis();
                    counter_schedule_calls += 1;
                }
                Err(error) => {
                    log_raw_sample(
                        &event_for_diagnostic,
                        &deferred_reason(&error),
                        Some(&error),
                    );
                    if is_missing_control_target(&error)
                        && RAW_PROTOCOL_FAILURE_LOG_BUDGET
                            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                                if left > 0 {
                                    Some(left - 1)
                                } else {
                                    None
                                }
                            })
                            .is_ok()
                    {
                        let (protocol_type, key_present) =
                            protocol_diagnostic.clone().unwrap_or((None, false));
                        crate::diagnostics::log_backend(
                            "warn",
                            &format!(
                                "[whatsapp] RAW control target missing event={event_for_diagnostic} protocol_type={protocol_type:?} protocol_key_present={key_present}"
                            ),
                        );
                    }
                    deferred += 1;
                    *deferred_reasons
                        .entry(deferred_reason(&error))
                        .or_insert(0usize) += 1;
                }
            }
        }
        if live.is_some() && std::time::Instant::now() >= next_report {
            crate::diagnostics::log_backend(
                "info",
                &format!(
                    "[whatsapp] RAW transformation progress recognized={recognized} committed={transformed} deferred={deferred} unsupported={unsupported} source_failures={source_failures} scanned={sources_scanned} source_kinds={source_kinds:?} unsupported_reasons={unsupported_reasons:?} page_records={source_page_records} page_opens={page_open_count} page_cache_hits={page_cache_hits} page_cache_evictions={page_cache_evictions} page_cache_bytes={page_cache_bytes} page_bytes={page_bytes} scan_wall_ms={} candidate_scan_ms={candidate_scan_ms} page_open_ms={page_open_ms} page_verify_ms={page_verify_ms} page_file_load_ms={page_file_load_ms} page_extract_ms={page_extract_ms} action_ms={action_ms} persistence_ms={persistence_ms} counter_schedule_calls={counter_schedule_calls} counter_schedule_ms={counter_schedule_ms} deferred_reasons={deferred_reasons:?} source_failure_reasons={source_reasons:?}",
                    scan_started.elapsed().as_millis(),
                ),
            );
            next_report = std::time::Instant::now() + IDLE_MAX;
        }
        raw_scan_done = next.is_none();
        if raw_scan_done {
            break;
        }
        cursor = next;
        tokio::task::yield_now().await;
    }
    if transformed > 0 || deferred > 0 {
        crate::diagnostics::log_backend(
            "info",
            &format!(
                "[whatsapp] RAW transformation pass committed={transformed} deferred={deferred}",
            ),
        );
    }
    Ok(transformed > 0)
}

async fn schedule_import_scope_counts(
    app: Option<&tauri::AppHandle>,
    executor: &DbExecutor,
    event_iri: &str,
) {
    let Some(app) = app else { return };
    let jobs = match crate::commands::formula_worker::create_instance_recalc_jobs(
        executor,
        event_iri,
        "foundation:transformedInto",
    )
    .await
    {
        Ok(jobs) => jobs,
        Err(_) => {
            crate::diagnostics::log_backend(
                "warn",
                "[whatsapp] RAW transformation committed; calculated import counters could not be scheduled",
            );
            return;
        }
    };
    let Some(worker) = app.try_state::<crate::commands::formula_worker::FormulaWorker>() else {
        crate::diagnostics::log_backend(
            "warn",
            "[whatsapp] RAW transformation committed; formula worker unavailable for import counters",
        );
        return;
    };
    let mut enqueued = 0usize;
    for job in jobs {
        if worker.enqueue(job, vec![], vec![]).is_ok() {
            enqueued += 1;
        }
    }
    if enqueued > 0 {
        crate::diagnostics::log_backend(
            "info",
            &format!(
                "[whatsapp] RAW transformation scheduled calculated import counters jobs={enqueued}"
            ),
        );
    }
}

#[cfg(test)]
mod temporary_preview_tests {
    use super::*;
    use wa::message::FutureProofMessage;
    use whatsapp_rust::waproto::protobuf::MessageField;

    #[test]
    fn extended_text_is_transformable_with_optional_quoted_type_context() {
        // ContextInfo.quotedType is field 71 in the current WhatsApp wire
        // schema. It is an optional quote hint, not an unknown message body.
        let context = wa::ContextInfo::decode_from_slice(&[
            0x0a, 0x02, b'i', b'd', // stanzaId = "id"
            0xb8, 0x04, 0x01, // quotedType = AUTO
        ])
        .expect("quoted type context decodes");
        let message = wa::Message {
            extended_text_message: MessageField::some(wa::message::ExtendedTextMessage {
                text: Some("body".into()),
                context_info: MessageField::some(context),
                ..Default::default()
            }),
            ..Default::default()
        };

        assert_eq!(
            extended_text(&message).and_then(|text| text.text.as_deref()),
            Some("body")
        );
    }

    #[test]
    fn user_receipt_metadata_does_not_reject_real_message_or_create_empty_message() {
        let chat = "15557654321@s.whatsapp.net";
        let mut info = wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some(chat.into()),
                id: Some("receipt-with-content".into()),
                from_me: Some(false),
                ..Default::default()
            }),
            message_timestamp: Some(1_000),
            user_receipt: vec![wa::UserReceipt {
                user_jid: "15550000000@s.whatsapp.net".into(),
                ..Default::default()
            }],
            message: MessageField::some(wa::Message {
                conversation: Some("mensagem real".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let classified = classify(&info, chat, "raw-record", "/2:1/1:1", "15557654321");
        assert!(matches!(
            classified,
            Some(Action::Message(IncomingWhatsAppMessage { ref content, .. }, _, _))
                if content == "mensagem real"
        ));

        info.message = MessageField::none();
        assert!(classify(&info, chat, "raw-record", "/2:1/1:1", "15557654321").is_none());
    }

    #[test]
    fn understood_chat_mode_context_keeps_text_and_does_not_invent_expiry() {
        let chat = "15557654321@s.whatsapp.net";
        let info = wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some(chat.into()),
                id: Some("mode-context-text".into()),
                from_me: Some(false),
                ..Default::default()
            }),
            message_timestamp: Some(1_000),
            message: MessageField::some(wa::Message {
                extended_text_message: MessageField::some(wa::message::ExtendedTextMessage {
                    text: Some("mensagem de texto".into()),
                    context_info: MessageField::some(wa::ContextInfo {
                        disappearing_mode: MessageField::some(wa::DisappearingMode {
                            initiator: Some(wa::disappearing_mode::Initiator::CHANGED_IN_CHAT),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let message = info.message.as_option().unwrap();
        assert_eq!(
            extended_text(message).and_then(|value| value.text.as_deref()),
            Some("mensagem de texto")
        );
        assert_eq!(
            super::super::live_transform::protected_temporary_kind(message),
            None,
            "chat setting metadata alone is not message expiry"
        );
        assert!(matches!(
            classify(&info, chat, "raw-record", "/2:1/2:1", "15557654321"),
            Some(Action::Message(IncomingWhatsAppMessage { ref content, .. }, _, _))
                if content == "mensagem de texto"
        ));
    }

    #[test]
    fn temporary_text_requires_original_deadline_and_excludes_view_once() {
        let chat = "15557654321@s.whatsapp.net";
        let text = wa::Message {
            conversation: Some("Texto transitório".into()),
            ..Default::default()
        };
        let wrapped = MessageField::some(FutureProofMessage {
            message: MessageField::some(text),
            ..Default::default()
        });
        let mut info = wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some(chat.into()),
                id: Some("temporary-fixture".into()),
                from_me: Some(false),
                ..Default::default()
            }),
            message_timestamp: Some(1_000),
            ephemeral_start_timestamp: Some(1_000),
            ephemeral_duration: Some(60),
            ephemeral_expiration_timestamp: Some(1_060),
            message: MessageField::some(wa::Message {
                ephemeral_message: wrapped.clone(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(temporary_history_preview(&info, chat, 1_059).is_some());
        assert!(temporary_history_preview(&info, chat, 1_060).is_none());
        assert!(temporary_history_preview(&info, "15550000000@s.whatsapp.net", 1_059).is_none());
        info.ephemeral_expiration_timestamp = Some(1_061);
        assert!(temporary_history_preview(&info, chat, 1_059).is_none());
        info.ephemeral_expiration_timestamp = Some(1_060);
        info.message = MessageField::some(wa::Message {
            view_once_message: wrapped,
            ..Default::default()
        });
        assert!(temporary_history_preview(&info, chat, 1_059).is_none());
    }

    #[test]
    fn temporary_history_classification_retains_readable_text_but_not_view_once() {
        let chat = "15557654321@s.whatsapp.net";
        let text = wa::Message {
            conversation: Some("Texto sintético".into()),
            ..Default::default()
        };
        let wrap = |message| {
            MessageField::some(FutureProofMessage {
                message: MessageField::some(message),
                ..Default::default()
            })
        };
        let mut info = wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some(chat.into()),
                id: Some("temporary-fixture".into()),
                from_me: Some(false),
                ..Default::default()
            }),
            message_timestamp: Some(1_000),
            ephemeral_start_timestamp: Some(1_000),
            ephemeral_duration: Some(60),
            ephemeral_expiration_timestamp: Some(1_060),
            message: MessageField::some(wa::Message {
                ephemeral_message: wrap(text.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let Some(Action::Message(message, _, _)) =
            classify(&info, chat, "raw-record", "/2:1/2:1", "15557654321")
        else {
            panic!("temporary message should be classified");
        };
        assert_eq!(message.payload_type, "ephemeralMessage");
        assert_eq!(message.extraction_status, "available");
        assert_eq!(message.content, "Texto sintético");
        // Expiry controls the transient preview, not the retained text.
        let Some(Action::Message(expired, _, _)) =
            classify(&info, chat, "raw-record", "/2:1/2:1", "15557654321")
        else {
            panic!("expired message should remain classified");
        };
        assert_eq!(expired.content, "Texto sintético");
        assert!(temporary_history_preview(&info, chat, 2_000).is_none());
        assert!(temporary_history_preview(&info, chat, 1_059).is_some());
        assert!(temporary_history_preview(&info, chat, 1_060).is_none());

        info.message = MessageField::some(wa::Message {
            view_once_message: wrap(text),
            ..Default::default()
        });
        let Some(Action::Message(message, _, _)) =
            classify(&info, chat, "raw-record", "/2:1/2:1", "15557654321")
        else {
            panic!("view-once message should be classified");
        };
        assert_eq!(message.payload_type, "viewOnceMessage");
        assert_eq!(message.extraction_status, "restricted");
        assert!(message.content.is_empty());
        assert!(temporary_history_preview(&info, chat, 1_059).is_none());

        info.message = MessageField::some(wa::Message {
            ephemeral_message: wrap(wa::Message {
                view_once_message: wrap(wa::Message {
                    conversation: Some("Não exibir".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        });
        let Some(Action::Message(message, _, _)) =
            classify(&info, chat, "raw-record", "/2:1/2:1", "15557654321")
        else {
            panic!("nested view-once message should be classified");
        };
        assert_eq!(message.payload_type, "viewOnceMessage");
        assert!(message.content.is_empty());
        assert_eq!(message.extraction_status, "restricted");
        assert!(temporary_history_preview(&info, chat, 1_059).is_none());
        let mut live = message;
        live.content = "Não exibir".into();
        super::super::live_transform::apply_temporary_message(
            &mut live,
            info.message.as_option().unwrap(),
            "viewOnceMessage",
        );
        assert!(live.content.is_empty());
        assert_eq!(live.extraction_status, "restricted");

        info.message = MessageField::some(wa::Message {
            conversation: Some("Texto comum".into()),
            ..Default::default()
        });
        let Some(Action::Message(message, _, _)) =
            classify(&info, chat, "raw-record", "/2:1/2:1", "15557654321")
        else {
            panic!("ordinary message should be classified");
        };
        assert_eq!(message.content, "Texto comum");
        assert_eq!(message.extraction_status, "available");

        info.message = MessageField::some(wa::Message {
            protocol_message: MessageField::some(wa::message::ProtocolMessage {
                r#type: Some(wa::message::protocol_message::Type::EPHEMERAL_SETTING),
                ephemeral_expiration: Some(60),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(!matches!(
            classify(&info, chat, "raw-record", "/2:1/2:1", "15557654321"),
            Some(Action::Message(..))
        ));
    }
}


#[cfg(test)]
mod live_wake_service_tests {
    use super::*;
    use crate::whatsapp_store::OntologyWhatsAppBackend;

    #[test]
    fn wakes_during_a_scan_schedule_one_followup_without_resetting_cursor() {
        let mut schedule = NewestCaptureSchedule::default();
        schedule.observe_wake(true);
        let scan = schedule.step(Some(12), true).unwrap() as *mut CaptureScan;
        schedule.observe_wake(true);
        schedule.observe_wake(true);
        assert_eq!(
            schedule.step(Some(12), true).unwrap() as *mut CaptureScan,
            scan
        );
        schedule.step(None, true).unwrap().finish_for_test();
        assert!(schedule.step(Some(12), false).is_none());
        assert!(schedule.pending);
        assert!(schedule.step(Some(12), true).is_some());
        schedule.step(None, true).unwrap().finish_for_test();
        assert!(schedule.current_done());
        assert!(!schedule.pending);
    }

    #[tokio::test]
    async fn worker_promotion_interleaves_large_backlog_and_coalesces_wakes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.sqlite");
        let executor = DbExecutor::new(foundation_core::eavto::initialize_db(&path).unwrap(), path);
        let backend = OntologyWhatsAppBackend::with_secret_policy(
            executor.clone(),
            whatsapp_rust::cache_config::MsgSecretPolicy::Managed,
        );
        async fn seed(executor: &DbExecutor, range: std::ops::Range<usize>) {
            executor
                .write(move |conn| {
                    let mut triples = Vec::new();
                    for i in range {
                        let subject = format!("test:capture-{i:04}");
                        let lit = |value: &str| crate::owl::Object::Literal {
                            value: value.into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        };
                        for (predicate, value) in [
                            (
                                "foundation:whatsappRawStanzaScope",
                                crate::owl::Object::Iri("test:scope".into()),
                            ),
                            ("foundation:inboundStanzaVersion", lit("1")),
                            ("foundation:inboundStanzaState", lit("pending")),
                            (
                                "foundation:whatsappLastAuthenticatedNetworkReceiptAt",
                                crate::owl::Object::DateTime(if i >= 160 {
                                    "2025-12-31T23:59:59+00:00".into()
                                } else {
                                    format!(
                                        "2026-01-01T{:02}:{:02}:{:02}+00:00",
                                        i / 3600,
                                        i / 60 % 60,
                                        i % 60
                                    )
                                }),
                            ),
                        ] {
                            triples.push(crate::owl::Triple::new(&subject, predicate, value));
                        }
                    }
                    crate::eavto::store::assert_triples(conn, &triples, "fixture")
                        .map(|_| String::new())
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap();
        }
        seed(&executor, 0..160).await;
        let mut full = CaptureScan::default();
        full.seed_recent_head(&backend, "test:scope").await.unwrap();
        let baseline_tx = full.recent_head().unwrap();
        let mut attempted = Vec::new();
        // Start the actual full scan before the burst, as the worker does.
        full.promote_next(&backend, "test:scope", |id| {
            attempted.push(id);
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
        seed(&executor, 160..225).await;
        let wake = tokio::sync::Notify::new();
        wake.notify_one();
        let mut newest = NewestCaptureSchedule::default();
        let recent_ids = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut full_ids = Vec::new();
        for _ in 0..240 {
            // Continuous wakes must not reset either cursor or prevent full progress.
            wake.notify_one();
            newest.observe_wake(consume_ready_wake(&wake).await);
            if newest.scan.as_ref().is_some_and(|scan| scan.done) {
                full.advance_recent_head(newest.scan.as_ref().and_then(|scan| scan.recent_head()));
            }
            let floor = full.recent_head();
            if let Some(scan) = newest.step(floor, !full.done) {
                scan.promote_next(&backend, "test:scope", {
                    let recent_ids = recent_ids.clone();
                    let executor = executor.clone();
                    move |id| {
                        let recent_ids = recent_ids.clone();
                        let executor = executor.clone();
                        async move {
                            recent_ids.lock().unwrap().push(id.clone());
                            if id == "test:capture-0200" {
                                return Err("synthetic retry".into());
                            }
                            executor
                                .write(move |conn| {
                                    let state = crate::eavto::query::get_by_entity_predicate(
                                        conn,
                                        &id,
                                        "foundation:inboundStanzaState",
                                    )
                                    .map_err(|error| error.to_string())?;
                                    crate::eavto::store::retract_triples(
                                        conn,
                                        &state.triples,
                                        "fixture",
                                    )
                                    .map_err(|error| error.to_string())?;
                                    let processed = crate::owl::Triple::new(
                                        &id,
                                        "foundation:inboundStanzaState",
                                        crate::owl::Object::Literal {
                                            value: "processed".into(),
                                            datatype: Some("xsd:string".into()),
                                            language: None,
                                        },
                                    );
                                    crate::eavto::store::assert_triples(
                                        conn,
                                        &[processed],
                                        "fixture",
                                    )
                                    .map(|_| String::new())
                                    .map_err(|error| error.to_string())
                                })
                                .await
                                .map(|_| ())
                        }
                    }
                })
                .await
                .unwrap();
            }
            full.promote_next(&backend, "test:scope", |id| {
                full_ids.push(id);
                std::future::ready(Ok(()))
            })
            .await
            .unwrap();
        }
        let recent_ids = recent_ids.lock().unwrap();
        assert!(recent_ids.contains(&"test:capture-0160".into()));
        assert!(recent_ids.contains(&"test:capture-0224".into()));
        assert!(recent_ids.contains(&"test:capture-0200".into()));
        assert_eq!(
            recent_ids.iter().collect::<HashSet<_>>().len(),
            recent_ids.len()
        );
        assert!(full_ids.len() >= 65);
        assert_eq!(full_ids[0], "test:capture-0001");
        assert_eq!(
            full_ids.iter().collect::<HashSet<_>>().len(),
            full_ids.len()
        );
        assert!(full_ids.iter().all(|id| id.as_str() < "test:capture-0160"));
        assert!(recent_ids
            .iter()
            .all(|id| id.as_str() >= "test:capture-0160"));
        assert!(full.done);
        assert!(newest.current_done());
        assert!(newest.pending);
        assert!(newest.step(full.recent_head(), false).is_none());
        let successful_state = executor
            .read(|conn| {
                crate::owl::get_literal_property(
                    conn,
                    "test:capture-0160",
                    "foundation:inboundStanzaState",
                )
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(successful_state.as_deref(), Some("processed"));
        let retryable = backend
            .live_raw_capture_delta_page("test:scope".into(), baseline_tx, None)
            .await
            .unwrap()
            .0;
        assert_eq!(retryable, vec!["test:capture-0200".to_string()]);

        // A single batch with thousands of tied, clock-regressed timestamps
        // remains discoverable by transaction cursor, independent of date order.
        let tx_floor = backend.live_raw_capture_snapshot_tx().await.unwrap();
        seed(&executor, 1_000..2_100).await;
        let (large_delta, _, _, has_more) = backend
            .live_raw_capture_delta_page("test:scope".into(), tx_floor, None)
            .await
            .unwrap();
        assert_eq!(large_delta.len(), 1_100);
        assert!(!has_more);
        assert!(large_delta.contains(&"test:capture-2099".into()));
        assert_eq!(
            large_delta.iter().collect::<HashSet<_>>().len(),
            large_delta.len()
        );
    }
}

#[cfg(test)]
mod live_scan_count_tests {
    use super::LiveScanCounts;

    #[test]
    fn counts_repeated_events_without_logging_identifiers() {
        let mut counts = LiveScanCounts::default();
        for event in ["a", "a", "b", "a"] {
            counts.record(event);
        }
        assert_eq!(counts.attempts, 4);
        assert_eq!(counts.seen.len(), 2);
        assert!(!counts.saturated);
        for n in 0..4096 {
            counts.record(&format!("event-{n}"));
        }
        assert_eq!(counts.seen.len(), 4096);
        assert!(counts.saturated);
    }
}

#[cfg(test)]
mod scheduling_wake_tests {
    use super::*;

    #[tokio::test]
    async fn wake_is_observed_at_page_boundary_without_waiting_for_full_scan() {
        let wake = tokio::sync::Notify::new();
        let full = CaptureScan::default();
        assert!(!consume_ready_wake(&wake).await);
        wake.notify_one();
        assert!(consume_ready_wake(&wake).await);
        let newest = CaptureScan::newest_pass();
        assert!(!newest.done);
        assert!(!full.done);
        assert!(!consume_ready_wake(&wake).await);
    }
}

#[cfg(test)]
mod live_wake_service_tests {
    use super::*;

    #[tokio::test]
    async fn wake_runs_newest_pass_before_full_scan_finishes() {
        let wake = tokio::sync::Notify::new();
        let full = CaptureScan::default();
        wake.notify_one();
        let ran = std::sync::atomic::AtomicBool::new(false);
        let ran_ref = &ran;
        let progress = service_live_wake(&wake, |mut scan| async move {
            assert!(!scan.begin_pass(false));
            ran_ref.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(true)
        })
        .await
        .unwrap();
        assert!(progress && ran.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!full.done);
        assert!(!service_live_wake(&wake, |_| async { panic!("no wake") })
            .await
            .unwrap());
    }
}
