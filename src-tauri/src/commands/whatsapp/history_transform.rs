use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use whatsapp_rust::waproto::{buffa::Message as _, whatsapp as wa};
use whatsapp_rust::wacore::proto_helpers::MessageExt;

use crate::owl::DbExecutor;
use crate::whatsapp_store::{
    self as store, EncryptedRawPollVote, HistoryEventData, HistoryEventObservation, HistoryReactionTarget,
    HistoryTransformSource, IncomingWhatsAppMessage, IncomingWhatsAppStatus, PendingWhatsAppTransform, RawPollVote, RawProtocolEffect,
};
use crate::whatsapp_wire_validator::{extract_history_occurrences, HistoryOccurrences, Limits};

use super::live_transform::{CaptureScan, LiveTransform};
use super::{history_event_key, history_raw_occurrence_identity, protocol_message_payload_type};

const WIRE_LIMITS: Limits = Limits {
    max_bytes: 64 * 1024 * 1024,
    max_depth: 64,
    max_fields: 1_000_000,
};
const IDLE_MIN: Duration = Duration::from_secs(5);
const IDLE_MAX: Duration = Duration::from_secs(60);

pub(super) fn spawn(
    executor: DbExecutor,
    backend: Arc<store::OntologyWhatsAppBackend>,
    client: Arc<whatsapp_rust::Client>,
    mut finished: tokio::sync::watch::Receiver<bool>,
    running: Arc<AtomicBool>,
    wake: Arc<tokio::sync::Notify>,
) {
    tauri::async_runtime::spawn(async move {
        while !*finished.borrow() {
            if client.is_connected() {
                if let Some(account) = client.pn().and_then(super::normalized_phone_from_pn_jid) {
                    if running
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        let _guard = super::HistoryNotificationWorkerGuard(running.clone());
                        if let Ok(scope) =
                            store::ensure_whatsapp_import_scope(&executor, &account).await
                        {
                            let live = LiveTransform {
                                executor: &executor,
                                backend: &backend,
                                client: &client,
                                account: &account,
                                scope: &scope,
                            };
                            run(live, finished, &wake).await;
                            break;
                        }
                    }
                }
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

fn deferred_reason(error: &str) -> &'static str {
    match error {
        "RAW reaction target is missing or ambiguous"
        | "Ambiguous RAW reaction target"
        | "RAW reaction target is missing" => "reaction_target",
        "Existing RAW message type conflict" => "domain_type_conflict",
        "Existing RAW message timestamp conflict" => "domain_timestamp_conflict",
        "Existing RAW message key conflict" => "domain_key_conflict",
        "Existing RAW message conversation conflict" => "domain_conversation_conflict",
        "Existing RAW message sender conflict" => "domain_sender_conflict",
        "Live RAW message identity conflict"
        | "Live RAW text identity conflict" => "domain_identity_conflict",
        "Live RAW has no unique verified message" => "live_domain_unverified",
        "RAW message reference target pending" => "reference_target_pending",
        "Live RAW message already being processed" => "live_lease_busy",
        "WhatsApp account changed" => "account_changed",
        _ => "verification_or_write",
    }
}

impl Page {
    async fn open(executor: &DbExecutor, source: &HistoryTransformSource) -> Result<Self, String> {
        store::verify_history_transform_page(executor, source.clone()).await?;
        let (bytes, lease, file) = store::load_history_provenance_block(&source.proof).await?;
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
        Ok(Self {
            record: source.proof.record.clone(),
            occurrences,
            paths,
            _lease: lease,
            _file: file,
        })
    }

    fn bytes_at(&self, path: &str) -> Option<&[u8]> {
        self.occurrences.payload(*self.paths.get(path)?)
    }

    fn message_at(&self, source: &HistoryTransformSource, account: &str) -> Option<(wa::WebMessageInfo, &str)> {
        if !source.path.starts_with("/2:") { return None; }
        let payload = self.bytes_at(&source.path)?;
        let (conversation_path, _) = source.path[1..].split_once('/')?;
        let conversation_locator = format!("/{conversation_path}/1:1");
        let chat = std::str::from_utf8(self.bytes_at(&conversation_locator)?).ok()?;
        let info = wa::WebMessageInfo::decode_from_slice(payload).ok()?;
        let identity = history_raw_occurrence_identity(account, "message", info.key.as_option(),
            payload, &source.proof.digest, &source.path);
        let event = store::stable_iri("WhatsAppRawEvent", &format!("{}\0{identity}", crate::core_ontology::whatsapp::SESSION_IRI));
        if source.event != event || source.identity.as_deref() != Some(identity.as_str()) {
            return None;
        }
        Some((info, chat))
    }

    fn action(&self, source: &HistoryTransformSource, account: &str) -> Option<Action> {
        let payload = self.bytes_at(&source.path)?;
        if source.path.starts_with("/13:") {
            let identity = call_occurrence_identity(&source.scope, &source.proof.digest, &source.path, payload);
            let event = store::stable_iri("WhatsAppRawEvent", &format!("{}\0{identity}", crate::core_ontology::whatsapp::SESSION_IRI));
            if source.event != event || source.identity.as_deref() != Some(identity.as_str()) {
                return None;
            }
            let call = wa::CallLogRecord::decode_from_slice(payload).ok()?;
            return (call.encode_to_vec() == payload).then_some(Action::CallRecord(call));
        }
        let status_location = source.path.starts_with("/3:");
        let conversation = if status_location {
            "status@broadcast"
        } else {
            let (conversation_path, _) = source.path[1..].split_once('/')?;
            let conversation_locator = format!("/{conversation_path}/1:1");
            std::str::from_utf8(self.bytes_at(&conversation_locator)?).ok()?
        };
        let info = wa::WebMessageInfo::decode_from_slice(payload).ok()?;
        let identity = history_raw_occurrence_identity(
            account,
            if status_location { "status" } else { "message" },
            info.key.as_option(),
            payload,
            &source.proof.digest,
            &source.path,
        );
        let source_iri = store::stable_iri(
            "WhatsAppRawEvent",
            &format!(
                "{}\0{identity}",
                crate::core_ontology::whatsapp::SESSION_IRI
            ),
        );
        if source.event != source_iri
            || source
                .identity
                .as_deref()
                .is_some_and(|value| value != identity)
        {
            return None;
        }
        classify(&info, conversation, source, account)
    }
}

enum Action {
    Message(IncomingWhatsAppMessage, Vec<HistoryEventObservation>, Vec<RawPollVote>),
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

pub(super) fn extended_text(
    message: &wa::Message,
) -> Option<&wa::message::ExtendedTextMessage> {
    let text = message.extended_text_message.as_option()?;
    let recognized = wa::message::ExtendedTextMessage {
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
    };
    (recognized.encode_to_vec() == text.encode_to_vec()
        && store::supported_message_context(message).is_ok())
        .then_some(text)
}

fn classify(
    info: &wa::WebMessageInfo,
    chat: &str,
    source: &HistoryTransformSource,
    account: &str,
) -> Option<Action> {
    if chat == "status@broadcast" {
        return classify_status(info, account).map(Action::Status);
    }
    let group = chat.ends_with("@g.us") && chat.parse::<whatsapp_rust::Jid>().is_ok();
    if !group && !user_jid(chat) {
        return None;
    }
    // Receipts have a separate acceptance criterion. Preserve the complete
    // occurrence so it can be interpreted once those outputs are supported.
    if !info.user_receipt.is_empty() {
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
                target, responder: responder.into(), from_me, id: id.into(), encrypted: update.clone(),
            })
        });
    }
    if let Some(update) = super::live_transform::supported_encrypted_vote(message) {
        let (voter, from_me) = sender_identity(info, key, chat, group)?;
        let id = key.id.as_deref().filter(|id| usable_key(id))?;
        let target = reaction_target(update.poll_creation_message_key.as_option()?, chat)?;
        let encrypted = update.vote.as_option()?.clone();
        return (info.reactions.is_empty() && info.poll_updates.is_empty()).then(|| Action::EncryptedVote(EncryptedRawPollVote {
            target, voter: voter.into(), from_me, id: id.into(), sent_at_ms: update.sender_timestamp_ms,
            encrypted,
        }));
    }
    if let Some(protocol) = super::live_transform::supported_protocol(message) {
        let (actor, from_me) = sender_identity(info, key, chat, group)?;
        return info.reactions.is_empty().then(|| Action::Protocol(RawProtocolEffect {
            protocol: protocol.clone(), chat: chat.into(), actor: actor.into(), from_me,
        }));
    }
    let mut recognized = wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    };
    if let Some(call) = super::live_transform::supported_call_log(message) {
        let (sender, from_me) = sender_identity(info, key, chat, group)?;
        let id = key.id.as_deref().filter(|id| usable_key(id))?;
        return (info.reactions.is_empty() && info.poll_updates.is_empty()).then(|| Action::Call(HistoryEventObservation {
            raw_record: source.proof.record.clone(),
            occurrence_path: format!("{}/2:1/69:1", source.path),
            version: "v1".into(),
            envelope_key: Some(store::HistoryEventKey {
                id: Some(id.to_owned()), remote_jid: Some(chat.to_owned()),
                participant: Some(sender.to_owned()), from_me: Some(from_me),
            }),
            data: call,
        }));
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
            raw_record: source.proof.record.clone(),
            occurrence_path: format!("{}/2:1/46:1", source.path),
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
    let media = temporary.is_none().then(|| super::live_transform::supported_media(message)).flatten();
    let structured = super::live_transform::supported_structured_message(message);
    let structured_text = structured.map(|_| super::structured_message_text(message));
    let content = if let Some(kind) = temporary {
        recognized = message.clone();
        Some(("", kind))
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
        if (text.trim().is_empty() && media.is_none() && structured.is_none() && temporary.is_none())
            || recognized.encode_to_vec() != message.encode_to_vec() {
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
                    raw_record: source.proof.record.clone(),
                    occurrence_path: format!("{}/41:{}", source.path, index + 1),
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
        if !info.poll_updates.is_empty() && !payload_type.starts_with("pollCreationMessage") { return None; }
        let poll_votes = info.poll_updates.iter().map(|update| {
            let key = update.poll_update_message_key.as_option()?;
            if key.remote_jid.as_deref().is_some_and(|remote| remote != chat) { return None; }
            let id = key.id.as_deref().filter(|id| usable_key(id))?;
            let from_me = key.from_me?;
            let voter = match key.participant.as_deref() {
                Some(voter) if user_jid(voter) => voter,
                None if from_me => "self",
                None if !group => chat,
                _ => return None,
            };
            Some(RawPollVote { id: id.into(), voter: voter.into(), from_me,
                sent_at_ms: update.sender_timestamp_ms,
                options: update.vote.as_option()?.selected_options.clone() })
        }).collect::<Option<Vec<_>>>()?;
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
                extraction_status: if temporary.is_some() { "restricted" } else { "available" }.into(),
                raw_payload: (media_available || structured.is_some() || temporary.is_some() || store::album_association(message).ok().flatten().is_some() || message.extended_text_message.as_option()
                    .is_some_and(|text| text.context_info.is_set())).then(|| message.encode_to_vec()),
                timestamp_seconds,
                media_type,
                media,
                origin: "history",
            },
            reactions, poll_votes,
        ));
    }

    (info.reactions.is_empty() && is_operational_message(message))
        .then_some(Action::SkipOperational)
}

