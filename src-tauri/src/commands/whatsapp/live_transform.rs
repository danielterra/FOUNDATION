use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use whatsapp_rust::prelude::MessageExt;
#[cfg(any())]
use whatsapp_rust::wacore::{messages::MessageUtils, types::events::InboundMessage};
use whatsapp_rust::waproto::{protobuf::Message as _, whatsapp as wa};

use crate::owl::DbExecutor;
use crate::whatsapp_store::{
    self as store, HistoryEventData, HistoryEventKey, OntologyWhatsAppBackend,
};

use super::history_transform::{is_operational_message, reaction_target};
use super::WhatsAppClientExt;

static INVALID_STANZA_ROOT_LOG_BUDGET: AtomicUsize = AtomicUsize::new(10);
const LIVE_RAW_DELTA_GROUP_LIMIT: usize = 4_096;

pub(super) struct LiveTransform<'a> {
    pub(super) executor: &'a DbExecutor,
    pub(super) backend: &'a Arc<OntologyWhatsAppBackend>,
    pub(super) client: &'a Arc<whatsapp_rust::Client>,
    pub(super) account: &'a str,
    pub(super) scope: &'a str,
    pub(super) service: &'a super::WhatsAppService,
    pub(super) history_events: &'a tokio::sync::broadcast::Sender<super::HistorySyncPageResult>,
    pub(super) history_cache_config: &'a whatsapp_rust::cache_config::CacheConfig,
}

pub(super) struct CaptureScan {
    snapshot: Option<i64>,
    cursor: Option<(String, String)>,
    captures: VecDeque<String>,
    recent_head: Option<i64>,
    recent_floor: Option<i64>,
    recent_seeded: bool,
    recently_failed: HashSet<String>,
    recently_failed_order: VecDeque<String>,
    more_pages: bool,
    newest_first: bool,
    pub(super) done: bool,
    next_revisit: Instant,
}

impl Default for CaptureScan {
    fn default() -> Self {
        Self {
            snapshot: None,
            cursor: None,
            captures: VecDeque::new(),
            recent_head: None,
            recent_floor: None,
            recent_seeded: false,
            recently_failed: HashSet::new(),
            recently_failed_order: VecDeque::new(),
            more_pages: true,
            newest_first: false,
            done: false,
            next_revisit: Instant::now(),
        }
    }
}

impl CaptureScan {
    pub(super) fn newest_pass() -> Self {
        Self {
            newest_first: true,
            ..Self::default()
        }
    }

    pub(super) fn restart_newest(&mut self, floor: Option<i64>) {
        self.snapshot = None;
        self.cursor = None;
        self.captures.clear();
        self.more_pages = true;
        self.newest_first = true;
        self.recent_head = None;
        self.recent_floor = floor;
        self.done = false;
    }

    pub(super) fn recent_head(&self) -> Option<i64> {
        self.recent_head.clone()
    }

    pub(super) async fn seed_recent_head(
        &mut self,
        backend: &OntologyWhatsAppBackend,
        _scope: &str,
    ) -> Result<(), String> {
        if !self.recent_seeded {
            self.recent_head = Some(backend.live_raw_capture_snapshot_tx().await?);
            self.recent_seeded = true;
        }
        Ok(())
    }

    pub(super) fn advance_recent_head(&mut self, head: Option<i64>) {
        if let Some(head) = head {
            if self.recent_head.as_ref().is_none_or(|old| head > *old) {
                self.recent_head = Some(head);
            }
        }
    }

    pub(super) fn defer_pass(&mut self) {
        self.finish_pass();
    }

    #[cfg(test)]
    pub(super) fn finish_for_test(&mut self) {
        self.defer_pass();
    }

    pub(super) async fn next_record(
        &mut self,
        backend: &OntologyWhatsAppBackend,
        scope: &str,
    ) -> Result<Option<String>, String> {
        if self.done {
            return Ok(None);
        }
        let mut record = self.take_ready_capture();
        if record.is_none() {
            if self.finish_if_page_exhausted() {
                return Ok(None);
            }
            let page_started = Instant::now();
            let (records, snapshot, next, more) = if self.newest_first {
                let (records, snapshot, processed, more) = backend
                    .live_raw_capture_delta_page(
                        scope.to_owned(),
                        self.recent_floor.unwrap_or(0),
                        self.snapshot,
                    )
                    .await?;
                self.recent_floor = Some(processed);
                self.recent_head = Some(processed);
                (records, snapshot, None, more)
            } else {
                let (records, snapshot, next, more) = backend
                    .live_raw_capture_keyed_page(
                        scope.to_owned(),
                        self.snapshot,
                        self.cursor.clone(),
                        false,
                    )
                    .await?;
                (
                    records.into_iter().map(|(_, iri)| iri).collect(),
                    snapshot,
                    next,
                    more,
                )
            };
            let page_ms = page_started.elapsed().as_millis();
            if page_ms >= 100 {
                crate::diagnostics::log_backend(
                    "info",
                    &format!(
                        "[whatsapp] live capture page page_ms={page_ms} records={} more={more}",
                        records.len()
                    ),
                );
            }
            let capture_limit = if self.newest_first {
                LIVE_RAW_DELTA_GROUP_LIMIT
            } else {
                store::LIVE_RAW_CAPTURE_PAGE_SIZE
            };
            if records.len() > capture_limit {
                return Err("Live RAW capture page exceeded its memory bound".into());
            }
            self.snapshot = Some(snapshot);
            if let Some(next) = next {
                self.cursor = Some(next);
            }
            self.more_pages = more;
            self.captures.extend(records);
            record = self.take_ready_capture();
            if record.is_none() {
                self.finish_if_page_exhausted();
            }
        }
        Ok(record)
    }

