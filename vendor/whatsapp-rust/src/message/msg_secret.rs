//! Inbound msg-secret capture and secret-encrypted message decryption.

use super::*;

fn stanza_node_path(root: &NodeRef<'_>, target: &NodeRef<'_>) -> Option<Vec<u32>> {
    if std::ptr::eq(root, target) { return Some(Vec::new()); }
    for (index, child) in root.children().unwrap_or_default().iter().enumerate() {
        if let Some(mut path) = stanza_node_path(child, target) {
            path.insert(0, u32::try_from(index).ok()?);
            return Some(path);
        }
    }
    None
}

fn check_replay_content(
    first: &mut Option<Vec<u8>>,
    message: wa::Message,
    bytes: Vec<u8>,
    is_history: bool,
) -> Result<crate::types::durability_hook::ReplayOutputKind, String> {
    use crate::types::durability_hook::ReplayOutputKind;
    let mut message = wacore::messages::unwrap_device_sent(message);
    if is_history {
        let _ = message.protocol_message.take();
        let mut cache = buffa::SizeCache::new();
        if waproto::codec::message_compute_size(&message, &mut cache) != 0 {
            return Err("history payload contains additional content".into());
        }
        return Ok(ReplayOutputKind::History);
    }
    if message.message_context_info.is_unset()
        && wacore::messages::is_sender_key_distribution_only(&mut message)
    { return Ok(ReplayOutputKind::SenderKeyControl); }
    if let Some(previous) = first {
        if previous != &bytes { return Err("multiple distinct contents lack stable message identities".into()); }
        Ok(ReplayOutputKind::Replica { original_path: Vec::new() })
    } else { *first = Some(bytes); Ok(ReplayOutputKind::MessageCandidate) }
}

#[cfg(test)]
mod replay_content_tests {
    use super::{check_replay_content, stanza_node_path};
    use waproto::whatsapp as wa;

    #[test]
    fn encrypted_paths_follow_original_tree_order() {
        use wacore_binary::builder::NodeBuilder;
        let node = NodeBuilder::new("message").children([
            NodeBuilder::new("enc").bytes(vec![1]).build(),
            NodeBuilder::new("participants").children([
                NodeBuilder::new("to").children([
                    NodeBuilder::new("enc").bytes(vec![2]).build(),
                    NodeBuilder::new("enc").bytes(vec![3]).build(),
                ]).build(),
            ]).build(),
        ]).build();
        let root = node.as_node_ref();
        let children = root.children().unwrap();
        assert_eq!(stanza_node_path(&root, &children[0]), Some(vec![0]));
        let nested = children[1].children().unwrap()[0].children().unwrap();
        assert_eq!(stanza_node_path(&root, &nested[0]), Some(vec![1, 0, 0]));
        assert_eq!(stanza_node_path(&root, &nested[1]), Some(vec![1, 0, 1]));
    }

    #[test]
    fn accepts_identical_replicas_and_rejects_distinct_content() {
        use crate::types::durability_hook::ReplayOutputKind;
        let mut first = None;
        let text = wa::Message { conversation: Some("mesma".into()), ..Default::default() };
        assert_eq!(check_replay_content(&mut first, text.clone(), vec![1, 2], false).unwrap(), ReplayOutputKind::MessageCandidate);
        assert_eq!(check_replay_content(&mut first, text.clone(), vec![1, 2], false).unwrap(), ReplayOutputKind::Replica { original_path: Vec::new() });
        assert!(check_replay_content(&mut first, text, vec![1, 3], false).is_err());
    }

    #[test]
    fn history_with_additional_message_remains_pending() {
        use crate::types::durability_hook::ReplayOutputKind;
        let mut first = None;
        assert_eq!(check_replay_content(&mut first, wa::Message::default(), vec![], true).unwrap(), ReplayOutputKind::History);
        let mixed = wa::Message { conversation: Some("não perder".into()), ..Default::default() };
        assert!(check_replay_content(&mut first, mixed, vec![1], true).is_err());
        assert!(first.is_none());
    }