fn classify_status(info: &wa::WebMessageInfo, account: &str) -> Option<IncomingWhatsAppStatus> {
    let key = info.key.as_option()?;
    let message = info.message.as_option()?;
    if key.remote_jid.as_deref().is_some_and(|chat| chat != "status@broadcast")
        || !info.reactions.is_empty() || !info.user_receipt.is_empty()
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
    if !user_jid(&author) { return None; }
    let timestamp_seconds = i64::try_from(info.message_timestamp?).ok()?;
    chrono::DateTime::from_timestamp(timestamp_seconds, 0)?;
    let payload = super::live_transform::supported_media(message);
    let (payload_type, content, media) = match payload {
        Some((kind, contents)) if !matches!(kind, "audioStickerMessage" | "stickerMessage" | "lottieStickerMessage") => {
            (kind, contents.get_caption().unwrap_or_default(), super::media_source(contents))
        }
        None if super::live_transform::supports_text(&message.encode_to_vec(), message, false) => {
            let content = message.conversation.as_deref().or_else(|| {
                extended_text(message).and_then(|value| value.text.as_deref())
            })?;
            (if message.conversation.is_some() { "conversation" } else { "extendedTextMessage" }, content, None)
        }
        _ => return None,
    };
    Some(IncomingWhatsAppStatus {
        status_key: format!("{id}|{author}"),
        author_identity: author,
        author_name: info.push_name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned),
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
    let mut recognized = wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    };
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
    info: &wa::WebMessageInfo, chat: &str,
    now: i64,
) -> Option<(TemporaryWhatsAppPreview, HistoryReactionTarget)> {
    let wrapper = info.message.as_option()?;
    if super::live_transform::protected_temporary_kind(wrapper) != Some("ephemeralMessage") { return None; }
    let key = info.key.as_option()?;
    if key.remote_jid.as_deref() != Some(chat) { return None; }
    let (participant, from_me) = sender_identity(info, key, chat, chat.ends_with("@g.us"))?;
    let id = key.id.as_deref().filter(|id| usable_key(id))?;
    // The original envelope gives a time anchored to the same verified
    // second-resolution message timestamp and an explicit duration.
    let start = info.ephemeral_start_timestamp?;
    if start != info.message_timestamp? { return None; }
    let duration = u64::from(info.ephemeral_duration.filter(|duration| *duration > 0)?);
    let expiry = start.checked_add(duration)?;
    if info.ephemeral_expiration_timestamp.is_some_and(|explicit| explicit != expiry) { return None; }
    let expiry = i64::try_from(expiry).ok()?;
    if expiry <= now || i64::try_from(start).ok()? > now { return None; }
    let text = wrapper.get_base_message().text_content()?.trim();
    if text.is_empty() || text.len() > 16 * 1024 { return None; }
    Some((
        TemporaryWhatsAppPreview { text: text.to_owned(), expires_at_ms: expiry.checked_mul(1000)? },
        HistoryReactionTarget { conversation: chat.into(), message_id: id.into(), participant: participant.into(), from_me },
    ))
}