    pub(super) async fn promote_next<F, Fut>(
        &mut self,
        backend: &OntologyWhatsAppBackend,
        scope: &str,
        promote: F,
    ) -> Result<bool, String>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>>,
    {
        let Some(record) = self.next_record(backend, scope).await? else {
            return Ok(false);
        };
        match promote(record.clone()).await {
            Ok(()) => {
                super::capture_metrics::record(super::capture_metrics::Stage::PromotionSucceeded);
                Ok(true)
            }
            Err(error) => {
                super::capture_metrics::record(super::capture_metrics::Stage::PromotionDeferred);
                crate::diagnostics::log_backend(
                    "warn",
                    &format!("[whatsapp] live capture promotion deferred error={error}"),
                );
                self.remember_failed_capture(record);
                Ok(false)
            }
        }
    }

    pub(super) fn begin_pass(&mut self, new_data_arrived: bool) -> bool {
        if !self.done {
            return false;
        }
        if Instant::now() >= self.next_revisit {
            let head = self.recent_head.take();
            let seeded = self.recent_seeded;
            *self = Self {
                recent_head: head,
                recent_seeded: seeded,
                ..Self::default()
            };
            return true;
        }
        if !new_data_arrived {
            return false;
        }
        // New authenticated RAW arrivals get a bounded newest-first pass while
        // the full pending scan observes its cooldown. Recent failures from
        // the previous pass are skipped in this page to avoid a wake-driven
        // retry loop. The durable Pending RAW remains the retry source.
        self.snapshot = None;
        self.cursor = None;
        self.captures.clear();
        self.more_pages = true;
        self.newest_first = true;
        self.recent_floor = self.recent_head.clone();
        self.recent_head = None;
        self.done = false;
        true
    }

    fn take_ready_capture(&mut self) -> Option<String> {
        while let Some(record) = self.captures.pop_front() {
            if self.newest_first && self.recently_failed.contains(&record) {
                continue;
            }
            return Some(record);
        }
        None
    }

    fn remember_failed_capture(&mut self, record: String) {
        const RECENT_FAILURE_LIMIT: usize = crate::whatsapp_store::LIVE_RAW_CAPTURE_PAGE_SIZE;
        if !self.recently_failed.insert(record.clone()) {
            return;
        }
        self.recently_failed_order.push_back(record);
        while self.recently_failed_order.len() > RECENT_FAILURE_LIMIT {
            if let Some(expired) = self.recently_failed_order.pop_front() {
                self.recently_failed.remove(&expired);
            }
        }
    }

    fn finish_if_page_exhausted(&mut self) -> bool {
        if !self.captures.is_empty() {
            return false;
        }
        if self.snapshot.is_some() && !self.more_pages {
            self.finish_pass();
            return true;
        }
        false
    }

    fn finish_pass(&mut self) {
        let was_newest_first = self.newest_first;
        self.done = true;
        self.newest_first = false;
        if !was_newest_first {
            self.next_revisit = Instant::now() + Duration::from_secs(300);
        }
    }
}

