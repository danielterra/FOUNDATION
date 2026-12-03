//! Session-stanza decrypt using isolated Signal state. The live receive path
//! does not use this module until legacy writers are coordinated.

use bytes::Bytes;
use std::num::NonZeroU32;
use std::sync::Arc;
use wacore::libsignal::protocol::{
    CiphertextMessage, IdentityChange, PreKeySignalMessage, PreKeyStore, ProtocolAddress,
    SignalMessage, UsePQRatchet, group_decrypt, message_decrypt,
    process_sender_key_distribution_message,
};
use wacore::types::jid::{JidExt, make_sender_key_name};
use wacore_binary::{Jid, JidExt as BinaryJidExt};

use crate::store::signal_overlay::{
    OverlayProtocolStores, SignalAtomicStore, SignalEnvelopeEncoding, SignalEnvelopeKind,
    SignalNotification, SignalStanzaEnvelope, SignalStanzaResult, SignalUnitOfWork, run_signal_attempts, run_signal_attempts_v2,
};

#[derive(Clone)]
pub struct IsolatedSessionPayload {
    pub ciphertext: Bytes,
    pub is_prekey: bool,
    pub padding_version: u8,
    pub ordinal: u32,
}

pub struct IsolatedPlaintext {
    pub plaintext: Vec<u8>,
    pub ordinal: u32,
    pub is_prekey: bool,
    pub padding_version: u8,
    pub identity_changed: bool,
    pub is_group: bool,
}

#[derive(Clone)]
pub struct IsolatedGroupPayload {
    pub ciphertext: Bytes,
    pub padding_version: u8,
    pub ordinal: u32,
}

fn distribution_group(chat: &Jid, group_id: Option<&str>, key: Option<&[u8]>) -> Result<Jid, String> {
    key.filter(|bytes| !bytes.is_empty()).ok_or("sender-key distribution has no key")?;
    let group: Jid = group_id.ok_or("sender-key distribution has no group")?
        .parse().map_err(|_| "invalid sender-key distribution group")?;
    if !group.is_group() && !group.is_status_broadcast() {
        return Err("sender-key distribution target is not a group or status".into());
    }
    if (chat.is_group() || chat.is_status_broadcast()) && group.to_non_ad() != chat.to_non_ad() {
        return Err("sender-key distribution group does not match stanza".into());
    }
    Ok(group)
}

/// Encode a recoverable node tree without the transport format byte.
pub fn encode_stanza_tree(node: &wacore_binary::OwnedNodeRef) -> Result<Bytes, String> {
    Ok(node.original_bytes())
}

/// Preserve all stanza data except the per-enc retry count. The result is a
/// conservative identity for the same ciphertext, not a message identity.
pub fn canonical_retry_envelope(bytes: &Bytes) -> Result<Bytes, String> {
    fn normalize(node: &mut wacore_binary::Node, depth: usize) -> Result<(), String> {
        if depth > 64 { return Err("stanza nesting exceeds limit".into()); }
        if node.tag.as_ref() == "enc" {
            let mut seen = false;
            for (key, value) in node.attrs.iter() {
                if key.as_ref() == "count" {
                    if seen { return Err("duplicate retry count".into()); }
                    seen = true;
                    match value {
                        wacore_binary::NodeValue::String(value) if value.parse::<u8>().is_ok() => {},
                        _ => return Err("invalid retry count".into()),
                    }
                }
            }
            node.attrs.0.retain(|(key, _)| key.as_ref() != "count");
        }
        if let Some(wacore_binary::NodeContent::Nodes(children)) = &mut node.content {
            for child in children { normalize(child, depth + 1)?; }
        }
        Ok(())
    }
    let parsed = wacore_binary::OwnedNodeRef::new(bytes.clone()).map_err(|error| error.to_string())?;
    if parsed.get().tag.as_ref() != "message" { return Err("invalid stanza root".into()); }
    let mut node = parsed.get().to_owned();
    normalize(&mut node, 0)?;
    let encoded = wacore_binary::marshal::marshal_ref(&node.as_node_ref()).map_err(|error| error.to_string())?;
    if encoded.first() != Some(&0) { return Err("unsupported stanza encoding format".into()); }
    Ok(Bytes::from(encoded).slice(1..))
}

pub fn retry_envelope_fingerprint(bytes: &Bytes) -> Result<[u8; 32], String> {
    use sha2::{Digest, Sha256};
    let canonical = canonical_retry_envelope(bytes)?;
    let mut hash = Sha256::new();
    hash.update(b"foundation.whatsapp.inbound.attempt.v1\0");
    hash.update(canonical);
    Ok(hash.finalize().into())
}

/// Extract payloads in the exact device-filtered receive order so the
/// persisted ordinal identifies the same encrypted node after restart.
pub fn extract_isolated_payloads(
    node: &wacore_binary::OwnedNodeRef,
    own_jid: Option<&Jid>,
) -> Result<(Vec<IsolatedSessionPayload>, Vec<IsolatedGroupPayload>), String> {
    extract_signal_payloads(node, own_jid, false)
}

fn extract_signal_payloads(
    node: &wacore_binary::OwnedNodeRef,
    own_jid: Option<&Jid>,
    allow_bot: bool,
) -> Result<(Vec<IsolatedSessionPayload>, Vec<IsolatedGroupPayload>), String> {
    use wacore::message_processing::EncType;
    let mut sessions = Vec::new();
    let mut groups = Vec::new();
    for (index, enc) in super::message_enc_nodes_for_device(node.get(), own_jid).enumerate() {
        let ordinal = u32::try_from(index).map_err(|_| "too many encrypted payloads")?;
        let payload = super::EncPayload::from_owned_node(node, enc)
            .ok_or("unsupported or empty encrypted payload")?;
        match payload.enc_type {
            EncType::PreKeyMessage | EncType::Message => sessions.push(IsolatedSessionPayload {
                ciphertext: payload.ciphertext,
                is_prekey: payload.enc_type == EncType::PreKeyMessage,
                padding_version: payload.padding_version,
                ordinal,
            }),
            EncType::SenderKey => groups.push(IsolatedGroupPayload {
                ciphertext: payload.ciphertext,
                padding_version: payload.padding_version,
                ordinal,
            }),
            EncType::MessageSecret if allow_bot => {},
            EncType::MessageSecret => return Err("message-secret payload requires its own processor".into()),
        }
    }
    if sessions.is_empty() && groups.is_empty() { return Err("encrypted payload is absent".into()); }
    Ok((sessions, groups))
}