    #[test]
    fn sender_key_with_extra_context_is_not_discarded_as_control() {
        let mut first = Some(vec![9]);
        let message = wa::Message {
            sender_key_distribution_message: buffa::MessageField::some(
                wa::message::SenderKeyDistributionMessage {
                    group_id: Some("123@g.us".into()),
                    axolotl_sender_key_distribution_message: Some(vec![1]),
                },
            ),
            message_context_info: buffa::MessageField::some(wa::MessageContextInfo {
                support_payload: Some("context".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(check_replay_content(&mut first, message, vec![1, 2], false).is_err());
    }
}

impl Client {
    /// Authenticate every bot output under one stanza lease without decoding
    /// its message body. Signal outputs are committed atomically first; a
    /// missing secret, unsupported envelope, or incomplete mixed stanza fails
    /// closed. Caller must durably protect *all* returned outputs before ACK.
    pub async fn stage_raw_bot_stanza_v2(
        self: &Arc<Self>,
        store: Arc<dyn crate::store::signal_overlay::SignalAtomicStore>,
        node: &OwnedNodeRef,
    ) -> Result<(crate::store::signal_overlay::UninterpretedStanzaLease, Vec<String>, crate::types::durability_hook::AtomicRawStanzaEvidence, Vec<crate::types::durability_hook::AtomicRawBotOutput>), String> {
        self.ensure_signal_secret_policy(store.as_ref())?;
        let root = node.get();
        let info = Arc::new(self.parse_message_info(root).await.map_err(|error| error.to_string())?);
        let envelope = crate::store::signal_overlay::SignalStanzaEnvelope {
            identity: crate::store::signal_overlay::SignalStanzaIdentity {
                message_id: info.id.to_string(), chat: info.source.chat.to_string(), sender: info.source.sender.to_string(),
            },
            node_bytes: super::isolated_decrypt::encode_stanza_tree(node)?,
        };
        store.persist_uninterpreted_stanza(envelope.clone()).await?;
        let lease = crate::store::signal_overlay::UninterpretedStanzaLease::acquire(store.clone(), envelope)
            .ok_or("bot stanza is already being processed")?;
        let own_jid = root.get_optional_child("participants").and_then(|_| self.pn());
        let mut bots = Vec::new();
        let mut manifest = Vec::new();
        let mut has_signal = false;
        for (index, enc) in message_enc_nodes_for_device(root, own_jid.as_ref()).enumerate() {
            let ordinal = u32::try_from(index).map_err(|_| "too many encrypted outputs")?;
            let payload = EncPayload::from_owned_node(node, enc).ok_or("unsupported bot stanza output")?;
            let path = stanza_node_path(root, enc).ok_or("encrypted output path unavailable")?;
            manifest.push(crate::types::durability_hook::AtomicRawStanzaOutput {
                path_version: 1, ordinal, path: path.clone(), signal_job_iri: None, is_bot: payload.enc_type.is_bot_secret(),
            });
            if payload.enc_type.is_bot_secret() {
                bots.push((ordinal, path, payload));
            } else {
                has_signal = true;
            }
        }
        if bots.is_empty() { return Err("bot stanza has no bot output".into()); }
        let jobs = if has_signal {
            let result = self.stage_mixed_bot_stanza_v2_with_lease(node, &lease).await?;
            let jobs = match result {
                crate::store::signal_overlay::SignalStanzaResult::Processed { jobs, .. }
                | crate::store::signal_overlay::SignalStanzaResult::Replay { jobs } => jobs,
            };
            self.persist_replay_signal_secrets(store.as_ref(), &info, jobs.iter()).await?;
            jobs
        } else { Vec::new() };
        for job in &jobs {
            let saved = store.load_signal_notification(job).await?;
            let output = manifest.iter_mut().find(|output| output.ordinal == saved.notification.ordinal)
                .ok_or("Signal job ordinal absent from stanza")?;
            if output.is_bot || output.signal_job_iri.is_some() { return Err("Signal job ordinal is ambiguous".into()); }
            output.signal_job_iri = Some(job.clone());
        }
        if manifest.iter().any(|output| !output.is_bot && output.signal_job_iri.is_none()) {
            return Err("Signal output has no durable job".into());
        }
        let mut cursor = None;
        let mut seen = std::collections::BTreeSet::new();
        let mut stanza_record_iri = None;
        loop {
            let (page, next) = store.related_bot_stanzas(lease.identity(), cursor).await?;
            for (iri, candidate) in page {
                if candidate.identity == *lease.identity() && candidate.node_bytes == lease.envelope().node_bytes {
                    if stanza_record_iri.replace(iri).is_some() { return Err("duplicate preserved stanza records".into()); }
                }
            }
            match next {
                Some(next) if seen.insert(next.clone()) => cursor = Some(next),
                Some(_) => return Err("related stanza cursor repeated".into()),
                None => break,
            }
        }
        let evidence = crate::types::durability_hook::AtomicRawStanzaEvidence {
            stanza_record_iri: stanza_record_iri.ok_or("preserved stanza record unavailable")?, outputs: manifest,
        };
        let mut outputs = Vec::with_capacity(bots.len());
        for (ordinal, path, payload) in bots {
            let (plaintext, message_secret) = self.decrypt_msmsg_raw(&info, &payload, true, None).await?;
            outputs.push(crate::types::durability_hook::AtomicRawBotOutput { ordinal, path, plaintext, message_secret });
        }
        Ok((lease, jobs, evidence, outputs))
    }

    /// Retry a locally preserved bot stanza without sending a transport ACK or
    /// NACK. The caller must hold the returned lease while completing the raw record.
    pub async fn replay_preserved_bot_stanza(
        self: &Arc<Self>,
        _store: Arc<dyn crate::store::signal_overlay::SignalAtomicStore>,
        _node_bytes: bytes::Bytes,
    ) -> Result<crate::store::signal_overlay::UninterpretedStanzaLease, String> {
        Err("bot replay requires a durable stanza record".into())
    }

    pub async fn replay_preserved_bot_stanza_guarded(
        self: &Arc<Self>,
        store: Arc<dyn crate::store::signal_overlay::SignalAtomicStore>,
        stanza_record_iri: &str,
        node_bytes: bytes::Bytes,
    ) -> Result<crate::store::signal_overlay::UninterpretedStanzaLease, String> {
        if stanza_record_iri.is_empty() { return Err("bot replay requires a durable stanza record".into()); }
        self.ensure_signal_secret_policy(store.as_ref())?;
        let node = OwnedNodeRef::new(node_bytes.clone()).map_err(|e| e.to_string())?;
        let nr = node.get();
        let info = Arc::new(self.parse_message_info(nr).await.map_err(|e| e.to_string())?);
        let envelope = crate::store::signal_overlay::SignalStanzaEnvelope {
            identity: crate::store::signal_overlay::SignalStanzaIdentity {
                message_id: info.id.to_string(), chat: info.source.chat.to_string(), sender: info.source.sender.to_string(),
            }, node_bytes,
        };
        let own_jid = nr.get_optional_child("participants").and_then(|_| self.pn());
        let mut payloads = Vec::new();
        let mut outputs = Vec::new();
        let mut has_signal = false;
        let mut has_bot = false;
        for (index, enc) in message_enc_nodes_for_device(nr, own_jid.as_ref()).enumerate() {
            let ordinal = u32::try_from(index).map_err(|_| "too many encrypted payloads")?;
            let payload = EncPayload::from_owned_node(&node, enc).ok_or("unsupported bot stanza payload")?;
            outputs.push(crate::types::durability_hook::ReplayStanzaOutput {
                path_version: 1, path: stanza_node_path(nr, enc).ok_or("encrypted node path unavailable")?,
                ordinal, is_bot: payload.enc_type.is_bot_secret(), kind: None, signal_job_iri: None,
            });
            if payload.enc_type.is_bot_secret() {
                has_bot = true;
            } else {
                has_signal = true;
            }
            payloads.push((ordinal, payload));
        }
        if !has_bot { return Err("bot stanza has no payload".into()); }
        let epoch = self.connection_generation.load(Ordering::Acquire);
        let sender_before = self.resolve_msmsg_target_sender(&info).await.ok_or("bot target sender unavailable")?;
        let mut prefetched = std::collections::BTreeMap::new();
        let mut prefetch_error = None;
        for (ordinal, payload) in &payloads {
            if payload.enc_type.is_bot_secret() {
                match self.decrypt_msmsg_payload(&info, payload, false, None).await {
                    Ok(value) => { prefetched.insert(*ordinal, value); }
                    Err(error) => { prefetch_error = Some(error); break; }
                }
            }
        }
        if let Some(error) = prefetch_error {
            if !has_signal { return Err(error); }
            let first_lease = crate::store::signal_overlay::UninterpretedStanzaLease::acquire(store.clone(), envelope.clone())
                .ok_or("bot stanza is already being processed")?;
            if self.connection_generation.load(Ordering::Acquire) != epoch { return Err("bot session changed during secret resolution".into()); }
            let result = self.stage_mixed_bot_stanza(store.clone(), &node).await?;
            let jobs = match result {
                crate::store::signal_overlay::SignalStanzaResult::Processed { jobs, .. }
                | crate::store::signal_overlay::SignalStanzaResult::Replay { jobs } => jobs,
            };
            self.persist_replay_signal_secrets(store.as_ref(), &info, jobs.iter()).await?;
            drop(first_lease);
            prefetched.clear();
            for (ordinal, payload) in &payloads {
                if payload.enc_type.is_bot_secret() {
                    prefetched.insert(*ordinal, self.decrypt_msmsg_payload(&info, payload, false, None).await?);
                }
            }
        }
        if self.connection_generation.load(Ordering::Acquire) != epoch { return Err("bot session changed during secret resolution".into()); }
        let mut related = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut cursors = std::collections::BTreeSet::new();
        let mut cursor = None;
        loop {
            let (page, next) = store.related_bot_stanzas(&envelope.identity, cursor).await?;
            for (record, candidate) in page {
                if !seen.insert(record.clone()) || candidate.identity != envelope.identity { return Err("invalid related bot stanza set".into()); }
                let candidate_node = OwnedNodeRef::new(candidate.node_bytes.clone()).map_err(|e| e.to_string())?;
                let candidate_info = Arc::new(self.parse_message_info(candidate_node.get()).await.map_err(|e| e.to_string())?);
                if candidate_info.id.to_string() != envelope.identity.message_id
                    || candidate_info.source.chat.to_string() != envelope.identity.chat
                    || candidate_info.source.sender.to_string() != envelope.identity.sender
                    || self.resolve_msmsg_target_sender(&candidate_info).await.as_ref() != Some(&sender_before)
                { return Err("related bot stanza identity changed".into()); }
                let own = candidate_node.get().get_optional_child("participants").and_then(|_| self.pn());
                let mut authenticated = Vec::new();
                for enc in message_enc_nodes_for_device(candidate_node.get(), own.as_ref()) {
                    let payload = EncPayload::from_owned_node(&candidate_node, enc).ok_or("unsupported related bot payload")?;
                    if payload.enc_type.is_bot_secret() {
                        let decrypted = self.decrypt_msmsg_payload(&candidate_info, &payload, false, None).await?;
                        let path = stanza_node_path(candidate_node.get(), enc).ok_or("related encrypted node path unavailable")?;
                        authenticated.push((path, payload, decrypted));
                    }
                }
                related.push((record, candidate, candidate_info, authenticated));
            }
            match next {
                Some(next) if cursors.insert(next.clone()) => cursor = Some(next),
                Some(_) => return Err("related bot stanza cursor repeated".into()),
                None => break,
            }
        }
        if !related.iter().any(|(record, candidate, _, _)| record == stanza_record_iri && candidate.node_bytes == envelope.node_bytes) {
            return Err("current bot stanza record is missing or changed".into());
        }
        let lease = crate::store::signal_overlay::UninterpretedStanzaLease::acquire(store.clone(), envelope)
            .ok_or("bot stanza is already being processed")?;
        if self.connection_generation.load(Ordering::Acquire) != epoch
            || self.resolve_msmsg_target_sender(&info).await.as_ref() != Some(&sender_before)
        { return Err("bot session changed during secret resolution".into()); }
        let mut related_proofs = Vec::with_capacity(related.len());
        for (record_iri, candidate, candidate_info, authenticated) in related {
            if self.resolve_msmsg_target_sender(&candidate_info).await.as_ref() != Some(&sender_before) { return Err("related bot target changed".into()); }
            let mut plaintexts = Vec::with_capacity(authenticated.len());
            let mut bot_outputs = Vec::with_capacity(authenticated.len());
            for (path, payload, (original_message, original_plaintext, secret)) in authenticated {
                let (message, plaintext, _) = self.decrypt_msmsg_payload(&candidate_info, &payload, true, Some(&secret)).await?;
                if message != original_message || plaintext != original_plaintext { return Err("related bot plaintext changed".into()); }
                plaintexts.push(plaintext.clone());
                bot_outputs.push(crate::types::durability_hook::AuthenticatedBotOutput { path, plaintext });
            }
            related_proofs.push(crate::types::durability_hook::AuthenticatedBotStanza { record_iri, envelope: candidate, plaintexts, outputs: bot_outputs });
        }
        let mut signal_jobs = std::collections::BTreeMap::new();
        if has_signal {
            let result = self.stage_mixed_bot_stanza(store.clone(), &node).await?;
            let jobs = match result {
                crate::store::signal_overlay::SignalStanzaResult::Processed { jobs, .. }
                | crate::store::signal_overlay::SignalStanzaResult::Replay { jobs } => jobs,
            };
            for job in jobs {
                let notification = store.load_signal_notification(&job).await?;
                if signal_jobs.insert(notification.notification.ordinal, job).is_some() {
                    return Err("duplicate Signal job ordinal".into());
                }
            }
        }
        self.persist_replay_signal_secrets(store.as_ref(), &info, signal_jobs.values()).await?;
        // A stanza ID alone cannot distinguish two different messages. Inspect
        // all plaintexts before dispatch; only byte-identical replicas may use
        // the same existing domain identity.
        let mut first_content: Option<Vec<u8>> = None;
        let mut first_path: Option<Vec<u32>> = None;
        let mut bot_plaintexts = std::collections::BTreeMap::new();
        for (ordinal, payload) in &payloads {
            let (message, bytes, is_history) = if payload.enc_type.is_bot_secret() {
                let (original_message, original_plaintext, secret) = prefetched.get(ordinal).ok_or("bot prefetch missing")?;
                let (message, plaintext, _) = self.decrypt_msmsg_payload(&info, payload, true, Some(secret)).await?;
                if &message != original_message || &plaintext != original_plaintext {
                    return Err("bot payload changed after secret resolution".into());
                }
                bot_plaintexts.insert(*ordinal, (message.clone(), plaintext.clone()));
                (message, plaintext, false)
            } else {
                let job = signal_jobs.get(ordinal).ok_or("Signal payload job missing")?;
                let saved = store.load_signal_notification(job).await?;
                self.validate_stored_inbound(&saved).await?;
                let len = wacore::messages::MessageUtils::unpadded_message_len(
                    &saved.notification.plaintext, saved.notification.padding_version,
                ).map_err(|e| e.to_string())?;
                let bytes = saved.notification.plaintext[..len].to_vec();
                let (message, _) = wacore::messages::decode_plaintext_detached_history_sync(
                    saved.notification.plaintext.to_vec(), saved.notification.padding_version,
                ).map_err(|e| e.to_string())?;
                (message, bytes, saved.notification.kind == crate::store::signal_overlay::SignalEnvelopeKind::History)
            };
            let mut kind = check_replay_content(&mut first_content, message, bytes, is_history)?;
            let output = outputs.iter_mut().find(|output| output.ordinal == *ordinal).ok_or("output path missing")?;
            match &mut kind {
                crate::types::durability_hook::ReplayOutputKind::MessageCandidate => first_path = Some(output.path.clone()),
                crate::types::durability_hook::ReplayOutputKind::Replica { original_path } => *original_path = first_path.clone().ok_or("replica original missing")?,
                crate::types::durability_hook::ReplayOutputKind::SenderKeyControl if output.is_bot => return Err("bot sender-key control is not applied".into()),
                _ => {},
            }
            output.signal_job_iri = signal_jobs.get(ordinal).cloned();
            if !output.is_bot && output.signal_job_iri.is_none() { return Err("Signal output job missing".into()); }
            output.kind = Some(kind);
        }
        let hook = self.isolated_replay_hook.get().ok_or("inbound durability hook is not configured")?;
        for (ordinal, payload) in payloads {
            if self.connection_generation.load(Ordering::Acquire) != epoch
                || self.resolve_msmsg_target_sender(&info).await.as_ref() != Some(&sender_before)
            { return Err("bot session changed before persistence".into()); }
            if payload.enc_type.is_bot_secret() {
                let (message, plaintext) = bot_plaintexts.remove(&ordinal).ok_or("bot plaintext missing")?;
                let item = wacore::types::events::InboundMessage::builder()
                    .message(Arc::new(message)).info(info.clone()).build();
                let current_output = outputs.iter().find(|output| output.ordinal == ordinal && output.is_bot).ok_or("bot output path missing")?;
                let preflight = crate::types::durability_hook::ReplayBotPreflight {
                    lease: &lease, stanza_record_iri, plaintext: &plaintext, related: &related_proofs, outputs: &outputs, current_output,
                };
                hook.on_replay_bot_message(self.clone(), &item, &plaintext, 3, &preflight).await.map_err(|e| e.to_string())?;
            } else {
                let job = signal_jobs.remove(&ordinal).ok_or("Signal payload job missing")?;
                if !store.is_inbound_job_complete(&job).await? {
                    let saved = store.load_signal_notification(&job).await?;
                    self.validate_stored_inbound(&saved).await?;
                    let current_output = outputs.iter().find(|output| output.ordinal == ordinal && !output.is_bot && output.signal_job_iri.as_deref() == Some(job.as_str())).ok_or("mixed Signal output does not match job")?;
                    let preflight = crate::types::durability_hook::ReplayBotPreflight {
                        lease: &lease, stanza_record_iri, plaintext: &saved.notification.plaintext,
                        related: &related_proofs, outputs: &outputs, current_output,
                    };
                    hook.on_replay_mixed_signal(self.clone(), &job, &preflight).await.map_err(|e| e.to_string())?;
                }
                if !store.is_inbound_job_complete(&job).await? {
                    return Err("Signal payload processing is still pending".into());
                }
            }
        }
        if self.connection_generation.load(Ordering::Acquire) != epoch {
            return Err("bot session changed during persistence".into());
        }
        if !signal_jobs.is_empty() { return Err("unexpected Signal payload job".into()); }
        Ok(lease)
    }

    async fn persist_replay_signal_secrets<'a>(
        &self,
        store: &dyn crate::store::signal_overlay::SignalAtomicStore,
        info: &MessageInfo,
        jobs: impl Iterator<Item = &'a String>,
    ) -> Result<(), String> {
        use wacore::proto_helpers::MessageExt;
        let mut entries: std::collections::BTreeMap<(String, String, String), wacore::store::traits::MsgSecretEntry> = std::collections::BTreeMap::new();
        for job in jobs {
            let saved = store.load_signal_notification(job).await?;
            self.validate_stored_inbound(&saved).await?;
            let (message, _) = wacore::messages::decode_plaintext_detached_history_sync(
                saved.notification.plaintext.to_vec(), saved.notification.padding_version,
            ).map_err(|error| error.to_string())?;
            let message = wacore::messages::unwrap_device_sent(message);
            let Some(secret) = message.message_context_info.as_option().and_then(|ctx| ctx.message_secret.as_deref()) else { continue; };
            if message.is_forwarded() { continue; }
            if !self.cache_config.msg_secret_policy.persists() { continue; }
            let class = wacore::msg_secret::classify(&message, info.source.chat.is_bot());
            let timestamp = u64::try_from(info.timestamp.timestamp()).ok();
            let primary = self.build_msg_secret_entry(&info.source.chat, &info.source.sender, &info.id, secret, class, timestamp)
                .ok_or("message secret cannot be retained safely")?;
            let mut candidates = vec![primary];
            if info.source.chat.is_bot()
                && let Some(sender) = self.dm_sender_identity_for(&info.source.chat).await
                && sender.to_non_ad() != info.source.sender.to_non_ad()
            {
                candidates.push(self.build_msg_secret_entry(&info.source.chat, &sender, &info.id, secret, class, timestamp)
                    .ok_or("message secret alias cannot be retained safely")?);
            }
            for entry in candidates {
                let key = (entry.chat.to_string(), entry.sender.to_string(), entry.msg_id.to_string());
                if let Some(previous) = entries.get(&key) && previous.secret != entry.secret {
                    return Err("conflicting message secrets in stanza".into());
                }
                entries.insert(key, entry);
            }
        }
        if !entries.is_empty() { store.put_msg_secrets_if_absent_or_equal(entries.into_values().collect()).await?; }
        Ok(())
    }

    /// Capture embedded `MessageContextInfo.message_secret` for add-on
    /// decrypts. Bot DMs keep the legacy LID key as a second entry.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.capture_secret", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(crate) async fn maybe_capture_inbound_msg_secret(
        self: &Arc<Self>,
        msg: &wa::Message,
        info: &Arc<MessageInfo>,
    ) {
        use wacore::proto_helpers::MessageExt;

        let mci = msg.message_context_info.as_option();
        let Some(secret_bytes) = mci.and_then(|m| m.message_secret.as_deref()) else {
            return;
        };
        if msg.is_forwarded() {
            return;
        }

        let policy = self.cache_config.msg_secret_policy;
        if !policy.persists() {
            return;
        }
        let chat_is_bot = info.source.chat.is_bot();
        // BotOnly enforcement lives in build_msg_secret_entry (the chokepoint),
        // which keys off the classified bot context including group bot prompts.
        let class = wacore::msg_secret::classify(msg, chat_is_bot);
        let message_ts = u64::try_from(info.timestamp.timestamp()).ok();

        let primary = self.build_msg_secret_entry(
            &info.source.chat,
            &info.source.sender,
            &info.id,
            secret_bytes,
            class,
            message_ts,
        );
        // The bot-DM LID key is the only alias a capture ever adds, so a plain
        // chat writes exactly one row. Deciding that before touching a Vec keeps
        // the common capture off the batch allocation entirely.
        let mut bot_alias = None;
        if chat_is_bot
            && let Some(sender) = self.dm_sender_identity_for(&info.source.chat).await
            && sender.to_non_ad() != info.source.sender.to_non_ad()
        {
            bot_alias = self.build_msg_secret_entry(
                &info.source.chat,
                &sender,
                &info.id,
                secret_bytes,
                class,
                message_ts,
            );
        }

        match (primary, bot_alias) {
            // Both aliases go out in one batch so a partial write can't leave
            // only one of them stored.
            (Some(primary), Some(alias)) => {
                self.persist_msg_secret_entries(vec![primary, alias]).await
            }
            (Some(entry), None) | (None, Some(entry)) => {
                self.msg_secret_buffer.queue_one(entry).await
            }
            (None, None) => {}
        }
    }

    /// Build one retention entry, applying the policy gates and computing the
    /// per-row deadline. Returns `None` when the policy skips this write (not
    /// persisting, or `BotOnly` and the class isn't `Bot`) or the secret isn't
    /// 32 bytes. Pure (no I/O) so callers can batch several aliases atomically.
    fn build_msg_secret_entry(
        &self,
        chat: &Jid,
        sender: &Jid,
        msg_id: &str,
        secret_bytes: &[u8],
        class: wacore::msg_secret::RetentionClass,
        message_ts: Option<u64>,
    ) -> Option<wacore::store::traits::MsgSecretEntry> {
        const SECRET_LEN: usize = wacore::reporting_token::MESSAGE_SECRET_SIZE;
        let secret = <&[u8; SECRET_LEN]>::try_from(secret_bytes).ok()?;
        let policy = self.cache_config.msg_secret_policy;
        if !policy.persists() {
            return None;
        }
        // Single chokepoint for the BotOnly invariant: only bot-context secrets
        // (class == Bot) are persisted, no matter which write path got here.
        if policy.bot_only() && class != wacore::msg_secret::RetentionClass::Bot {
            return None;
        }
        let expires_at = wacore::msg_secret::expires_at(
            policy,
            &self.cache_config.msg_secret_retention,
            class,
            message_ts,
            wacore::time::now_secs(),
        );
        Some(wacore::store::traits::MsgSecretEntry::new(
            chat,
            sender,
            msg_id,
            *secret,
            expires_at,
            message_ts.and_then(|t| i64::try_from(t).ok()).unwrap_or(0),
        ))
    }

    /// Queue a batch of secret aliases on the write-behind buffer: immediately
    /// visible to lookups, durably written off the receive lane in one batched
    /// upsert (a multi-alias capture still lands in a single batch).
    async fn persist_msg_secret_entries(
        &self,
        entries: Vec<wacore::store::traits::MsgSecretEntry>,
    ) {
        self.msg_secret_buffer.queue(entries).await;
    }

    async fn own_jid_for_secret_encrypted(&self, info: &MessageInfo) -> Option<Jid> {
        use wacore::types::message::AddressingMode;

        if info.source.is_from_me {
            return Some(info.source.sender.to_non_ad());
        }

        match info.source.addressing_mode {
            Some(AddressingMode::Lid) => match self.lid() {
                Some(jid) => Some(jid),
                None => self.pn(),
            },
            Some(AddressingMode::Pn) => match self.pn() {
                Some(jid) => Some(jid),
                None => self.lid(),
            },
            None if info.source.sender.is_lid() || info.source.chat.is_lid() => match self.lid() {
                Some(jid) => Some(jid),
                None => self.pn(),
            },
            None => match self.pn() {
                Some(jid) => Some(jid),
                None => self.lid(),
            },
        }
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.decrypt_secret", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), msg_id = %info.id)))]
    pub(crate) async fn maybe_decrypt_secret_encrypted_message(
        self: &Arc<Self>,
        msg: &wa::Message,
        info: &Arc<MessageInfo>,
    ) -> Option<wa::Message> {
        use crate::features::message_edit::{self, SecretEncKind};

        let env = message_edit::extract_secret_encrypted(msg)?;
        let target_id = env.target_id()?;

        let my_jid = self.own_jid_for_secret_encrypted(info).await?;
        let original_sender = match env.original_sender_for_dispatch(
            info.source.is_from_me,
            &info.source.sender,
            &my_jid,
        ) {
            Ok(jid) => jid,
            Err(_) => return None,
        };

        let backend = self.persistence_manager.backend();
        let chat_for_lookup = info.source.chat.to_non_ad_string();
        let original_sender_str = original_sender.to_non_ad_string();
        let fallback_original_sender = self
            .alternate_msg_secret_jid(&backend, &original_sender)
            .await
            .unwrap_or_default();

        // Look up the secret AND the parent's event time (for the edit window
        // check below): write-behind buffer first (a not-yet-flushed capture
        // from this very lane), then the store; primary sender, then the
        // LID/PN alternate.
        let buffered = self
            .msg_secret_buffer
            .lookup(&chat_for_lookup, &original_sender_str, target_id)
            .or_else(|| {
                fallback_original_sender.as_ref().and_then(|alt| {
                    self.msg_secret_buffer.lookup(
                        &chat_for_lookup,
                        &alt.to_non_ad_string(),
                        target_id,
                    )
                })
            });
        let store_secret = match buffered {
            Some(found) => Some(found),
            None => match backend
                .get_msg_secret_with_ts(&chat_for_lookup, &original_sender_str, target_id)
                .await
            {
                Ok(Some(found)) => Some(found),
                Ok(None) => match fallback_original_sender.as_ref() {
                    Some(alt) => {
                        let alt_str = alt.to_non_ad_string();
                        match backend
                            .get_msg_secret_with_ts(&chat_for_lookup, &alt_str, target_id)
                            .await
                        {
                            Ok(found) => found,
                            Err(e) => {
                                log::warn!(
                                    "[msg:{}] secret_encrypted_message alternate secret lookup failed: {e:?}",
                                    info.id
                                );
                                None
                            }
                        }
                    }
                    None => None,
                },
                Err(e) => {
                    log::warn!(
                        "[msg:{}] backend error reading secret_encrypted_message secret: {e:?}",
                        info.id
                    );
                    None
                }
            },
        };
        // On a total store miss, ask the app-supplied resolver (if any) for the
        // parent secret. This is what lets the Disabled policy still decrypt. The
        // resolver carries no parent timestamp, so parent_ts stays 0 (unknown).
        let (secret, parent_ts) = match store_secret {
            Some((secret, ts)) => (secret, ts),
            None => {
                let alternate = fallback_original_sender
                    .as_ref()
                    .map(|j| j.to_non_ad_string());
                match self
                    .resolve_msg_secret_via_app(
                        &chat_for_lookup,
                        &original_sender_str,
                        alternate.as_deref(),
                        target_id,
                    )
                    .await
                {
                    Some(secret) => (secret, 0),
                    None => return None,
                }
            }
        };

        let fallback_editor = match info.source.sender_alt.clone() {
            Some(jid) => Some(jid),
            None => self
                .alternate_msg_secret_jid(&backend, &info.source.sender)
                .await
                .unwrap_or_default(),
        };

        let mut inner = match message_edit::decrypt_secret_encrypted(
            env.enc_payload,
            env.enc_iv,
            &secret,
            env.kind,
            target_id,
            &original_sender,
            &info.source.sender,
        ) {
            Ok(inner) => inner,
            Err(primary_err) => {
                let mut last_err = primary_err;
                let mut decrypted = None;

                if let Some(fallback_original) = fallback_original_sender.as_ref() {
                    match message_edit::decrypt_secret_encrypted(
                        env.enc_payload,
                        env.enc_iv,
                        &secret,
                        env.kind,
                        target_id,
                        fallback_original,
                        &info.source.sender,
                    ) {
                        Ok(inner) => decrypted = Some(inner),
                        Err(e) => last_err = e,
                    }
                }

                if decrypted.is_none()
                    && let Some(fallback_editor) = fallback_editor.as_ref()
                {
                    match message_edit::decrypt_secret_encrypted(
                        env.enc_payload,
                        env.enc_iv,
                        &secret,
                        env.kind,
                        target_id,
                        &original_sender,
                        fallback_editor,
                    ) {
                        Ok(inner) => decrypted = Some(inner),
                        Err(e) => last_err = e,
                    }
                }

                if decrypted.is_none()
                    && let (Some(fallback_original), Some(fallback_editor)) =
                        (fallback_original_sender.as_ref(), fallback_editor.as_ref())
                {
                    match message_edit::decrypt_secret_encrypted(
                        env.enc_payload,
                        env.enc_iv,
                        &secret,
                        env.kind,
                        target_id,
                        fallback_original,
                        fallback_editor,
                    ) {
                        Ok(inner) => decrypted = Some(inner),
                        Err(e) => last_err = e,
                    }
                }

                match decrypted {
                    Some(inner) => inner,
                    None => {
                        log::warn!(
                            "[msg:{}] secret_encrypted_message {:?} decrypt failed: {last_err:?}",
                            info.id,
                            env.kind
                        );
                        return None;
                    }
                }
            }
        };

        // The reaction plaintext carries only text + timestamp; the target key
        // lives in the envelope, so the surfaced plaintext-shape reaction gets
        // it from there (parity with a plaintext reaction_message).
        if env.kind == SecretEncKind::EncReaction
            && let Some(rm) = inner.reaction_message.as_option_mut()
            && rm.key.is_unset()
        {
            rm.key = buffa::MessageField::some(env.target_message_key.clone());
        }

        // A comment's own messageSecret rides the OUTER envelope (WA Web puts
        // it on the comment msgData), which substitution would drop. Carry it
        // onto the dispatched body (merging into an existing secret-less inner
        // context) so app-managed secret storage (Disabled policy) can still
        // learn it for add-ons targeting the comment.
        if env.kind == SecretEncKind::EncComment
            && let Some(outer_secret) = msg
                .message_context_info
                .as_option()
                .and_then(|m| m.message_secret.as_ref())
        {
            let inner_mci = inner.message_context_info.get_or_insert_default();
            if inner_mci.message_secret.is_none() {
                inner_mci.message_secret = Some(outer_secret.clone());
            }
        }

        // Mirror WA Web `ProcessEditProtocolMsgs`: drop a MESSAGE_EDIT authored
        // outside the parent's edit-processing window (editTs >= parentTs + 20m).
        // The check is on authored time, not "now", so a validly-authored edit
        // still applies after an offline delivery gap. Only enforceable when we
        // know the parent's event time; resolver-supplied secrets carry none
        // (parent_ts == 0), so we stay permissive there.
        if env.kind == SecretEncKind::MessageEdit && parent_ts > 0 {
            let edit_ts = info.timestamp.timestamp();
            if edit_ts >= parent_ts + wacore::msg_secret::EDIT_PROCESSING_WINDOW_SECS {
                log::debug!(
                    "[msg:{}] secret edit authored outside the {}s window (editTs={edit_ts}, parentTs={parent_ts}); dropping",
                    info.id,
                    wacore::msg_secret::EDIT_PROCESSING_WINDOW_SECS
                );
                return None;
            }
        }

        if let Some(secret_bytes) = inner
            .message_context_info
            .as_option()
            .and_then(|m| m.message_secret.as_deref())
        {
            // The re-persisted secret keys the NEXT add-on. For the edit/poll
            // kinds the inner message IS the parent (same id, same author), so
            // it re-keys the parent. A comment is a NEW message: its secret
            // keys add-ons on the COMMENT itself, so it is stored under the
            // envelope's own id and sender, never the parent's.
            let (persist_id, persist_sender, persist_alt, class) = match env.kind {
                SecretEncKind::MessageEdit => (
                    target_id,
                    &original_sender,
                    fallback_original_sender.as_ref(),
                    wacore::msg_secret::RetentionClass::Text,
                ),
                SecretEncKind::EncComment => (
                    info.id.as_str(),
                    &info.source.sender,
                    fallback_editor.as_ref(),
                    wacore::msg_secret::RetentionClass::Text,
                ),
                _ => (
                    target_id,
                    &original_sender,
                    fallback_original_sender.as_ref(),
                    wacore::msg_secret::RetentionClass::PollEvent,
                ),
            };
            let message_ts = if parent_ts > 0 && env.kind != SecretEncKind::EncComment {
                u64::try_from(parent_ts).ok()
            } else {
                u64::try_from(info.timestamp.timestamp()).ok()
            };
            // Primary + LID/PN alternate in one batch so both survive together.
            let mut entries = Vec::with_capacity(2);
            if let Some(entry) = self.build_msg_secret_entry(
                &info.source.chat,
                persist_sender,
                persist_id,
                secret_bytes,
                class,
                message_ts,
            ) {
                entries.push(entry);
            }
            if let Some(alternate_sender) = persist_alt
                && let Some(entry) = self.build_msg_secret_entry(
                    &info.source.chat,
                    alternate_sender,
                    persist_id,
                    secret_bytes,
                    class,
                    message_ts,
                )
            {
                entries.push(entry);
            }
            self.persist_msg_secret_entries(entries).await;
        }

        if env.kind != SecretEncKind::MessageEdit {
            return Some(inner);
        }

        match message_edit::rewrap_as_legacy_edit(inner) {
            Some(rewrapped) => Some(rewrapped),
            None => {
                log::warn!(
                    "[msg:{}] decrypted MESSAGE_EDIT missing protocol_message.edited_message",
                    info.id
                );
                None
            }
        }
    }

    /// Decrypt and dispatch a `<enc type="msmsg">` bot reply. Looks up the
    /// outbound `messageSecret` we persisted at send time and runs the
    /// dual-HKDF + AES-GCM open from [`wacore::bot_message`]. Failures
    /// (missing secret, GCM tag fail, malformed proto) nack with code 495.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.recv.msmsg", level = "debug", skip_all, fields(chat = %info.source.chat.observe(), sender = %info.source.sender.observe(), msg_id = %info.id)))]
    pub(crate) async fn handle_msmsg_payload_with_gate(
        self: &Arc<Self>, info: &Arc<MessageInfo>, payload: EncPayload,
        gate: Option<Arc<stanza_ack::StanzaAckGate>>,
    ) {
        match self.decrypt_msmsg_payload(info, &payload, false, None).await {
            Ok((msg, plaintext, _)) => {
                let Some(hook) = self.isolated_replay_hook.get() else {
                    if let Some(gate) = &gate { gate.fail(); }
                    return;
                };
                let item = wacore::types::events::InboundMessage::builder()
                    .message(Arc::new(msg.clone())).info(info.clone()).build();
                if let Err(error) = hook.on_raw_message(self.clone(), &item, &plaintext, 3).await {
                    log::warn!("[msg:{}] bot persistence failed: {error}", info.id);
                    if let Some(gate) = &gate { gate.fail(); }
                    return;
                }
                self.dispatch_parsed_message_with_gate(msg, info, false, gate).await;
            }
            Err(error) => {
                log::warn!("[msg:{}] bot message remains pending: {error}", info.id);
                if let Some(gate) = &gate { gate.fail(); }
            }
        }
    }

    pub(super) async fn decrypt_msmsg_payload(
        self: &Arc<Self>, info: &Arc<MessageInfo>, payload: &EncPayload, local_only: bool, prefetched_secret: Option<&[u8]>,
    ) -> Result<(wa::Message, Vec<u8>, Vec<u8>), String> {
        let (plaintext, secret) = self.decrypt_msmsg_raw(info, payload, local_only, prefetched_secret).await?;
        let msg = waproto::codec::message_decode(plaintext.as_slice()).map_err(|error| {
            log::warn!("[msg:{}] msmsg plaintext is not a Message proto: {error:?}", info.id);
            "invalid bot plaintext".to_string()
        })?;
        Ok((msg, plaintext, secret))
    }

    /// Authenticate the bot ciphertext and return its original plaintext
    /// without requiring this SDK version to understand its message schema.
    /// The caller must protect plaintext and secret and keep failures unacked.
    pub(super) async fn decrypt_msmsg_raw(
        self: &Arc<Self>, info: &Arc<MessageInfo>, payload: &EncPayload, local_only: bool, prefetched_secret: Option<&[u8]>,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        use wacore::bot_message::{BotMessageContext, decrypt_bot_message};

        let ms_msg = match waproto::codec::message_secret_message_decode(&payload.ciphertext) {
            Ok(m) => m,
            Err(e) => {
                log::warn!(
                    "[msg:{}] failed to decode MessageSecretMessage: {e:?}",
                    info.id
                );
                return Err("invalid bot envelope".into());
            }
        };
        let (Some(enc_iv), Some(enc_payload)) =
            (ms_msg.enc_iv.as_deref(), ms_msg.enc_payload.as_deref())
        else {
            log::warn!(
                "[msg:{}] MessageSecretMessage missing enc_iv/enc_payload",
                info.id
            );
            return Err("bot envelope missing encrypted fields".into());
        };

        // Target sender (us): meta echoes our LID/PN. Falls back to our LID
        // when sender is on the bot server, our PN otherwise (whatsmeow
        // `decryptBotMessage`).
        let target_sender = match self.resolve_msmsg_target_sender(info).await {
            Some(j) => j,
            None => {
                log::warn!("[msg:{}] msmsg: no target_sender resolvable", info.id);
                return Err("bot target sender unavailable".into());
            }
        };

        // Chat scope for the secret lookup: prefer <meta target_chat_jid>;
        // fall back to the stanza's chat (matches WA Web `decryptMsmsgBotMessage`).
        let chat_for_lookup = info
            .meta_info
            .target_chat
            .as_ref()
            .unwrap_or(&info.source.chat)
            .to_non_ad()
            .to_string();
        let target_sender_str = target_sender.to_non_ad_string();

        // The id used for the SECRET LOOKUP is `meta.target_id` (our outbound
        // id); the id used as HKDF input is the bot reply id (or
        // `bot_info.edit_target_id` when the bot is editing a prior reply).
        let target_id = match info.meta_info.target_id.as_deref() {
            Some(id) => id,
            None => {
                log::warn!(
                    "[msg:{}] msmsg: <meta> missing target_id; cannot look up secret",
                    info.id
                );
                return Err("bot target message unavailable".into());
            }
        };

        // Mirror WA Web `C()` in `WAWebBotMessageSecret.js`: primary lookup
        // plus an alternate (PN ↔ LID swap via lid_pn_mapping) so a row
        // stored under one identity family is still found if `<meta
        // target_sender_jid>` echoes the other. Covers LID migration windows
        // and asymmetric outbound/inbound identities.
        let backend = self.persistence_manager.backend();
        // Store lookup: primary, then the LID/PN alternate. A backend error is
        // logged and treated as a miss (not a hard nack) so the resolver still
        // gets a chance — mirrors the secret-encrypted edit path.
        let buffered = prefetched_secret.map(|secret| secret.to_vec()).or_else(|| self
            .msg_secret_buffer
            .lookup(&chat_for_lookup, &target_sender_str, target_id)
            .map(|(secret, _)| secret));
        let store_secret = match buffered {
            Some(s) => Some(s),
            None => match backend
                .get_msg_secret(&chat_for_lookup, &target_sender_str, target_id)
                .await
            {
                Ok(Some(s)) => Some(s),
                Ok(None) => match self
                    .alternate_msg_secret_lookup(
                        &backend,
                        &chat_for_lookup,
                        &target_sender,
                        target_id,
                    )
                    .await
                {
                    Ok(found) => found,
                    Err(e) => {
                        log::warn!("[msg:{}] msmsg: alternate lookup failed: {e:?}", info.id);
                        None
                    }
                },
                Err(e) => {
                    log::warn!(
                        "[msg:{}] backend error reading message_secret: {e:?}",
                        info.id
                    );
                    None
                }
            },
        };
        let secret = match store_secret {
            Some(s) => s,
            None => {
                if local_only { return Err("bot message secret unavailable locally".into()); }
                let alternate = self
                    .alternate_msg_secret_jid(&backend, &target_sender)
                    .await
                    .ok()
                    .flatten()
                    .map(|j| j.to_non_ad_string());
                match self
                    .resolve_msg_secret_via_app(
                        &chat_for_lookup,
                        &target_sender_str,
                        alternate.as_deref(),
                        target_id,
                    )
                    .await
                {
                    Some(s) => s,
                    None => {
                        // For a group bot invocation initiated by our PRIMARY
                        // device, the messageSecret lives in the bot-addressed
                        // copy the primary sent directly to the bot — it is NOT
                        // mirrored to companions in the group skmsg. So a
                        // companion legitimately never holds the secret. Keep
                        // the durable stanza pending until it can be recovered.
                        log::log!(
                            if info.source.is_group {
                                log::Level::Debug
                            } else {
                                log::Level::Warn
                            },
                            "[msg:{}] msmsg: no message_secret stored for target_id={target_id} (primary or alternate)",
                            info.id
                        );
                        return Err("bot message secret unavailable".into());
                    }
                }
            }
        };

        let bot_user_jid = info.source.sender.to_non_ad_string();
        // WA Web `decryptMsmsgBotMessage` dispatches on `isFbidBot()`:
        //   * fbid path pre-resolves to `edit_target_id` for INNER/LAST edits,
        //     `externalId` (info.id) otherwise. Single AES-GCM attempt.
        //   * regular path tries `externalId` first, falls back to
        //     `edit_target_id` on AES-GCM failure.
        // We don't have `isFbidBot()` detection; instead, we unify the two as
        // try-then-fallback with the fbid-style id as primary. That's a strict
        // superset: for INNER/LAST it usually succeeds on the first try (fbid
        // outcome); for any other case primary is `info.id` so we mirror the
        // regular path's first attempt. The fallback is only attempted if
        // `bot_info.edit_target_id` is present.
        let info_id = info.id.as_str();
        let primary_msg_id = info
            .bot_info
            .as_ref()
            .filter(|bi| {
                matches!(
                    bi.edit_type,
                    Some(
                        crate::types::message::BotEditType::Inner
                            | crate::types::message::BotEditType::Last
                    )
                )
            })
            .and_then(|bi| bi.edit_target_id.as_deref())
            .unwrap_or(info_id);
        let fallback_msg_id = if primary_msg_id == info_id {
            info.bot_info
                .as_ref()
                .and_then(|bi| bi.edit_target_id.as_deref())
        } else {
            Some(info_id)
        }
        .filter(|fb| *fb != primary_msg_id);

        let attempt = |msg_id: &str| {
            let ctx = BotMessageContext {
                msg_id,
                target_sender_user_jid: &target_sender_str,
                bot_user_jid: &bot_user_jid,
            };
            decrypt_bot_message(&secret, enc_iv, enc_payload, &ctx)
        };

        let plaintext = match attempt(primary_msg_id) {
            Ok(p) => p,
            Err(primary_err) => match fallback_msg_id {
                Some(fb) => match attempt(fb) {
                    Ok(p) => p,
                    Err(fallback_err) => {
                        log::warn!(
                            "[msg:{}] msmsg AES-GCM open failed both attempts (primary={primary_err:?}, fallback={fallback_err:?})",
                            info.id
                        );
                        return Err("bot message decryption failed".into());
                    }
                },
                None => {
                    log::warn!(
                        "[msg:{}] msmsg AES-GCM open failed and no fallback msg_id: {primary_err:?}",
                        info.id
                    );
                    return Err("bot message decryption failed".into());
                }
            },
        };

        log::info!(
            "[msg:{}] Successfully decrypted msmsg bot reply from {}",
            info.id,
            info.source.sender.observe()
        );
        Ok((plaintext, secret))
    }

    /// Resolve `target_sender` for a msmsg stanza: echo from `<meta>` when
    /// present, else fall back to our LID (sender on bot server) or PN.
    async fn resolve_msmsg_target_sender(&self, info: &Arc<MessageInfo>) -> Option<Jid> {
        if let Some(ts) = info.meta_info.target_sender.as_ref() {
            return Some(ts.clone());
        }
        if info.source.sender.server == wacore_binary::Server::Bot {
            self.lid()
        } else {
            self.pn()
        }
    }

    /// Second-chance lookup with the alternate identity family. Mirrors
    /// `WAWebLidMigrationUtils.getAlternateMsgKey`: swap PN ↔ LID via the
    /// `lid_pn_mapping` store and retry. Returns `Ok(None)` when no mapping
    /// is known or the alternate row is absent — the caller treats that as
    /// a terminal miss.
    pub(crate) async fn alternate_msg_secret_jid(
        &self,
        backend: &Arc<dyn crate::store::traits::Backend>,
        primary_sender: &Jid,
    ) -> Result<Option<Jid>, crate::store::error::StoreError> {
        let alternate = match primary_sender.server {
            wacore_binary::Server::Lid => backend
                .get_lid_mapping(&primary_sender.user)
                .await?
                .map(|m| Jid::new(m.phone_number, wacore_binary::Server::Pn)),
            wacore_binary::Server::Pn => backend
                .get_pn_mapping(&primary_sender.user)
                .await?
                .map(|m| Jid::new(m.lid, wacore_binary::Server::Lid)),
            _ => None,
        };
        Ok(alternate)
    }

    async fn alternate_msg_secret_lookup(
        &self,
        backend: &Arc<dyn crate::store::traits::Backend>,
        chat_for_lookup: &str,
        primary_sender: &Jid,
        target_id: &str,
    ) -> Result<Option<Vec<u8>>, crate::store::error::StoreError> {
        let Some(alternate) = self
            .alternate_msg_secret_jid(backend, primary_sender)
            .await?
        else {
            return Ok(None);
        };
        let alternate_str = alternate.to_non_ad_string();
        if let Some((secret, _)) =
            self.msg_secret_buffer
                .lookup(chat_for_lookup, &alternate_str, target_id)
        {
            return Ok(Some(secret));
        }
        backend
            .get_msg_secret(chat_for_lookup, &alternate_str, target_id)
            .await
    }

    /// Resolve the parent message's author and `messageSecret` for an OUTGOING
    /// addon (CAG reaction/comment). The author comes from the target key
    /// (`participant`, else ourselves for `from_me`); the secret is looked up
    /// under the author, then the LID/PN alternate, then the app resolver.
    pub(crate) async fn resolve_outgoing_addon_parent(
        &self,
        chat: &Jid,
        target_key: &wa::MessageKey,
    ) -> Result<(Jid, Vec<u8>), crate::send::SendError> {
        use crate::send::SendError;
        use wacore_binary::JidExt;

        let target_id = target_key
            .id
            .as_deref()
            .ok_or_else(|| SendError::InvalidRequest("target message key missing id".into()))?;
        let author: Jid = if let Some(p) = target_key.participant.as_deref() {
            p.parse().map_err(|e| {
                SendError::InvalidRequest(format!("invalid participant in target key: {e}"))
            })?
        } else if target_key.from_me == Some(true) {
            self.addon_self_jid_for_chat(chat)
                .await
                .ok_or(SendError::NotLoggedIn)?
        } else if chat.is_group() {
            // For group parents remote_jid is the group, not the author, so it
            // can't identify the sender whose messageSecret we need.
            return Err(SendError::InvalidRequest(
                "target message key missing participant for group parent".into(),
            ));
        } else {
            target_key
                .remote_jid
                .as_deref()
                .ok_or_else(|| {
                    SendError::InvalidRequest(
                        "target message key missing participant and remote_jid".into(),
                    )
                })?
                .parse()
                .map_err(|e| {
                    SendError::InvalidRequest(format!("invalid remote_jid in target key: {e}"))
                })?
        };

        let backend = self.persistence_manager.backend();
        let chat_str = chat.to_non_ad_string();
        let author_str = author.to_non_ad_string();
        let buffered = self
            .msg_secret_buffer
            .lookup(&chat_str, &author_str, target_id)
            .map(|(secret, _)| secret);
        let secret = match buffered {
            Some(s) => Some(s),
            None => match backend
                .get_msg_secret(&chat_str, &author_str, target_id)
                .await
            {
                Ok(Some(s)) => Some(s),
                Ok(None) => self
                    .alternate_msg_secret_lookup(&backend, &chat_str, &author, target_id)
                    .await
                    .unwrap_or(None),
                Err(e) => {
                    log::warn!("backend error reading message_secret for addon send: {e:?}");
                    None
                }
            },
        };
        let secret = match secret {
            Some(s) => s,
            None => {
                let alternate = self
                    .alternate_msg_secret_jid(&backend, &author)
                    .await
                    .ok()
                    .flatten()
                    .map(|j| j.to_non_ad_string());
                self.resolve_msg_secret_via_app(
                    &chat_str,
                    &author_str,
                    alternate.as_deref(),
                    target_id,
                )
                .await
                .ok_or_else(|| {
                    SendError::InvalidRequest(format!(
                        "no messageSecret stored for target {target_id}; the parent \
                         message was not captured (received before this session, or \
                         msg_secret_policy disabled without a resolver)"
                    ))
                })?
            }
        };
        Ok((author, secret))
    }

    /// Our own JID in the namespace the chat addresses us under: the group's
    /// addressing mode for groups (outbound group secrets are persisted under
    /// the group sender identity), the peer's namespace for DMs.
    pub(crate) async fn addon_self_jid_for_chat(&self, chat: &Jid) -> Option<Jid> {
        use wacore_binary::JidExt;
        if chat.is_group() {
            let lid_mode = match self.groups().query_info(chat).await {
                Ok(info) => info.addressing_mode == wacore::types::message::AddressingMode::Lid,
                Err(e) => {
                    log::warn!("addon self identity: group info lookup failed: {e:?}");
                    false
                }
            };
            return if lid_mode {
                self.lid().or_else(|| self.pn())
            } else {
                self.pn().or_else(|| self.lid())
            }
            .map(|j| j.to_non_ad());
        }
        self.addon_self_jid(chat)
    }

    /// Our own JID in the namespace matching `reference` (the parent author or
    /// chat addressing): LID identities key the HKDF of LID-addressed addons.
    pub(crate) fn addon_self_jid(&self, reference: &Jid) -> Option<Jid> {
        if reference.is_lid() {
            self.lid().or_else(|| self.pn())
        } else {
            self.pn().or_else(|| self.lid())
        }
        .map(|j| j.to_non_ad())
    }

    /// On a total store miss, consult the app-supplied resolver for the parent
    /// secret, trying the primary then the LID/PN alternate sender. Bounded by a
    /// timeout because it runs inside the per-chat receive lane, so a slow app
    /// callback degrades to a miss instead of stalling the chat.
    pub(crate) async fn resolve_msg_secret_via_app(
        &self,
        chat: &str,
        primary_sender: &str,
        alternate_sender: Option<&str>,
        msg_id: &str,
    ) -> Option<Vec<u8>> {
        let resolver = self.cache_config.original_message_resolver.as_ref()?;
        let lookup = async {
            if let Some(secret) = resolver
                .resolve_msg_secret(chat, primary_sender, msg_id)
                .await
            {
                return Some(secret);
            }
            if let Some(alt) = alternate_sender
                && alt != primary_sender
                && let Some(secret) = resolver.resolve_msg_secret(chat, alt, msg_id).await
            {
                return Some(secret);
            }
            None
        };
        match wacore::runtime::timeout(
            &*self.runtime,
            self.cache_config.msg_secret_resolver_timeout,
            lookup,
        )
        .await
        {
            Ok(Some(secret)) => Some(secret.to_vec()),
            Ok(None) => None,
            Err(_) => {
                log::warn!("[msg:{msg_id}] original_message_resolver timed out");
                None
            }
        }
    }
}