pub(crate) async fn read_temporary_history_preview(
    executor: &DbExecutor, message: String, scope: String, account: &str,
) -> Result<Option<TemporaryWhatsAppPreview>, String> {
    let Some(source) = store::protected_temporary_history_source(executor, message.clone(), scope).await? else {
        return Ok(None);
    };
    let page = Page::open(executor, &source).await?;
    let Some((info, chat)) = page.message_at(&source, account) else { return Ok(None); };
    let Some((preview, target)) = temporary_history_preview(&info, chat, chrono::Utc::now().timestamp()) else { return Ok(None); };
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
    executor: &DbExecutor, scope: &str, cursor: &mut Option<String>,
) -> Result<bool, String> {
    let (pages, next) = store::unindexed_history_call_pages(executor, scope.to_owned(), cursor.clone()).await?;
    let mut failed = false;
    for proof in pages {
        if index_history_calls(executor, scope, proof).await.is_err() {
            failed = true;
        }
        tokio::task::yield_now().await;
    }
    *cursor = next;
    if failed { return Err("One or more RAW call history pages remain pending".into()); }
    Ok(cursor.is_some())
}

async fn index_history_calls(executor: &DbExecutor, scope: &str, proof: store::HistoryRawProof) -> Result<(), String> {
    let (bytes, _lease, _file) = store::load_history_provenance_block(&proof).await?;
    let digest = proof.digest.clone();
    let indexed_scope = scope.to_owned();
    let occurrences = tokio::task::spawn_blocking(move || {
        let extracted = extract_history_occurrences(&bytes, bytes.len(), WIRE_LIMITS, &[&[13]], 100_000)
            .map_err(|_| "RAW call history wire invalid")?;
        if extracted.inconclusive() { return Err("RAW call history wire remains inconclusive"); }
        extracted.occurrences().iter().enumerate().map(|(index, entry)| {
            if entry.local_anomaly() || entry.ancestor_anomaly() { return Err("RAW call locator remains inconclusive"); }
            let path = entry.path().iter().map(|segment| format!("/{}:{}", segment.tag, segment.ordinal)).collect::<String>();
            let payload = extracted.payload(index).ok_or("RAW call payload missing")?;
            Ok((call_occurrence_identity(&indexed_scope, &digest, &path, payload), path))
        }).collect::<Result<Vec<_>, _>>()
    }).await.map_err(|_| "RAW call history indexing task failed")??;
    for (identity, path) in occurrences {
        store::persist_history_raw_occurrence(
            executor, proof.clone(), identity, path, "call_log".into(),
            true, store::RawHistoryHeader::default(), scope.to_owned(),
        ).await?;
    }
    store::mark_history_call_page_indexed(executor, scope.to_owned(), proof).await
}