impl LiveTransform<'_> {
    fn account_is_current(&self) -> bool {
        self.client.is_connected()
            && self
                .client
                .pn()
                .and_then(super::normalized_phone_from_pn_jid)
                .as_deref()
                == Some(self.account)
    }

    // @story foundation:UserStory_1796129943147
    // @ac foundation:AcceptanceCriterion_1796129963314
    pub(super) async fn repair_marker_for_settled_live_raw(
        &self,
        event: &str,
        job: &str,
    ) -> Result<(), String> {
        if !self.account_is_current() {
            return Err("WhatsApp account changed".into());
        }
        match self.backend.load_signal_notification(job).await {
            Ok(_) => return Ok(()),
            Err(error) if error == "Inbound stanza marker missing" => {}
            Err(error) => return Err(error),
        }
        let recovery = self
            .backend
            .load_markerless_inbound_recovery_at(
                event.to_owned(),
                job.to_owned(),
                self.scope.to_owned(),
                crate::paths::whatsapp_private_dir("whatsapp_inbound_envelopes"),
            )
            .await?;
        for notification in &recovery.notifications {
            let candidate = whatsapp_rust::store::signal_overlay::SignalStoredEnvelope {
                node_bytes: recovery.stanza.node_bytes.clone(),
                notification: notification.clone(),
            };
            let info = self.client.validate_stored_inbound(&candidate).await?;
            if info.id.to_string() != recovery.stanza.identity.message_id
                || info.source.chat.to_string() != recovery.stanza.identity.chat
                || info.source.sender.to_string() != recovery.stanza.identity.sender
            {
                return Err("Markerless inbound notification identity conflict".into());
            }
        }
        if !self.account_is_current() {
            return Err("WhatsApp account changed".into());
        }
        self.backend
            .commit_markerless_inbound_recovery(recovery)
            .await
    }

    pub(super) async fn promote_page(&self, scan: &mut CaptureScan) -> Result<bool, String> {
        if scan.done {
            return Ok(false);
        }
        if !self.account_is_current() {
            scan.done = true;
            scan.snapshot = None;
            scan.cursor = None;
            scan.captures.clear();
            scan.newest_first = false;
            scan.next_revisit = Instant::now();
            return Ok(false);
        }
        let this = self;
        let promoted = scan
            .promote_next(self.backend, self.scope, move |record| async move {
                if !this.account_is_current() {
                    return Err("WhatsApp account changed".into());
                }
                this.promote(record).await
            })
            .await?;
        if !self.account_is_current() {
            scan.done = true;
            scan.snapshot = None;
            scan.cursor = None;
            scan.captures.clear();
            scan.newest_first = false;
            scan.next_revisit = Instant::now();
        }
        Ok(promoted)
    }

    #[cfg(any())]
    async fn promote(&self, record: String) -> Result<(), String> {
        let total_started = std::time::Instant::now();
        let stanza_load_started = std::time::Instant::now();
        let stanza = self
            .backend
            .load_uninterpreted_stanza(record.clone())
            .await?;
        let stanza_load_ms = stanza_load_started.elapsed().as_millis();
        let receipt_started = std::time::Instant::now();
        self.backend
            .verify_uninterpreted_receipt(record.clone(), self.scope.to_owned(), &stanza)
            .await?;
        let receipt_ms = receipt_started.elapsed().as_millis();
        let node = whatsapp_rust::OwnedNodeRef::new(stanza.node_bytes.clone())
            .map_err(|_| "Live RAW capture invalid")?;
        if !self.account_is_current() {
            return Err("WhatsApp account changed".into());
        }
        let stage_started = std::time::Instant::now();
        let (staged, lease) = match self
            .client
            .stage_isolated_stanza_v2_with_capture(
                self.backend.clone(),
                &node,
                stanza
                    .capture_ref
                    .clone()
                    .ok_or("Live RAW capture reference missing")?,
            )
            .await
        {
            Ok(staged) => staged,
            Err(error) => {
                if error.to_string().contains("invalid stanza root")
                    && INVALID_STANZA_ROOT_LOG_BUDGET
                        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                            if left > 0 {
                                Some(left - 1)
                            } else {
                                None
                            }
                        })
                        .is_ok()
                {
                    crate::diagnostics::log_backend(
                        "warn",
                        &format!(
                            "[whatsapp] live capture promotion deferred record={record} stanza_root={} error={error}",
                            node.tag()
                        ),
                    );
                }
                return Err(error.to_string());
            }
        };
        let stage_ms = stage_started.elapsed().as_millis();
        let jobs = match staged {
            SignalStanzaResult::Processed { jobs, .. } | SignalStanzaResult::Replay { jobs } => {
                jobs
            }
        };
        let mut outputs = Vec::with_capacity(jobs.len());
        let mut job_load_ms = 0u128;
        let mut validation_ms = 0u128;
        let mut raw_persist_ms = 0u128;
        for job in jobs {
            if !self.account_is_current() {
                return Err("WhatsApp account changed".into());
            }
            let job_load_started = std::time::Instant::now();
            let envelope = self.backend.load_signal_notification(&job).await?;
            job_load_ms += job_load_started.elapsed().as_millis();
            let validation_started = std::time::Instant::now();
            let info = self.client.validate_stored_inbound(&envelope).await?;
            validation_ms += validation_started.elapsed().as_millis();
            if info.id.to_string() != stanza.identity.message_id
                || info.source.chat.to_string() != stanza.identity.chat
                || info.source.sender.to_string() != stanza.identity.sender
            {
                return Err("Live RAW output identity conflict".into());
            }
            let raw_persist_started = std::time::Instant::now();
            let raw =
                store::persist_live_raw_event(self.executor, job.clone(), self.scope.to_owned())
                    .await?;
            if info.source.chat.to_string() != "status@broadcast" {
                if let Some(message) = MessageUtils::unpad_message_ref(
                    &envelope.notification.plaintext,
                    envelope.notification.padding_version,
                )
                .ok()
                .and_then(|plaintext| wa::Message::decode_from_slice(plaintext).ok())
                {
                    if !supports_non_message(&[], &message, false) {
                        store::classify_live_raw_message(self.executor, raw.clone()).await?;
                    }
                }
            }
            let applied_group_distribution = info.source.is_group
                && MessageUtils::unpad_message_ref(
                    &envelope.notification.plaintext,
                    envelope.notification.padding_version,
                )
                .ok()
                .and_then(|plaintext| wa::Message::decode_from_slice(plaintext).ok())
                .is_some_and(|message| {
                    store::applied_group_distribution(&envelope, &info, &message)
                });
            outputs.push(LiveCaptureOutput {
                job,
                raw_event: raw,
                applied_group_distribution,
            });
            raw_persist_ms += raw_persist_started.elapsed().as_millis();
        }
        let jobs_count = outputs.len();
        let finalize_started = std::time::Instant::now();
        self.backend
            .promote_live_signal_capture(record, self.scope.to_owned(), &stanza, &lease, outputs)
            .await?;
        let finalize_ms = finalize_started.elapsed().as_millis();
        let total_ms = total_started.elapsed().as_millis();
        if total_ms >= 100 {
            crate::diagnostics::log_backend(
                "info",
                &format!(
                    "[whatsapp] live capture promotion total_ms={total_ms} stanza_load_ms={stanza_load_ms} receipt_ms={receipt_ms} stage_ms={stage_ms} jobs={jobs_count} job_load_ms={job_load_ms} validation_ms={validation_ms} raw_persist_ms={raw_persist_ms} finalize_ms={finalize_ms}",
                ),
            );
        }
        Ok(())
    }

    #[cfg(any())]
    pub(super) async fn transform(&self, event: String, job: String) -> Result<(), String> {
        if !self.account_is_current() {
            return Err("WhatsApp account changed".into());
        }
        let envelope = match self.backend.load_signal_notification(&job).await {
            Ok(envelope) => envelope,
            Err(error) if error == "Inbound stanza marker missing" => {
                return Err("Live inbound stanza marker missing; automatic repair disabled".into());
            }
            Err(error) => return Err(error),
        };
        let result = async {
            if envelope.notification.kind != SignalEnvelopeKind::Message {
                return Err("Live RAW output requires a different interpreter".into());
            }
            let identity = match self.backend.inbound_job_stanza_identity(job.clone()).await {
                Ok(identity) => identity,
                Err(error) if error == "Inbound stanza marker missing" => {
                    return Err(
                        "Live inbound stanza marker missing; automatic repair disabled".into(),
                    );
                }
                Err(error) => return Err(error),
            };
            let scope = self.scope.to_owned();
            let strand = SignalStanzaEnvelope {
                identity: identity.clone(),
                node_bytes: envelope.node_bytes.clone(),

                capture_ref: None,
            };
            let lease = UninterpretedStanzaLease::acquire(self.backend.clone(), strand)
                .ok_or("Live RAW message already being processed")?;
            let info = self.client.validate_stored_inbound(&envelope).await?;
            if info.id.to_string() != identity.message_id
                || info.source.chat.to_string() != identity.chat
                || info.source.sender.to_string() != identity.sender
            {
                return Err("Live RAW text identity conflict".into());
            }
            let plaintext = MessageUtils::unpad_message_ref(
                &envelope.notification.plaintext,
                envelope.notification.padding_version,
            )
            .map_err(|_| "Live RAW text padding invalid")?;
            let message = wa::Message::decode_from_slice(plaintext)
                .map_err(|_| "Live RAW text decode failed")?;
            let chat = info.source.chat.to_string();
            if supports_non_message(plaintext, &message, chat == "status@broadcast") {
                let meaning = if let Some(call) = supported_call_log(&message) {
                    LiveNonMessage::Call {
                        envelope: HistoryEventKey {
                            remote_jid: Some(chat),
                            from_me: Some(info.source.is_from_me),
                            id: Some(identity.message_id),
                            participant: Some(identity.sender),
                        },
                        call,
                    }
                } else if let Some(reaction) = message.reaction_message.as_option() {
                    let key = reaction
                        .key
                        .as_option()
                        .ok_or("Live RAW reaction target key missing")?;
                    let target = reaction_target(key, &chat)
                        .ok_or("Live RAW reaction target key invalid")?;
                    LiveNonMessage::Reaction {
                        envelope: HistoryEventKey {
                            remote_jid: Some(chat),
                            from_me: Some(info.source.is_from_me),
                            id: Some(identity.message_id),
                            participant: Some(identity.sender),
                        },
                        reaction: HistoryEventData::Reaction {
                            key: Some(super::history_event_key(key)),
                            text: reaction.text.clone(),
                            grouping_key: reaction.grouping_key.clone(),
                            timestamp_ms: reaction.sender_timestamp_ms,
                            unread: None,
                        },
                        target,
                    }
                } else if let Some(update) = supported_encrypted_event_response(&message) {
                    let target = reaction_target(
                        update
                            .event_creation_message_key
                            .as_option()
                            .ok_or("RAW event target missing")?,
                        &chat,
                    )
                    .ok_or("RAW event target invalid")?;
                    let (target, response) = self
                        .decrypt_event_response(store::EncryptedRawEventResponse {
                            target,
                            responder: identity.sender,
                            from_me: info.source.is_from_me,
                            id: identity.message_id,
                            encrypted: update.clone(),
                        })
                        .await?;
                    LiveNonMessage::EventResponse { target, response }
                } else if let Some(update) = supported_encrypted_vote(&message) {
                    let target = reaction_target(
                        update
                            .poll_creation_message_key
                            .as_option()
                            .ok_or("RAW poll target missing")?,
                        &chat,
                    )
                    .ok_or("RAW poll target invalid")?;
                    let (target, vote) = self
                        .decrypt_poll_vote(store::EncryptedRawPollVote {
                            target,
                            voter: identity.sender,
                            from_me: info.source.is_from_me,
                            id: identity.message_id,
                            sent_at_ms: update.sender_timestamp_ms,
                            encrypted: update
                                .vote
                                .as_option()
                                .ok_or("RAW poll ciphertext missing")?
                                .clone(),
                        })
                        .await?;
                    LiveNonMessage::PollVote { target, vote }
                } else if let Some(protocol) = supported_protocol(&message) {
                    LiveNonMessage::Protocol(store::RawProtocolEffect {
                        protocol: protocol.clone(),
                        chat,
                        actor: identity.sender,
                        from_me: info.source.is_from_me,
                    })
                } else {
                    LiveNonMessage::Operational
                };
                if !self.account_is_current() {
                    return Err("WhatsApp account changed".into());
                }
                return self
                    .backend
                    .persist_live_non_message(
                        self.client,
                        &lease,
                        event,
                        job,
                        scope,
                        meaning,
                        supports_non_message,
                    )
                    .await;
            }
            if !supports_domain(
                plaintext,
                &message,
                info.source.chat.to_string() == "status@broadcast",
            ) {
                return Err("Live RAW output requires a different interpreter".into());
            }
            let baseline = self
                .backend
                .gate_inbound_attempts(self.client, &lease, supports_domain)
                .await?;
            let inbound = InboundMessage::builder()
                .message(Arc::new(message))
                .info(Arc::new(info))
                .build();
            if !self.account_is_current() {
                return Err("WhatsApp account changed".into());
            }
            let context = ReplayDomainContext {
                job_iri: job.clone(),
                baseline,
                stanza: None,
            };
            if inbound.info.source.chat.to_string() == "status@broadcast" {
                let mut status = super::normalize_live_status(&inbound)
                    .ok_or("Live RAW status cannot be normalized")?;
                if status.media.is_none() {
                    status.raw_payload = None;
                }
                return store::persist_verified_live_status(
                    self.executor,
                    event,
                    scope,
                    status,
                    context,
                )
                .await;
            }
            let mut message = super::normalize_live_message(&inbound)
                .ok_or("Live RAW content cannot be normalized")?;
            let structured = supported_structured_message(inbound.message.as_ref());
            let temporary = protected_temporary_kind(inbound.message.as_ref());
            if let Some(kind) = temporary {
                apply_temporary_message(&mut message, inbound.message.as_ref(), kind);
            } else if let Some(kind) = structured {
                message.payload_type = kind.into();
                message.extraction_status = "available".into();
            } else if let Some((kind, contents)) = supported_media(inbound.message.as_ref()) {
                message.payload_type = kind.into();
                message.media = super::media_source(contents);
                message.media_type = super::media_type(contents, message.media.as_ref());
                if let Some(caption) = contents.get_caption() {
                    message.content = caption.into();
                }
            }
            if temporary.is_none()
                && structured.is_none()
                && message.media.is_none()
                && store::album_association(inbound.message.as_ref())?.is_none()
                && store::supported_message_context(inbound.message.as_ref())?.is_none()
            {
                message.raw_payload = None;
            }
            message.direction_observed = Some(message.sender_is_self);
            store::persist_verified_live_text(self.executor, event, scope, message, context).await
        }
        .await;
        super::capture_metrics::record(if result.is_ok() {
            super::capture_metrics::Stage::TransformSucceeded
        } else {
            super::capture_metrics::Stage::TransformDeferred
        });
        result
    }

    pub(super) async fn decrypt_event_response(
        &self,
        input: store::EncryptedRawEventResponse,
    ) -> Result<(store::HistoryReactionTarget, store::RawEventResponse), String> {
        if !self.account_is_current() {
            return Err("WhatsApp account changed".into());
        }
        decrypt_scoped_event_response(self.client, self.backend, self.scope, input).await
    }

    pub(super) async fn decrypt_poll_vote(
        &self,
        input: store::EncryptedRawPollVote,
    ) -> Result<(store::HistoryReactionTarget, store::RawPollVote), String> {
        if !self.account_is_current() {
            return Err("WhatsApp account changed".into());
        }
        decrypt_scoped_poll_vote(self.client, self.backend, self.scope, input).await
    }
}