impl crate::client::Client {
    pub(crate) fn ensure_signal_secret_policy(&self, store: &dyn SignalAtomicStore) -> Result<(), String> {
        if store.msg_secret_policy() != Some(self.cache_config.msg_secret_policy) {
            return Err("Signal store message-secret policy is unavailable or differs from the client".into());
        }
        Ok(())
    }

    /// Stage the complete Signal portion of one stanza before dispatch. The
    /// caller remains responsible for replaying durable jobs and sending ACKs.
    pub async fn stage_isolated_stanza(
        &self,
        store: Arc<dyn SignalAtomicStore>,
        node: &wacore_binary::OwnedNodeRef,
    ) -> Result<SignalStanzaResult<Vec<IsolatedPlaintext>>, String> {
        self.stage_isolated_stanza_inner(store, node, false, false).await
    }

    /// Experimental v2 stage; the caller must enforce the semantic gate before ACK.
    /// Stage only stanzas whose authenticated metadata identifies our account.
    pub async fn stage_own_device_protocol_candidate(
        &self, store: Arc<dyn SignalAtomicStore>, node: &wacore_binary::OwnedNodeRef,
    ) -> Result<Option<(Vec<String>, crate::store::signal_overlay::UninterpretedStanzaLease)>, String> {
        let info = self.parse_message_info(node.get()).await.map_err(|_| "stanza metadata invalid")?;
        if !info.source.is_from_me { return Ok(None); }
        let (result, lease) = self.stage_isolated_stanza_v2(store, node).await?;
        let jobs = match result {
            SignalStanzaResult::Processed { jobs, .. } | SignalStanzaResult::Replay { jobs } => jobs,
        };
        Ok(Some((jobs, lease)))
    }

    pub async fn stage_isolated_stanza_v2(
        &self, store: Arc<dyn SignalAtomicStore>, node: &wacore_binary::OwnedNodeRef,
    ) -> Result<(SignalStanzaResult<Vec<IsolatedPlaintext>>, crate::store::signal_overlay::UninterpretedStanzaLease), String> {
        let info = self.parse_message_info(node.get()).await.map_err(|e| e.to_string())?;
        let envelope = SignalStanzaEnvelope {
            identity: crate::store::signal_overlay::SignalStanzaIdentity {
                message_id: info.id.to_string(), chat: info.source.chat.to_string(), sender: info.source.sender.to_string(),
            },
            node_bytes: encode_stanza_tree(node)?,
        };
        let lease = crate::store::signal_overlay::UninterpretedStanzaLease::acquire(store.clone(), envelope)
            .ok_or("logical message is already being processed")?;
        let result = self.stage_isolated_stanza_inner(store, node, false, true).await?;
        Ok((result, lease))
    }

    /// Stage a mixed bot attempt under the caller's existing logical lease.
    pub async fn stage_mixed_bot_stanza_v2_with_lease(
        &self, node: &wacore_binary::OwnedNodeRef,
        lease: &crate::store::signal_overlay::UninterpretedStanzaLease,
    ) -> Result<SignalStanzaResult<Vec<IsolatedPlaintext>>, String> {
        let info = self.parse_message_info(node.get()).await.map_err(|e| e.to_string())?;
        let identity = crate::store::signal_overlay::SignalStanzaIdentity {
            message_id: info.id.to_string(), chat: info.source.chat.to_string(), sender: info.source.sender.to_string(),
        };
        let store = lease.store_for(&identity)?;
        self.stage_isolated_stanza_inner(store, node, true, true).await
    }

    pub(crate) async fn stage_mixed_bot_stanza(
        &self,
        store: Arc<dyn SignalAtomicStore>,
        node: &wacore_binary::OwnedNodeRef,
    ) -> Result<SignalStanzaResult<Vec<IsolatedPlaintext>>, String> {
        self.stage_isolated_stanza_inner(store, node, true, false).await
    }

    async fn stage_isolated_stanza_inner(
        &self,
        store: Arc<dyn SignalAtomicStore>,
        node: &wacore_binary::OwnedNodeRef,
        allow_bot: bool,
        attempt_v2: bool,
    ) -> Result<SignalStanzaResult<Vec<IsolatedPlaintext>>, String> {
        self.ensure_signal_secret_policy(store.as_ref())?;
        let nr = node.get();
        let info = self.parse_message_info(nr).await.map_err(|e| e.to_string())?;
        let own_jid = nr.get_optional_child("participants").and_then(|_| self.pn());
        let (sessions, groups) = extract_signal_payloads(node, own_jid.as_ref(), allow_bot)?;
        let stanza = SignalStanzaEnvelope {
            identity: crate::store::signal_overlay::SignalStanzaIdentity {
                message_id: info.id.to_string(),
                chat: info.source.chat.to_string(),
                sender: info.source.sender.to_string(),
            },
            node_bytes: encode_stanza_tree(node)?,
        };
        let sender = info.source.sender.clone();
        let address = self.resolve_encryption_jid(&sender).await.to_protocol_address();
        self.prepare_isolated_mixed_stanza_inner(store, stanza, address, info.source.chat, sender, sessions, groups, info.source.is_from_me, attempt_v2).await
    }