async fn run(
    live: LiveTransform<'_>,
    mut finished: tokio::sync::watch::Receiver<bool>,
    wake: &tokio::sync::Notify,
) {
    let mut idle = IDLE_MIN;
    let mut capture_scan = CaptureScan::default();
    let mut call_page_cursor = None;
    while !*finished.borrow() {
        capture_scan.begin_pass();
        let result = tokio::select! {
            biased;
            _ = finished.changed() => break,
            result = async {
                let call_index = discover_history_calls(live.executor, live.scope, &mut call_page_cursor).await;
                if call_index.is_err() {
                    crate::diagnostics::log_backend("warn", "[whatsapp] RAW call discovery will retry");
                }
                let transformed = scan_supported(live.executor, live.account, live.scope, |_| true, Some((&live, &mut capture_scan))).await?;
                Ok::<_, String>(transformed || call_index.unwrap_or(false))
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
        tokio::select! {
            biased;
            _ = finished.changed() => break,
            _ = wake.notified() => { idle = IDLE_MIN; }
            _ = tokio::time::sleep(idle) => {}
        }
    }
}

#[cfg(test)]
pub(crate) async fn scan(
    executor: &DbExecutor,
    account: &str,
    scope: &str,
) -> Result<bool, String> {
    scan_supported(executor, account, scope, |_| true, None).await
}

// Compare a worker release with fewer recognizers to the current one using
// the same stored bytes, including the durable outcomes left in the store.
#[cfg(test)]
pub(crate) async fn scan_before_control_support(
    executor: &DbExecutor,
    account: &str,
    scope: &str,
) -> Result<bool, String> {
    scan_supported(
        executor,
        account,
        scope,
        |action| !matches!(action, Action::SkipOperational),
        None,
    )
    .await
}

async fn scan_supported(
    executor: &DbExecutor,
    account: &str,
    scope: &str,
    supported: impl Fn(&Action) -> bool,
    mut live: Option<(&LiveTransform<'_>, &mut CaptureScan)>,
) -> Result<bool, String> {
    let mut cursor = None;
    let mut page: Option<Page> = None;
    let mut phone_index = None;
    let mut transformed = 0usize;
    let mut deferred = 0usize;
    let mut unsupported = 0usize;
    let mut source_failures = 0usize;
    let mut source_reasons = BTreeMap::new();
    let mut deferred_reasons = BTreeMap::new();
    let mut next_report = std::time::Instant::now();
    let mut capture_progress = false;
    let mut raw_scan_done = false;
    loop {
        if let Some((live, capture_scan)) = &mut live {
            capture_progress |= live.promote_page(capture_scan).await?;
        }
        let (sources, next) = if raw_scan_done {
            (Vec::new(), None)
        } else {
            store::pending_history_transforms(executor, scope.to_owned(), cursor.take()).await?
        };
        for source in sources {
            let source = match source {
                PendingWhatsAppTransform::History(source) => source,
                PendingWhatsAppTransform::Live {
                    event,
                    job,
                    settled,
                } => {
                    let result = match (settled, live.as_ref()) {
                        (true, _) => {
                            store::link_live_domain_transform(executor, event, job, scope.to_owned())
                                .await
                        }
                        (false, Some((live, _))) => live.transform(event, job).await,
                        (false, None) => continue,
                    };
                    match result {
                        Ok(()) => transformed += 1,
                        Err(error) if error == "Live RAW output requires a different interpreter" => {
                            unsupported += 1;
                        }
                        Err(error) => {
                            deferred += 1;
                            *deferred_reasons.entry(deferred_reason(&error)).or_insert(0usize) += 1;
                        }
                    }
                    continue;
                }
            };
            if page
                .as_ref()
                .is_none_or(|page| page.record != source.proof.record)
            {
                match Page::open(executor, &source).await {
                    Ok(opened) => page = Some(opened),
                    Err(error) => {
                        source_failures += 1;
                        *source_reasons.entry(source_failure_reason(&error)).or_insert(0usize) += 1;
                        continue;
                    }
                }
            }
            let Some(action) = page
                .as_ref()
                .and_then(|page| page.action(&source, account))
                .filter(&supported)
            else {
                unsupported += 1;
                continue;
            };
            let outcome = match action {
                Action::Message(message, reactions, poll_votes) => {
                    if phone_index.is_none() {
                        phone_index = Some(store::history_transform_phone_index(executor).await?);
                    }
                    store::persist_history_transform_message(
                        executor,
                        source,
                        message,
                        reactions,
                        poll_votes,
                        phone_index.clone().unwrap_or_default(),
                    )
                    .await
                }
                Action::Reaction(event, target) => {
                    store::persist_history_transform_reaction(executor, source, event, target).await
                }
                Action::CallRecord(call) => store::persist_history_call_record(executor, source, call).await,
                Action::Call(observation) => store::persist_history_transform_call(executor, source, observation).await,
                Action::Status(status) => store::persist_history_transform_status(executor, source, status).await,
                Action::Protocol(effect) => store::persist_history_protocol_effect(executor, source, effect).await,
                Action::EncryptedEventResponse(input) => match live.as_ref() {
                    Some((live, _)) => match live.decrypt_event_response(input).await {
                        Ok((target, response)) => store::persist_history_event_response(executor, source, target, response).await,
                        Err(error) => Err(error),
                    },
                    None => Err("RAW encrypted event response requires a connected account".into()),
                },
                Action::EncryptedVote(vote) => match live.as_ref() {
                    Some((live, _)) => match live.decrypt_poll_vote(vote).await {
                        Ok((target, vote)) => store::persist_history_poll_vote(executor, source, target, vote).await,
                        Err(error) => Err(error),
                    },
                    None => Err("RAW encrypted poll requires a connected account".into()),
                },
                Action::SkipOperational => store::skip_history_transform(executor, source).await,
            };
            match outcome {
                Ok(()) => transformed += 1,
                Err(error) => {
                    deferred += 1;
                    *deferred_reasons.entry(deferred_reason(&error)).or_insert(0usize) += 1;
                }
            }
        }
        if live.is_some() && std::time::Instant::now() >= next_report {
            crate::diagnostics::log_backend("info", &format!(
                "[whatsapp] RAW transformation progress committed={transformed} deferred={deferred} unsupported={unsupported} source_failures={source_failures} deferred_reasons={deferred_reasons:?} source_failure_reasons={source_reasons:?}",
            ));
            next_report = std::time::Instant::now() + IDLE_MAX;
        }
        raw_scan_done = next.is_none();
        if raw_scan_done
            && live
                .as_ref()
                .is_none_or(|(_, capture_scan)| capture_scan.done)
        {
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
    Ok(transformed > 0 || capture_progress)
}

#[cfg(test)]
mod temporary_preview_tests {
    use super::*;
    use wa::message::FutureProofMessage;
    use whatsapp_rust::waproto::buffa::MessageField;

    #[test]
    fn temporary_text_requires_original_deadline_and_excludes_view_once() {
        let chat = "15557654321@s.whatsapp.net";
        let text = wa::Message { conversation: Some("Texto transitório".into()), ..Default::default() };
        let wrapped = MessageField::some(FutureProofMessage {
            message: MessageField::some(text), ..Default::default()
        });
        let mut info = wa::WebMessageInfo {
            key: MessageField::some(wa::MessageKey {
                remote_jid: Some(chat.into()), id: Some("temporary-fixture".into()),
                from_me: Some(false), ..Default::default()
            }),
            message_timestamp: Some(1_000),
            ephemeral_start_timestamp: Some(1_000),
            ephemeral_duration: Some(60),
            ephemeral_expiration_timestamp: Some(1_060),
            message: MessageField::some(wa::Message {
                ephemeral_message: wrapped.clone(), ..Default::default()
            }),
            ..Default::default()
        };
        assert!(temporary_history_preview(&info, chat, 1_059).is_some());
        assert!(temporary_history_preview(&info, chat, 1_060).is_none());
        assert!(temporary_history_preview(&info, "15550000000@s.whatsapp.net", 1_059).is_none());
        info.ephemeral_expiration_timestamp = Some(1_061);
        assert!(temporary_history_preview(&info, chat, 1_059).is_none());
        info.ephemeral_expiration_timestamp = Some(1_060);
        info.message = MessageField::some(wa::Message { view_once_message: wrapped, ..Default::default() });
        assert!(temporary_history_preview(&info, chat, 1_059).is_none());
    }
}