#[cfg(test)]
mod tests {
    use super::CaptureScan;
    use std::time::{Duration, Instant};

    #[test]
    fn failed_live_capture_is_dropped_from_queue_without_blocking_following_captures() {
        let mut scan = CaptureScan::default();
        scan.captures.extend(["failed".into(), "next".into()]);

        let failed = scan.captures.pop_front().unwrap();
        scan.remember_failed_capture(failed);

        assert_eq!(scan.take_ready_capture().as_deref(), Some("next"));
        assert_eq!(scan.take_ready_capture(), None);
        assert!(scan.captures.is_empty());
        assert!(scan.recently_failed.contains("failed"));
    }

    #[test]
    fn failed_capture_memory_is_bounded_and_retried_after_cooldown() {
        let limit = crate::whatsapp_store::LIVE_RAW_CAPTURE_PAGE_SIZE;
        let mut scan = CaptureScan::default();
        for page in 0..1_000 {
            scan.captures
                .extend((0..limit).map(|index| format!("capture-{page}-{index}")));
            while let Some(record) = scan.take_ready_capture() {
                scan.remember_failed_capture(record);
            }
            assert!(scan.captures.len() <= limit);
            assert!(scan.recently_failed.len() <= limit);
            assert!(scan.recently_failed_order.len() <= limit);
        }

        scan.finish_pass();
        assert!(!scan.begin_pass(false));
        assert!(scan.done);
        assert!(scan.begin_pass(true));
        assert!(!scan.done);
        assert!(scan.newest_first);

        scan.captures
            .extend(["new-arrival".into(), format!("capture-999-{}", limit - 1)]);
        assert_eq!(scan.take_ready_capture().as_deref(), Some("new-arrival"));
        assert_eq!(scan.take_ready_capture(), None);

        scan.done = true;
        scan.next_revisit = Instant::now() - Duration::from_secs(1);
        assert!(scan.begin_pass(false));
        assert!(!scan.done);
        assert!(!scan.newest_first);
        assert!(scan.recently_failed.is_empty());
    }