    pub fn set_isolated_replay_hook(
        &self,
        hook: Arc<dyn crate::types::durability_hook::InboundDurabilityHook>,
    ) -> Result<(), &'static str> {
        self.isolated_replay_hook.set(hook).map_err(|_| "isolated replay hook already installed")
    }

    /// Replay a durable ordinary inbound job without touching Signal state or
    /// acknowledging its stanza. Completion follows the consumer's durable commit.
    pub async fn replay_stored_inbound_message(
        self: &Arc<Self>,
        _store: &dyn SignalAtomicStore,
        _job: &str,
    ) -> Result<(), String> {
        Err("replay requires a verified domain baseline".into())
    }

    /// Apply only an authenticated own-device key share from a durable job.
    /// Other message kinds remain pending for their own processors.
    pub async fn apply_durable_protocol_key_share(
        &self,
        lease: &crate::store::signal_overlay::UninterpretedStanzaLease,
        job: &str,
    ) -> Result<bool, String> {
        let store = lease.store_for(lease.identity())?;
        let envelope = store.load_signal_notification(job).await?;
        if envelope.notification.kind != SignalEnvelopeKind::Message { return Ok(false); }
        let Ok((message, _)) = wacore::messages::decode_plaintext_detached_history_sync(
            envelope.notification.plaintext.to_vec(), envelope.notification.padding_version,
        ) else { return Ok(false); };
        let Some(keys) = message.protocol_message.as_option().and_then(|p| p.app_state_sync_key_share.as_option()) else { return Ok(false); };
        let info = self.validate_stored_inbound(&envelope).await?;
        let identity = crate::store::signal_overlay::SignalStanzaIdentity {
            message_id: info.id.to_string(), chat: info.source.chat.to_string(), sender: info.source.sender.to_string(),
        };
        if &identity != lease.identity() { return Err("protocol key job identity conflict".into()); }
        if !info.source.is_from_me { return Ok(false); }
        self.handle_app_state_sync_key_share(keys).await.map_err(str::to_owned)?;
        Ok(true)
    }

    pub async fn replay_stored_inbound_message_guarded(
        self: &Arc<Self>,
        lease: &crate::store::signal_overlay::UninterpretedStanzaLease,
        job: &str,
        baseline: crate::types::durability_hook::ReplayDomainBaseline,
    ) -> Result<(), String> {
        self.replay_stored_inbound_message_inner(lease, job, baseline, None).await
    }

    /// Replay a Signal output using the authenticated mixed-stanza manifest.
    pub async fn replay_stored_inbound_message_with_preflight(
        self: &Arc<Self>,
        lease: &crate::store::signal_overlay::UninterpretedStanzaLease,
        job: &str,
        baseline: crate::types::durability_hook::ReplayDomainBaseline,
        preflight: &crate::types::durability_hook::ReplayBotPreflight<'_>,
    ) -> Result<(), String> {
        if !std::ptr::eq(lease, preflight.lease())
            || preflight.stanza_record_iri().is_empty()
            || preflight.current_output().is_bot
            || preflight.current_output().signal_job_iri.as_deref() != Some(job)
            || !preflight.outputs().contains(preflight.current_output())
        {
            return Err("mixed Signal preflight does not match replay job".into());
        }
        self.replay_stored_inbound_message_inner(lease, job, baseline, Some(preflight)).await
    }

    async fn replay_stored_inbound_message_inner(
        self: &Arc<Self>,
        lease: &crate::store::signal_overlay::UninterpretedStanzaLease,
        job: &str,
        baseline: crate::types::durability_hook::ReplayDomainBaseline,
        preflight: Option<&crate::types::durability_hook::ReplayBotPreflight<'_>>,
    ) -> Result<(), String> {
        let store = lease.store_for(lease.identity())?;
        let envelope = store.load_signal_notification(job).await?;
        if let Some(proof) = preflight {
            if !proof.matches_plaintext(&envelope.notification.plaintext)
                || proof.current_output().ordinal != envelope.notification.ordinal
            {
                return Err("mixed Signal preflight does not match stored output".into());
            }
        }
        if envelope.notification.kind != SignalEnvelopeKind::Message {
            return Err("history job requires the history processor".into());
        }
        let info = self.validate_stored_inbound(&envelope).await?;
        let identity = crate::store::signal_overlay::SignalStanzaIdentity {
            message_id: info.id.to_string(), chat: info.source.chat.to_string(), sender: info.source.sender.to_string(),
        };
        if &identity != lease.identity() { return Err("replay job does not match logical lease".into()); }
        let (message, _) = wacore::messages::decode_plaintext_detached_history_sync(
            envelope.notification.plaintext.to_vec(),
            envelope.notification.padding_version,
        ).map_err(|e| e.to_string())?;
        let item = wacore::types::events::InboundMessage::builder()
            .message(Arc::new(message))
            .info(Arc::new(info))
            .build();
        let hook = self.isolated_replay_hook.get()
            .ok_or("inbound durability hook is not configured")?;
        let stanza = preflight.map(|proof| crate::types::durability_hook::ReplayDomainStanza {
            stanza_record_iri: proof.stanza_record_iri().to_owned(),
            current_output: proof.current_output().clone(),
            outputs: proof.outputs().to_vec(),
        });
        let context = crate::types::durability_hook::ReplayDomainContext { job_iri: job.to_string(), baseline, stanza };
        hook.on_replay_message(
            self.clone(),
            &item,
            &envelope.notification.plaintext,
            envelope.notification.padding_version,
            &context,
        ).await.map_err(|e| e.to_string())?;
        store.complete_inbound_job(job).await
    }

    /// Reconstruct metadata for a persisted plaintext without decrypting or
    /// publishing events. The caller must persist the domain message before
    /// completing its inbound job.
    pub async fn validate_stored_inbound(
        &self,
        envelope: &crate::store::signal_overlay::SignalStoredEnvelope,
    ) -> Result<wacore::types::message::MessageInfo, String> {
        let node = wacore_binary::OwnedNodeRef::new(envelope.node_bytes.clone())
            .map_err(|e| e.to_string())?;
        let nr = node.get();
        let info = self.parse_message_info(nr).await.map_err(|e| e.to_string())?;
        let own_jid = nr.get_optional_child("participants").and_then(|_| self.pn());
        let enc = super::message_enc_nodes_for_device(nr, own_jid.as_ref())
            .nth(envelope.notification.ordinal as usize)
            .ok_or("inbound envelope ordinal is absent")?;
        let wire = enc.attrs().optional_string("type").ok_or("inbound envelope type is absent")?;
        let expected = match envelope.notification.enc_type {
            SignalEnvelopeEncoding::SessionPreKey => "pkmsg",
            SignalEnvelopeEncoding::Session => "msg",
            SignalEnvelopeEncoding::Group => "skmsg",
        };
        if wire.as_ref() != expected || enc.attrs().optional_u64("v").unwrap_or(2) as u8 != envelope.notification.padding_version {
            return Err("inbound envelope metadata does not match stanza".into());
        }
        let (_, history) = wacore::messages::decode_plaintext_detached_history_sync(
            envelope.notification.plaintext.to_vec(),
            envelope.notification.padding_version,
        ).map_err(|e| e.to_string())?;
        let actual_kind = if info.source.is_from_me && history.is_some() {
            SignalEnvelopeKind::History
        } else {
            SignalEnvelopeKind::Message
        };
        if actual_kind != envelope.notification.kind {
            return Err("inbound envelope kind does not match plaintext".into());
        }
        Ok(info)
    }

    /// Prepare both phases under one local Signal cycle, with no ACK or user
    /// callback. This is not yet connected to the live receive path.
    pub async fn prepare_isolated_mixed_stanza(
        &self,
        store: Arc<dyn SignalAtomicStore>,
        stanza: SignalStanzaEnvelope,
        address: ProtocolAddress,
        chat: Jid,
        sender: Jid,
        sessions: Vec<IsolatedSessionPayload>,
        groups: Vec<IsolatedGroupPayload>,
        is_from_me: bool,
    ) -> Result<SignalStanzaResult<Vec<IsolatedPlaintext>>, String> {
        self.prepare_isolated_mixed_stanza_inner(store, stanza, address, chat, sender, sessions, groups, is_from_me, false).await
    }

    async fn prepare_isolated_mixed_stanza_inner(
        &self, store: Arc<dyn SignalAtomicStore>, stanza: SignalStanzaEnvelope,
        address: ProtocolAddress, chat: Jid, sender: Jid,
        sessions: Vec<IsolatedSessionPayload>, groups: Vec<IsolatedGroupPayload>,
        is_from_me: bool, attempt_v2: bool,
    ) -> Result<SignalStanzaResult<Vec<IsolatedPlaintext>>, String> {
        self.ensure_signal_secret_policy(store.as_ref())?;
        let session_lock = self.session_lock_for(address.as_str()).await;
        let _session_guard = session_lock.lock().await;
        let sender_name = make_sender_key_name(&chat, &sender.to_non_ad().to_protocol_address());
        let chain_lock = self.signal_cache.sender_key_lock(&sender_name).await;
        let _chain_guard = chain_lock.lock().await;
        let cycle = self.signal_cache.lock_signal_cycle().await;
        cycle.ensure_clean().await.map_err(|e| e.to_string())?;
        let _device_guard = self
            .persistence_manager
            .lock_device_cycle()
            .await
            .map_err(|e| e.to_string())?;
        let sessions = Arc::new(sessions);
        let groups = Arc::new(groups);
        let decrypt = |work: Arc<SignalUnitOfWork>| {
                let sessions = sessions.clone();
                let groups = groups.clone();
                let address = address.clone();
                let chat = chat.clone();
                let sender = sender.clone();
                async move {
                    let (plaintexts, notifications) = decrypt_mixed_stanza_attempt(
                        work.clone(),
                        &address,
                        &chat,
                        &sender,
                        &sessions,
                        &groups,
                        is_from_me,
                    )
                    .await?;
                    let keys = work.delta().await.cache_keys();
                    Ok(((plaintexts, keys), notifications))
                }
            };
        let limit = NonZeroU32::new(3).ok_or("invalid retry limit")?;
        let result = if attempt_v2 {
            run_signal_attempts_v2(store, stanza, limit, decrypt).await
        } else {
            run_signal_attempts(store, stanza, limit, decrypt).await
        }.map_err(|e| e.to_string())?;
        match result {
            SignalStanzaResult::Processed {
                value: (plaintexts, keys),
                jobs,
            } => {
                cycle
                    .invalidate_clean_signal_keys(&keys)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(SignalStanzaResult::Processed {
                    value: plaintexts,
                    jobs,
                })
            }
            SignalStanzaResult::Replay { jobs } => Ok(SignalStanzaResult::Replay { jobs }),
        }
    }

    /// Execute the local session cycle without sending a stanza ACK. The caller
    /// must handle replayed jobs and keep the inbound processing permit until
    /// it has applied the normal acknowledgement policy. Not yet used by the
    /// live receive path: all legacy Signal writers must first use this barrier.
    pub async fn prepare_isolated_session_stanza(
        &self,
        store: Arc<dyn SignalAtomicStore>,
        stanza: SignalStanzaEnvelope,
        address: ProtocolAddress,
        payloads: Vec<IsolatedSessionPayload>,
        is_from_me: bool,
    ) -> Result<SignalStanzaResult<Vec<IsolatedPlaintext>>, String> {
        self.ensure_signal_secret_policy(store.as_ref())?;
        let session_lock = self.session_lock_for(address.as_str()).await;
        let _session_guard = session_lock.lock().await;
        let cycle = self.signal_cache.lock_signal_cycle().await;
        cycle
            .ensure_clean()
            .await
            .map_err(|error| error.to_string())?;
        let _device_guard = self
            .persistence_manager
            .lock_device_cycle()
            .await
            .map_err(|error| error.to_string())?;
        let payloads = Arc::new(payloads);
        let result = run_signal_attempts(
            store,
            stanza,
            NonZeroU32::new(3).ok_or("invalid retry limit")?,
            |work| {
                let payloads = payloads.clone();
                let address = address.clone();
                async move {
                    let (plaintexts, notifications) =
                        decrypt_session_attempt(work.clone(), &address, &payloads, is_from_me)
                            .await?;
                    for plaintext in &plaintexts {
                        let (message, _) =
                            wacore::messages::decode_plaintext_detached_history_sync(
                                plaintext.plaintext.clone(),
                                plaintext.padding_version,
                            )
                            .map_err(|e| e.to_string())?;
                        if wacore::messages::unwrap_device_sent(message)
                            .sender_key_distribution_message
                            .as_option()
                            .is_some()
                        {
                            return Err(
                                "sender-key distribution requires mixed stanza processing".into()
                            );
                        }
                    }
                    let keys = work.delta().await.cache_keys();
                    Ok(((plaintexts, keys), notifications))
                }
            },
        )
        .await
        .map_err(|error| error.to_string())?;
        match result {
            SignalStanzaResult::Processed {
                value: (plaintexts, keys),
                jobs,
            } => {
                cycle
                    .invalidate_clean_signal_keys(&keys)
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(SignalStanzaResult::Processed {
                    value: plaintexts,
                    jobs,
                })
            }
            SignalStanzaResult::Replay { jobs } => Ok(SignalStanzaResult::Replay { jobs }),
        }
    }
}