    #[test]
    fn repeated_new_arrival_wakes_skip_recent_failures_without_extending_cooldown() {
        let mut scan = CaptureScan::default();
        scan.remember_failed_capture("stuck".into());
        scan.finish_pass();
        let retry_at = scan.next_revisit;

        for index in 0..10 {
            assert!(scan.begin_pass(true));
            assert!(scan.newest_first);
            scan.captures
                .extend([format!("new-{index}"), "stuck".to_string()]);
            let new_capture = scan.take_ready_capture().unwrap();
            scan.remember_failed_capture(new_capture);
            assert_eq!(scan.take_ready_capture(), None);
            scan.finish_pass();
            assert_eq!(scan.next_revisit, retry_at);
            assert!(
                scan.recently_failed.len() <= crate::whatsapp_store::LIVE_RAW_CAPTURE_PAGE_SIZE
            );
        }
    }

    #[test]
    fn newest_and_full_scans_continue_across_pages() {
        let mut scan = CaptureScan::default();
        scan.finish_pass();
        assert!(scan.begin_pass(true));
        assert!(scan.newest_first);
        assert!(!scan.finish_if_page_exhausted());
        assert!(!scan.done);

        // A wake may represent multiple pages of new captures. Keep the
        // cursor after this page so the next step can continue it.
        scan.snapshot = Some(10);
        scan.more_pages = true;
        scan.captures.extend(["new-1".into(), "new-2".into()]);
        assert_eq!(scan.take_ready_capture().as_deref(), Some("new-1"));
        assert_eq!(scan.take_ready_capture().as_deref(), Some("new-2"));
        assert!(!scan.finish_if_page_exhausted());
        assert!(!scan.done);
        scan.more_pages = false;
        assert!(scan.finish_if_page_exhausted());
        assert!(scan.done);
        assert!(!scan.newest_first);
        assert!(!scan.begin_pass(false));

        // Once the full scan is due, a nonempty page with more data must leave
        // the pass active so the next call can continue from its cursor.
        scan.next_revisit = Instant::now() - Duration::from_secs(1);
        assert!(scan.begin_pass(false));
        scan.snapshot = Some(20);
        scan.more_pages = true;
        scan.captures
            .extend(["history-1".into(), "history-2".into()]);
        assert_eq!(scan.take_ready_capture().as_deref(), Some("history-1"));
        assert_eq!(scan.take_ready_capture().as_deref(), Some("history-2"));
        assert!(!scan.finish_if_page_exhausted());
        assert!(!scan.done);

        // The final page closes the full scan through the same finish path.
        scan.snapshot = Some(30);
        scan.more_pages = false;
        scan.captures.push_back("history-last".into());
        assert_eq!(scan.take_ready_capture().as_deref(), Some("history-last"));
        assert!(scan.finish_if_page_exhausted());
        assert!(scan.done);
    }
}

pub(crate) async fn decrypt_scoped_event_response(
    client: &whatsapp_rust::Client,
    backend: &store::OntologyWhatsAppBackend,
    scope: &str,
    mut input: store::EncryptedRawEventResponse,
) -> Result<(store::HistoryReactionTarget, store::RawEventResponse), String> {
    let jid = |value: &str| {
        if value == "self" {
            client.pn().ok_or("RAW event account unavailable")
        } else {
            value
                .parse::<whatsapp_rust::Jid>()
                .map_err(|_| "RAW event participant invalid")
        }
    };
    let creator = jid(&input.target.participant)?.to_non_ad_string();
    let responder = jid(&input.responder)?.to_non_ad_string();
    input.target.participant = creator.clone();
    let secret = backend
        .get_scoped_event_secret(scope.to_owned(), input.target.clone(), creator.clone())
        .await?;
    let data = whatsapp_rust::wacore::event::decrypt_event_response_with_secret(
        input
            .encrypted
            .enc_payload
            .as_deref()
            .ok_or("RAW event response ciphertext missing")?,
        input
            .encrypted
            .enc_iv
            .as_deref()
            .ok_or("RAW event response nonce missing")?,
        &secret,
        &input.target.message_id,
        &creator,
        &responder,
    )
    .map_err(|_| "RAW event response authentication failed")?;
    Ok((
        input.target,
        store::RawEventResponse {
            id: input.id,
            sender: responder,
            from_me: input.from_me,
            data,
        },
    ))
}

pub(crate) async fn decrypt_scoped_poll_vote(
    client: &whatsapp_rust::Client,
    backend: &store::OntologyWhatsAppBackend,
    scope: &str,
    mut input: store::EncryptedRawPollVote,
) -> Result<(store::HistoryReactionTarget, store::RawPollVote), String> {
    let jid = |value: &str| {
        if value == "self" {
            client.pn().ok_or("RAW poll account unavailable")
        } else {
            value.parse().map_err(|_| "RAW poll participant invalid")
        }
    };
    let creator = jid(&input.target.participant)?;
    let voter = jid(&input.voter)?;
    input.target.participant = creator.to_string();
    let secret = backend
        .get_scoped_poll_secret(scope.to_owned(), input.target.clone(), creator.to_string())
        .await?;
    let ciphertext = whatsapp_rust::wacore::poll::PollVoteCiphertext {
        enc_payload: input
            .encrypted
            .enc_payload
            .as_deref()
            .ok_or("RAW poll ciphertext unavailable")?,
        enc_iv: input
            .encrypted
            .enc_iv
            .as_deref()
            .ok_or("RAW poll nonce unavailable")?,
    };
    let options = client
        .polls()
        .decrypt_vote_raw(
            ciphertext,
            &secret,
            &input.target.message_id,
            &creator,
            &voter,
        )
        .await
        .map_err(|_| "RAW poll vote could not be decrypted")?;
    Ok((
        input.target,
        store::RawPollVote {
            id: input.id,
            voter: input.voter,
            from_me: input.from_me,
            sent_at_ms: input.sent_at_ms,
            options,
        },
    ))
}

pub(super) fn supported_media(message: &wa::Message) -> Option<(&'static str, &wa::Message)> {
    if message
        .image_message
        .as_option()
        .is_some_and(|media| media.view_once == Some(true))
        || message
            .video_message
            .as_option()
            .is_some_and(|media| media.view_once == Some(true))
        || message
            .audio_message
            .as_option()
            .is_some_and(|media| media.view_once == Some(true))
        || super::audio_sticker_parts(message)
            .is_some_and(|(_, audio)| audio.view_once == Some(true))
    {
        return None;
    }
    let mut only = whatsapp_rust::waproto::proto!(wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    });
    let (kind, contents) = if message.image_message.is_set() {
        only.image_message = message.image_message.clone();
        ("imageMessage", message)
    } else if message.video_message.is_set() {
        only.video_message = message.video_message.clone();
        ("videoMessage", message)
    } else if message.audio_message.is_set() {
        only.audio_message = message.audio_message.clone();
        ("audioMessage", message)
    } else if message.document_message.is_set() {
        only.document_message = message.document_message.clone();
        ("documentMessage", message)
    } else if message.sticker_message.is_set() {
        only.sticker_message = message.sticker_message.clone();
        (
            if super::audio_sticker_parts(message).is_some() {
                "audioStickerMessage"
            } else {
                "stickerMessage"
            },
            message,
        )
    } else if let Some(wrapper) = message.associated_child_message.as_option() {
        let inner = wrapper.message.as_option()?;
        let (kind, contents) = supported_media(inner)?;
        if !matches!(kind, "imageMessage" | "videoMessage")
            || store::album_association(message).is_err()
            || store::album_association(message).ok().flatten().is_none()
        {
            return None;
        }
        only.associated_child_message = message.associated_child_message.clone();
        (kind, contents)
    } else if let Some(wrapper) = message.document_with_caption_message.as_option() {
        let inner = wrapper.message.as_option()?;
        if !inner.document_message.is_set() || supported_media(inner).is_none() {
            return None;
        }
        only.document_with_caption_message = message.document_with_caption_message.clone();
        ("documentMessage", inner)
    } else if let Some(wrapper) = message.lottie_sticker_message.as_option() {
        let inner = wrapper.message.as_option()?;
        if !inner.sticker_message.is_set() || supported_media(inner).is_none() {
            return None;
        }
        only.lottie_sticker_message = message.lottie_sticker_message.clone();
        ("lottieStickerMessage", message)
    } else if super::audio_sticker_parts(message).is_some() {
        let inner = message
            .audio_sticker_message
            .as_option()?
            .message
            .as_option()?;
        if supported_media(inner).is_none() {
            return None;
        }
        only.audio_sticker_message = message.audio_sticker_message.clone();
        ("audioStickerMessage", message)
    } else {
        return None;
    };
    (only.encode_to_vec() == message.encode_to_vec()
        && store::supported_message_context(message).is_ok())
    .then_some((kind, contents))
}