fn classify_authenticated_plaintext(plaintext: &[u8], padding_version: u8, is_from_me: bool) -> SignalEnvelopeKind {
    match wacore::messages::decode_plaintext_detached_history_sync(plaintext.to_vec(), padding_version) {
        Ok((_, Some(_))) if is_from_me => SignalEnvelopeKind::History,
        Ok(_) => SignalEnvelopeKind::Message,
        Err(_) => SignalEnvelopeKind::Unknown,
    }
}

/// Decrypts without touching the shared cache or acknowledging the stanza.
/// Retaining ciphertext in `payloads` lets a conflict restart from scratch.
pub async fn decrypt_session_attempt(
    work: Arc<SignalUnitOfWork>,
    address: &ProtocolAddress,
    payloads: &[IsolatedSessionPayload],
    is_from_me: bool,
) -> Result<(Vec<IsolatedPlaintext>, Vec<SignalNotification>), String> {
    let mut adapter = OverlayProtocolStores::new(work);
    let mut rng = rand::make_rng::<rand::rngs::StdRng>();
    let mut plaintexts = Vec::with_capacity(payloads.len());
    let mut notifications = Vec::new();
    for payload in payloads {
        let message = if payload.is_prekey {
            CiphertextMessage::PreKeySignalMessage(
                PreKeySignalMessage::try_from(payload.ciphertext.clone())
                    .map_err(|e| e.to_string())?,
            )
        } else {
            CiphertextMessage::SignalMessage(
                SignalMessage::try_from(payload.ciphertext.clone()).map_err(|e| e.to_string())?,
            )
        };
        let decrypted = message_decrypt(
            &message,
            address,
            &mut adapter.session_store,
            &mut adapter.identity_store,
            &mut adapter.pre_key_store,
            &adapter.signed_pre_key_store,
            &mut rng,
            UsePQRatchet::No,
        )
        .await
        .map_err(|e| e.to_string())?;
        if let Some(prekey) = decrypted.consumed_prekey_id {
            adapter
                .pre_key_store
                .remove_pre_key(prekey)
                .await
                .map_err(|e| e.to_string())?;
        }
        // A valid Signal plaintext is preservable even when its protobuf is
        // unknown to this version. Do not mislabel it as a user message.
        let kind = classify_authenticated_plaintext(&decrypted.plaintext, payload.padding_version, is_from_me);
        notifications.push(SignalNotification {
            ordinal: payload.ordinal,
            padding_version: payload.padding_version,
            plaintext: Bytes::copy_from_slice(&decrypted.plaintext),
            kind,
            enc_type: if payload.is_prekey { SignalEnvelopeEncoding::SessionPreKey } else { SignalEnvelopeEncoding::Session },
        });
        plaintexts.push(IsolatedPlaintext {
            plaintext: decrypted.plaintext,
            ordinal: payload.ordinal,
            is_prekey: payload.is_prekey,
            padding_version: payload.padding_version,
            identity_changed: decrypted.identity_change == IdentityChange::ReplacedExisting,
            is_group: false,
        });
    }
    Ok((plaintexts, notifications))
}