pub(crate) fn protected_temporary_kind(message: &wa::Message) -> Option<&'static str> {
    let mut only = whatsapp_rust::waproto::proto!(wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    });
    let mut current = message;
    let mut wrapped_view_once = false;
    let mut ephemeral = false;
    for _ in 0..4 {
        let mut witness = whatsapp_rust::waproto::proto!(wa::Message {
            message_context_info: current.message_context_info.clone(),
            ..Default::default()
        });
        let inner = if let Some(wrapper) = current.ephemeral_message.as_option() {
            if ephemeral {
                return None;
            }
            ephemeral = true;
            witness.ephemeral_message = current.ephemeral_message.clone();
            wrapper.message.as_option()?
        } else if let Some(wrapper) = current.view_once_message.as_option() {
            if wrapped_view_once {
                return None;
            }
            wrapped_view_once = true;
            witness.view_once_message = current.view_once_message.clone();
            wrapper.message.as_option()?
        } else if let Some(wrapper) = current.view_once_message_v2.as_option() {
            if wrapped_view_once {
                return None;
            }
            wrapped_view_once = true;
            witness.view_once_message_v2 = current.view_once_message_v2.clone();
            wrapper.message.as_option()?
        } else if let Some(wrapper) = current.view_once_message_v2_extension.as_option() {
            if wrapped_view_once {
                return None;
            }
            wrapped_view_once = true;
            witness.view_once_message_v2_extension = current.view_once_message_v2_extension.clone();
            wrapper.message.as_option()?
        } else {
            break;
        };
        if witness.encode_to_vec() != current.encode_to_vec() {
            return None;
        }
        current = inner;
    }
    only.message_context_info = current.message_context_info.clone();
    let media_view_once = if let Some(image) = current.image_message.as_option() {
        only.image_message = current.image_message.clone();
        image.view_once
    } else if let Some(video) = current.video_message.as_option() {
        only.video_message = current.video_message.clone();
        video.view_once
    } else if let Some(audio) = current.audio_message.as_option() {
        only.audio_message = current.audio_message.clone();
        audio.view_once
    } else if let Some(text) = current.extended_text_message.as_option() {
        only.extended_text_message = current.extended_text_message.clone();
        text.view_once
    } else if current.conversation.is_some() {
        only.conversation = current.conversation.clone();
        None
    } else {
        return None;
    };
    let context = store::supported_message_context(message).ok()?;
    if only.encode_to_vec() != current.encode_to_vec()
        || (wrapped_view_once && media_view_once == Some(false))
    {
        return None;
    }
    if wrapped_view_once || media_view_once == Some(true) {
        Some("viewOnceMessage")
    } else if ephemeral
        || context.is_some_and(|context| context.expiration.is_some_and(|seconds| seconds > 0))
    {
        Some("ephemeralMessage")
    } else {
        None
    }
}

// @story foundation:UserStory_1796129943147
// @ac foundation:AcceptanceCriterion_1797335080221
// Only ordinary readable text is retained. View-once, including nested
// wrappers and explicit media/text flags, must remain restricted.
pub(crate) fn retained_ephemeral_text(message: &wa::Message) -> Option<&str> {
    if protected_temporary_kind(message) != Some("ephemeralMessage") {
        return None;
    }
    let base = message.get_base_message();
    if base.conversation.is_some() || base.extended_text_message.is_set() {
        base.text_content().filter(|text| !text.trim().is_empty())
    } else {
        None
    }
}

pub(crate) fn apply_temporary_message(
    message: &mut store::IncomingWhatsAppMessage,
    source: &wa::Message,
    kind: &str,
) {
    message.payload_type = kind.into();
    if let Some(text) = retained_ephemeral_text(source) {
        message.content = text.to_owned();
        message.extraction_status = "available".into();
    } else {
        message.content.clear();
        message.extraction_status = "restricted".into();
    }
    message.media = None;
    message.media_type = None;
}

pub(crate) fn supported_structured_message(message: &wa::Message) -> Option<&'static str> {
    let mut only = whatsapp_rust::waproto::proto!(wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    });
    macro_rules! candidate {
        ($field:ident, $name:literal) => {
            if message.$field.is_set() {
                only.$field = message.$field.clone();
                return (only.encode_to_vec() == message.encode_to_vec()
                    && store::supported_message_context(message).is_ok())
                .then_some($name);
            }
        };
    }
    candidate!(contact_message, "contactMessage");
    candidate!(contacts_array_message, "contactsArrayMessage");
    candidate!(location_message, "locationMessage");
    candidate!(live_location_message, "liveLocationMessage");
    candidate!(poll_creation_message, "pollCreationMessage");
    candidate!(poll_creation_message_v2, "pollCreationMessageV2");
    candidate!(poll_creation_message_v3, "pollCreationMessageV3");
    candidate!(poll_creation_message_v5, "pollCreationMessageV5");
    candidate!(poll_creation_message_v6, "pollCreationMessageV6");
    candidate!(buttons_response_message, "buttonsResponseMessage");
    candidate!(template_button_reply_message, "templateButtonReplyMessage");
    candidate!(list_response_message, "listResponseMessage");
    candidate!(interactive_response_message, "interactiveResponseMessage");
    candidate!(group_invite_message, "groupInviteMessage");
    candidate!(event_message, "eventMessage");
    candidate!(product_message, "productMessage");
    candidate!(order_message, "orderMessage");
    candidate!(request_payment_message, "requestPaymentMessage");
    candidate!(send_payment_message, "sendPaymentMessage");
    candidate!(
        cancel_payment_request_message,
        "cancelPaymentRequestMessage"
    );
    candidate!(
        decline_payment_request_message,
        "declinePaymentRequestMessage"
    );
    candidate!(payment_invite_message, "paymentInviteMessage");
    candidate!(album_message, "albumMessage");
    None
}

pub(crate) fn supports_domain(raw: &[u8], message: &wa::Message, status: bool) -> bool {
    if raw != message.encode_to_vec() {
        return false;
    }
    if !status && protected_temporary_kind(message).is_some() {
        return true;
    }
    if supports_text(raw, message, false) {
        return !status
            || store::supported_message_context(message).is_ok_and(|context| context.is_none());
    }
    if !status && supported_structured_message(message).is_some() {
        return true;
    }
    supported_media(message).is_some_and(|(kind, _)| {
        !status
            || matches!(
                kind,
                "imageMessage" | "videoMessage" | "audioMessage" | "documentMessage"
            ) && store::supported_message_context(message).is_ok_and(|context| context.is_none())
    })
}