/// Decrypt both phases into the same uncommitted work unit. No plaintext is
/// dispatched and no job is committed if a later group payload fails.
pub async fn decrypt_mixed_stanza_attempt(
    work: Arc<SignalUnitOfWork>,
    address: &ProtocolAddress,
    chat: &Jid,
    sender: &Jid,
    sessions: &[IsolatedSessionPayload],
    groups: &[IsolatedGroupPayload],
    is_from_me: bool,
) -> Result<(Vec<IsolatedPlaintext>, Vec<SignalNotification>), String> {
    let mut plaintexts = Vec::new();
    let mut notifications = Vec::new();
    enum Payload<'a> { Session(&'a IsolatedSessionPayload), Group(&'a IsolatedGroupPayload) }
    let mut ordered = sessions.iter().map(|p| (p.ordinal, Payload::Session(p)))
        .chain(groups.iter().map(|p| (p.ordinal, Payload::Group(p))))
        .collect::<Vec<_>>();
    ordered.sort_by_key(|(ordinal, _)| *ordinal);
    if ordered.windows(2).any(|items| items[0].0 == items[1].0) {
        return Err("duplicate Signal payload ordinal".into());
    }
    let mut adapter = OverlayProtocolStores::new(work.clone());
    let sender_name = make_sender_key_name(chat, &sender.to_non_ad().to_protocol_address());
    for (_, payload) in ordered {
        let payload = match payload {
            Payload::Session(session) => {
                let (new_plaintexts, new_notifications) = decrypt_session_attempt(
                    work.clone(), address, std::slice::from_ref(session), is_from_me,
                ).await?;
                for plaintext in &new_plaintexts {
                    let decoded = wacore::messages::decode_plaintext_detached_history_sync(
                        plaintext.plaintext.clone(),
                        plaintext.padding_version,
                    );
                    let (message, _) = match decoded {
                        Ok(value) => value,
                        // A following group payload may need this session
                        // output's sender-key distribution. Never commit a
                        // mixed stanza while that control is unknown.
                        Err(error) if !groups.is_empty() => return Err(error.to_string()),
                        Err(_) => continue,
                    };
                    let message = wacore::messages::unwrap_device_sent(message);
                    if let Some(skdm) = message.sender_key_distribution_message.as_option() {
                        let bytes = skdm.axolotl_sender_key_distribution_message.as_deref();
                        let group = distribution_group(chat, skdm.group_id.as_deref(), bytes)?;
                        let bytes = bytes.ok_or("sender-key distribution has no key")?;
                        let distribution_name = make_sender_key_name(&group, &sender.to_non_ad().to_protocol_address());
                        let distribution = crate::features::signal::decode_sender_key_distribution(bytes)
                            .map_err(|e| e.to_string())?;
                        process_sender_key_distribution_message(
                            &distribution_name, &distribution, &mut adapter.sender_key_store,
                        ).await.map_err(|e| e.to_string())?;
                    }
                }
                plaintexts.extend(new_plaintexts);
                notifications.extend(new_notifications);
                continue;
            }
            Payload::Group(group) => group,
        };
        let plaintext = group_decrypt(
            &payload.ciphertext,
            &mut adapter.sender_key_store,
            &sender_name,
        )
        .await
        .map_err(|e| e.to_string())?;
        let kind = classify_authenticated_plaintext(&plaintext, payload.padding_version, is_from_me);
        notifications.push(SignalNotification {
            ordinal: payload.ordinal, padding_version: payload.padding_version,
            plaintext: Bytes::copy_from_slice(&plaintext),
            kind,
            enc_type: SignalEnvelopeEncoding::Group,
        });
        plaintexts.push(IsolatedPlaintext {
            plaintext,
            ordinal: payload.ordinal,
            is_prekey: false,
            padding_version: payload.padding_version,
            identity_changed: false,
            is_group: true,
        });
    }
    Ok((plaintexts, notifications))
}

#[cfg(test)]
mod tests {
    #[test]
    fn undecodable_authenticated_output_is_not_misclassified() {
        use super::{classify_authenticated_plaintext, SignalEnvelopeKind};
        // An empty padded plaintext cannot be a valid WhatsApp message. Its
        // bytes remain the caller's, so the Signal job can retain them intact.
        let unknown = Vec::<u8>::new();
        assert!(classify_authenticated_plaintext(&unknown, 2, false) == SignalEnvelopeKind::Unknown);
        assert!(classify_authenticated_plaintext(&unknown, 2, true) == SignalEnvelopeKind::Unknown);
        assert!(unknown.is_empty());
    }

    #[test]
    fn retry_envelope_ignores_only_numeric_enc_count() {
        use super::{Bytes, canonical_retry_envelope, encode_stanza_tree, retry_envelope_fingerprint};
        use wacore_binary::builder::NodeBuilder;
        fn wire(count: &str, ciphertext: &[u8], media: &str, root_count: &str) -> Bytes {
            let node = NodeBuilder::new("message").attr("id", "m1").attr("count", root_count)
                .children([NodeBuilder::new("enc").attr("type", "msg").attr("v", "2")
                    .attr("count", count).attr("mediatype", media).bytes(ciphertext.to_vec()).build()]).build();
            let node = crate::test_utils::node_to_owned_ref(&node);
            encode_stanza_tree(&node).unwrap()
        }
        let baseline = canonical_retry_envelope(&wire("1", &[1, 2], "image", "0")).unwrap();
        assert_eq!(baseline, canonical_retry_envelope(&wire("2", &[1, 2], "image", "0")).unwrap());
        assert_eq!(retry_envelope_fingerprint(&wire("1", &[1, 2], "image", "0")).unwrap(), retry_envelope_fingerprint(&wire("2", &[1, 2], "image", "0")).unwrap());
        assert_ne!(baseline, canonical_retry_envelope(&wire("2", &[1, 3], "image", "0")).unwrap());
        assert_ne!(baseline, canonical_retry_envelope(&wire("2", &[1, 2], "video", "0")).unwrap());
        assert_ne!(baseline, canonical_retry_envelope(&wire("2", &[1, 2], "image", "1")).unwrap());
        assert!(canonical_retry_envelope(&wire("invalid", &[1, 2], "image", "0")).is_err());
    }