fn supports_non_message(_: &[u8], message: &wa::Message, status: bool) -> bool {
    if status {
        return false;
    }
    let reaction = message
        .reaction_message
        .as_option()
        .is_some_and(|reaction| reaction.key.is_set())
        && message.encode_to_vec()
            == whatsapp_rust::waproto::proto!(wa::Message {
                reaction_message: message.reaction_message.clone(),
                message_context_info: message.message_context_info.clone(),
                ..Default::default()
            })
            .encode_to_vec();
    reaction
        || supported_call_log(message).is_some()
        || supported_encrypted_event_response(message).is_some()
        || supported_encrypted_vote(message).is_some()
        || supported_protocol(message).is_some()
        || is_operational_message(message)
}

pub(super) fn supported_call_log(message: &wa::Message) -> Option<HistoryEventData> {
    let call = message.call_log_messsage.as_option()?;
    if call.participants.len() > 1023 || call.duration_secs.is_some_and(|seconds| seconds < 0) {
        return None;
    }
    let recognized = whatsapp_rust::waproto::proto!(wa::Message {
        call_log_messsage: message.call_log_messsage.clone(),
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    });
    (recognized.encode_to_vec() == message.encode_to_vec()).then(|| HistoryEventData::Call {
        is_video: call.is_video,
        outcome: call.call_outcome.map(|value| value as i32),
        duration_seconds: call.duration_secs,
        call_type: call.call_type.map(|value| value as i32),
        participants: call
            .participants
            .iter()
            .map(|participant| store::HistoryCallParticipant {
                jid: participant.jid.clone(),
                outcome: participant.call_outcome.map(|value| value as i32),
            })
            .collect(),
    })
}

pub(super) fn supported_encrypted_event_response(
    message: &wa::Message,
) -> Option<&wa::message::EncEventResponseMessage> {
    let update = message.enc_event_response_message.as_option()?;
    if !update.event_creation_message_key.is_set()
        || update.enc_iv.as_ref().is_none_or(|value| value.len() != 12)
        || update
            .enc_payload
            .as_ref()
            .is_none_or(|value| !(16..=64 * 1024).contains(&value.len()))
    {
        return None;
    }
    (whatsapp_rust::waproto::proto!(wa::Message {
        enc_event_response_message: message.enc_event_response_message.clone(),
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    })
    .encode_to_vec()
        == message.encode_to_vec())
    .then_some(update)
}

pub(super) fn supported_encrypted_vote(
    message: &wa::Message,
) -> Option<&wa::message::PollUpdateMessage> {
    let update = message.poll_update_message.as_option()?;
    let ciphertext = update.vote.as_option()?;
    if !update.poll_creation_message_key.is_set()
        || ciphertext
            .enc_iv
            .as_ref()
            .is_none_or(|value| value.len() != 12)
        || ciphertext
            .enc_payload
            .as_ref()
            .is_none_or(|value| !(16..=64 * 1024).contains(&value.len()))
    {
        return None;
    }
    (whatsapp_rust::waproto::proto!(wa::Message {
        poll_update_message: message.poll_update_message.clone(),
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    })
    .encode_to_vec()
        == message.encode_to_vec())
    .then_some(update)
}
pub(super) fn supported_protocol(message: &wa::Message) -> Option<&wa::message::ProtocolMessage> {
    use wa::message::protocol_message::Type;
    let protocol = message.protocol_message.as_option()?;
    let mut only = whatsapp_rust::waproto::proto!(wa::message::ProtocolMessage {
        r#type: protocol.r#type,
        key: protocol.key.clone(),
        ..Default::default()
    });
    match protocol.r#type? {
        Type::MESSAGE_EDIT => {
            let edited = protocol.edited_message.as_option()?;
            let bytes = edited.encode_to_vec();
            if !supports_text(&bytes, edited, false) && supported_media(edited).is_none() {
                return None;
            }
            only.edited_message = protocol.edited_message.clone();
            only.timestamp_ms = protocol.timestamp_ms;
        }
        Type::GROUP_MEMBER_LABEL_CHANGE => {
            let label = protocol.member_label.as_option()?;
            if label.label.is_none() {
                return None;
            }
            only.member_label = protocol.member_label.clone();
        }
        _ => return None,
    }
    (protocol.encode_to_vec() == only.encode_to_vec()
        && whatsapp_rust::waproto::proto!(wa::Message {
            protocol_message: message.protocol_message.clone(),
            message_context_info: message.message_context_info.clone(),
            ..Default::default()
        })
        .encode_to_vec()
            == message.encode_to_vec())
    .then_some(protocol)
}

pub(crate) fn supports_text(raw: &[u8], message: &wa::Message, status: bool) -> bool {
    if status {
        return false;
    }
    let mut supported = whatsapp_rust::waproto::proto!(wa::Message {
        message_context_info: message.message_context_info.clone(),
        ..Default::default()
    });
    let text = if let Some(text) = message.conversation.as_deref() {
        supported.conversation = message.conversation.clone();
        Some(text)
    } else if let Some(text) = super::history_transform::extended_text(message) {
        supported.extended_text_message = message.extended_text_message.clone();
        text.text.as_deref()
    } else {
        None
    };
    text.is_some_and(|value| !value.trim().is_empty()) && supported.encode_to_vec() == raw
}

#[cfg(test)]
mod wake_during_full_scan_tests {
    use super::*;

    #[test]
    fn wake_cannot_start_newest_pass_while_full_scan_is_active() {
        let mut scan = CaptureScan::default();
        scan.snapshot = Some(1);
        scan.cursor = Some(("page-1".into(), "cursor".into()));
        scan.more_pages = true;
        assert!(!scan.begin_pass(true));
        assert!(!scan.newest_first);
        assert!(!scan.done);
        assert_eq!(scan.snapshot, Some(1));
        scan.finish_pass();
        assert!(scan.begin_pass(true));
        assert!(scan.newest_first);
    }
}