    #[tokio::test]
    async fn replay_preserves_device_wrapper_and_outer_context() {
        use super::*;
        use crate::store::signal_overlay::{SignalCommitError, SignalDelta, SignalKey, SignalSnapshot, SignalStoredEnvelope};
        use crate::types::durability_hook::{InboundDurabilityError, InboundDurabilityHook, InboundMessage, ReplayDomainBaseline, ReplayDomainContext};
        use wacore::messages::MessageUtils;
        use wacore_binary::builder::NodeBuilder;
        use waproto::whatsapp as wa;

        struct Store { bytes: Bytes, plaintext: Bytes, completed: std::sync::atomic::AtomicBool }
        #[async_trait::async_trait]
        impl SignalAtomicStore for Store {
            async fn signal_snapshot(&self, _: Vec<SignalKey>) -> Result<SignalSnapshot, String> { unreachable!() }
            async fn commit_signal_delta(&self, _: SignalDelta) -> Result<(), SignalCommitError> { unreachable!() }
            async fn find_signal_stanza_commit(&self, _: &SignalStanzaEnvelope) -> Result<Option<Vec<String>>, String> { unreachable!() }
            async fn commit_signal_notifications(&self, _: SignalDelta, _: SignalStanzaEnvelope, _: Vec<SignalNotification>) -> Result<Vec<String>, SignalCommitError> { unreachable!() }
            async fn load_signal_notification(&self, _: &str) -> Result<SignalStoredEnvelope, String> {
                Ok(SignalStoredEnvelope { node_bytes: self.bytes.clone(), notification: SignalNotification {
                    ordinal: 0, padding_version: 2, plaintext: self.plaintext.clone(),
                    kind: SignalEnvelopeKind::Message, enc_type: SignalEnvelopeEncoding::Session,
                } })
            }
            async fn complete_inbound_job(&self, _: &str) -> Result<(), String> {
                self.completed.store(true, std::sync::atomic::Ordering::Relaxed); Ok(())
            }
            fn claim_uninterpreted_stanza(&self, _: &SignalStanzaEnvelope) -> bool { true }
        }
        struct Hook { plaintext: Bytes, reject: std::sync::atomic::AtomicBool, expect_stanza: std::sync::atomic::AtomicBool }
        #[async_trait::async_trait]
        impl InboundDurabilityHook for Hook {
            async fn on_messages(&self, _: Arc<crate::client::Client>, _: &[InboundMessage]) -> Result<(), InboundDurabilityError> { unreachable!() }
            async fn on_replay_message(&self, _: Arc<crate::client::Client>, item: &InboundMessage, plaintext: &[u8], _: u8, replay: &ReplayDomainContext) -> Result<(), InboundDurabilityError> {
                assert_eq!(replay.job_iri, "job");
                assert_eq!(replay.baseline.subject_iri, "foundation:test");
                assert_eq!(replay.baseline.last_tx, None);
                if self.expect_stanza.load(std::sync::atomic::Ordering::Relaxed) {
                    let stanza = replay.stanza.as_ref().expect("mixed stanza proof");
                    assert_eq!(stanza.stanza_record_iri, "stanza:1");
                    assert_eq!(stanza.current_output.path, [0]);
                    assert_eq!(stanza.current_output.ordinal, 0);
                    assert_eq!(stanza.outputs.len(), 2);
                } else { assert!(replay.stanza.is_none()); }
                assert_eq!(plaintext, self.plaintext.as_ref());
                if self.reject.load(std::sync::atomic::Ordering::Relaxed) { return Err(anyhow::anyhow!("baseline changed")); }
                let wrapper = item.message.device_sent_message.as_option().unwrap();
                assert_eq!(wrapper.destination_jid.as_deref(), Some("123@s.whatsapp.net"));
                assert_eq!(wrapper.phash.as_deref(), Some("device-hash"));
                assert_eq!(item.message.message_context_info.as_option().unwrap().support_payload.as_deref(), Some("outer-context"));
                let ephemeral = wrapper.message.as_option().unwrap().ephemeral_message.as_option().unwrap();
                let view_once = ephemeral.message.as_option().unwrap().view_once_message_v2.as_option().unwrap();
                let text = view_once.message.as_option().unwrap().extended_text_message.as_option().unwrap();
                assert_eq!(text.text.as_deref(), Some("conteúdo"));
                let context = text.context_info.as_option().unwrap();
                assert_eq!(context.stanza_id.as_deref(), Some("quoted-id"));
                assert_eq!(context.mentioned_jid, ["5511999999999@s.whatsapp.net"]);
                assert_eq!(context.expiration, Some(3600));
                Ok(())
            }
        }
        let node = NodeBuilder::new("message").attr("from", "5511777776666@s.whatsapp.net")
            .attr("id", "replay-wrapper").attr("type", "text")
            .children([NodeBuilder::new("enc").attr("type", "msg").attr("v", "2").bytes(vec![1]).build()]).build();
        let node = crate::test_utils::node_to_owned_ref(&node);
        let plaintext = Bytes::from(MessageUtils::encode_and_pad(&wa::Message {
            device_sent_message: buffa::MessageField::some(wa::message::DeviceSentMessage {
                destination_jid: Some("123@s.whatsapp.net".into()),
                phash: Some("device-hash".into()),
                message: buffa::MessageField::some(wa::Message {
                    ephemeral_message: buffa::MessageField::some(wa::message::FutureProofMessage {
                        message: buffa::MessageField::some(wa::Message {
                            view_once_message_v2: buffa::MessageField::some(wa::message::FutureProofMessage {
                                message: buffa::MessageField::some(wa::Message {
                                    extended_text_message: buffa::MessageField::some(wa::message::ExtendedTextMessage {
                                        text: Some("conteúdo".into()),
                                        context_info: buffa::MessageField::some(wa::ContextInfo {
                                            stanza_id: Some("quoted-id".into()),
                                            mentioned_jid: vec!["5511999999999@s.whatsapp.net".into()],
                                            expiration: Some(3600),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                }),
                            }),
                            ..Default::default()
                        }),
                    }),
                    ..Default::default()
                }),
            }),
            message_context_info: buffa::MessageField::some(wa::MessageContextInfo { support_payload: Some("outer-context".into()), ..Default::default() }),
            ..Default::default()
        }));
        let store = Arc::new(Store { bytes: encode_stanza_tree(&node).unwrap(), plaintext: plaintext.clone(), completed: Default::default() });
        let client = crate::test_utils::create_test_client().await;
        let hook = Arc::new(Hook { plaintext, reject: std::sync::atomic::AtomicBool::new(true), expect_stanza: Default::default() });
        assert!(client.set_isolated_replay_hook(hook.clone()).is_ok());
        assert!(client.replay_stored_inbound_message(store.as_ref(), "job").await.is_err());
        let info = client.parse_message_info(node.get()).await.unwrap();
        let identity = crate::store::signal_overlay::SignalStanzaIdentity { message_id: info.id.to_string(), chat: info.source.chat.to_string(), sender: info.source.sender.to_string() };
        let mut wrong = identity.clone();
        wrong.chat = "different".into();
        let wrong_lease = crate::store::signal_overlay::UninterpretedStanzaLease::acquire(store.clone(), SignalStanzaEnvelope { identity: wrong, node_bytes: store.bytes.clone() }).unwrap();
        assert!(client.replay_stored_inbound_message_guarded(&wrong_lease, "job", ReplayDomainBaseline { subject_iri: "foundation:test".into(), last_tx: None }).await.is_err());
        assert!(!store.completed.load(std::sync::atomic::Ordering::Relaxed));
        let lease = crate::store::signal_overlay::UninterpretedStanzaLease::acquire(store.clone(), SignalStanzaEnvelope { identity, node_bytes: store.bytes.clone() }).unwrap();
        let baseline = ReplayDomainBaseline { subject_iri: "foundation:test".into(), last_tx: None };
        assert!(client.replay_stored_inbound_message_guarded(&lease, "job", baseline.clone()).await.is_err());
        assert!(!store.completed.load(std::sync::atomic::Ordering::Relaxed));
        hook.reject.store(false, std::sync::atomic::Ordering::Relaxed);
        client.replay_stored_inbound_message_guarded(&lease, "job", baseline).await.unwrap();
        assert!(store.completed.load(std::sync::atomic::Ordering::Relaxed));
        use crate::types::durability_hook::{ReplayBotPreflight, ReplayOutputKind, ReplayStanzaOutput};
        let outputs = vec![
            ReplayStanzaOutput { path_version: 1, path: vec![0], ordinal: 0, is_bot: false, kind: Some(ReplayOutputKind::MessageCandidate), signal_job_iri: Some("job".into()) },
            ReplayStanzaOutput { path_version: 1, path: vec![1], ordinal: 1, is_bot: true, kind: Some(ReplayOutputKind::Replica { original_path: vec![0] }), signal_job_iri: None },
        ];
        let proof = ReplayBotPreflight { lease: &lease, stanza_record_iri: "stanza:1", plaintext: &store.plaintext, related: &[], outputs: &outputs, current_output: &outputs[0] };
        let baseline = ReplayDomainBaseline { subject_iri: "foundation:test".into(), last_tx: None };
        assert!(client.replay_stored_inbound_message_with_preflight(&lease, "wrong-job", baseline.clone(), &proof).await.is_err());
        hook.expect_stanza.store(true, std::sync::atomic::Ordering::Relaxed);
        client.replay_stored_inbound_message_with_preflight(&lease, "job", baseline, &proof).await.unwrap();
    }

    #[test]
    fn sender_distribution_uses_actual_group_and_requires_key() {
        let dm: wacore_binary::Jid = "5511777776666@s.whatsapp.net".parse().unwrap();
        let group: wacore_binary::Jid = "123456789@g.us".parse().unwrap();
        let other: wacore_binary::Jid = "987654321@g.us".parse().unwrap();
        assert_eq!(super::distribution_group(&dm, Some("123456789@g.us"), Some(&[1])).unwrap(), group);
        assert!(super::distribution_group(&group, Some("987654321@g.us"), Some(&[1])).is_err());
        assert!(super::distribution_group(&dm, None, Some(&[1])).is_err());
        assert!(super::distribution_group(&dm, Some("123456789@g.us"), None).is_err());
        assert!(super::distribution_group(&dm, Some("123456789@g.us"), Some(&[])).is_err());
        assert_eq!(super::distribution_group(&other, Some("987654321@g.us"), Some(&[1])).unwrap(), other);
    }

    #[test]
    fn isolated_payload_ordinals_follow_stanza_order_and_reject_unknown() {
        use wacore_binary::{OwnedNodeRef, builder::NodeBuilder};
        let node = NodeBuilder::new("message").children([
            NodeBuilder::new("enc").attr("type", "pkmsg").bytes(vec![1]).build(),
            NodeBuilder::new("enc").attr("type", "msg").bytes(vec![3]).build(),
            NodeBuilder::new("enc").attr("type", "skmsg").bytes(vec![2]).build(),
        ]).build();
        let encoded = wacore_binary::marshal::marshal_ref(&node.as_node_ref()).unwrap();
        let node = OwnedNodeRef::new(encoded[1..].to_vec()).unwrap();
        let (sessions, groups) = super::extract_isolated_payloads(&node, None).unwrap();
        assert_eq!(sessions.iter().map(|p| p.ordinal).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(groups[0].ordinal, 2);

        let node = NodeBuilder::new("message").children([
            NodeBuilder::new("enc").attr("type", "msg").bytes(vec![1]).build(),
            NodeBuilder::new("enc").attr("type", "future").bytes(vec![2]).build(),
        ]).build();
        let encoded = wacore_binary::marshal::marshal_ref(&node.as_node_ref()).unwrap();
        let node = OwnedNodeRef::new(encoded[1..].to_vec()).unwrap();
        assert!(super::extract_isolated_payloads(&node, None).is_err());

        let node = NodeBuilder::new("message").children([
            NodeBuilder::new("enc").attr("type", "skmsg").bytes(vec![1]).build(),
            NodeBuilder::new("enc").attr("type", "msg").bytes(vec![2]).build(),
        ]).build();
        let encoded = wacore_binary::marshal::marshal_ref(&node.as_node_ref()).unwrap();
        let node = OwnedNodeRef::new(encoded[1..].to_vec()).unwrap();
        let (sessions, groups) = super::extract_isolated_payloads(&node, None).unwrap();
        assert_eq!(groups[0].ordinal, 0);
        assert_eq!(sessions[0].ordinal, 1);
    }

    #[test]
    fn encoded_stanza_roundtrip_preserves_attributes_and_ciphertext() {
        use wacore_binary::{OwnedNodeRef, builder::NodeBuilder};
        let node = NodeBuilder::new("message")
            .attr("id", "message-1")
            .attr("from", "15550001111@s.whatsapp.net")
            .children([NodeBuilder::new("enc")
                .attr("type", "pkmsg")
                .attr("v", "2")
                .bytes(vec![0, 1, 2, 255])
                .build()])
            .build();
        let encoded = wacore_binary::marshal::marshal_ref(&node.as_node_ref()).unwrap();
        assert_eq!(encoded.first(), Some(&0));
        let input = OwnedNodeRef::new(encoded[1..].to_vec()).unwrap();
        let stored = super::encode_stanza_tree(&input).unwrap();
        assert_eq!(stored.as_ref(), &encoded[1..], "RAW must preserve the received bytes");
        let restored = OwnedNodeRef::new(stored).unwrap();
        assert_eq!(
            restored.get().attrs().optional_string("id").as_deref(),
            Some("message-1")
        );
        assert_eq!(
            restored.get().attrs().optional_string("from").as_deref(),
            Some("15550001111@s.whatsapp.net")
        );
        let encrypted = restored.get().get_optional_child("enc").unwrap();
        assert_eq!(
            encrypted.attrs().optional_string("type").as_deref(),
            Some("pkmsg")
        );
        assert_eq!(encrypted.attrs().optional_string("v").as_deref(), Some("2"));
        assert_eq!(encrypted.content_bytes(), Some([0, 1, 2, 255].as_slice()));
    }
}
