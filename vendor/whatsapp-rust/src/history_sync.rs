use crate::types::events::LazyHistorySync;
use bytes::Bytes;
use futures::channel::oneshot;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use wacore::history_sync::{
    HistoryMsgSecretRecordRef, HistoryMsgSecretRecordVisitor, TcTokenCandidate,
    process_history_sync_bytes_with_record_sink,
};
use wacore::messages::DetachedHistorySyncNotification;
use wacore::msg_secret::{MsgSecretPolicy, MsgSecretRetention, RetentionClass};
use wacore::store::traits::MsgSecretEntry;
use wacore_binary::{Jid, JidExt as _};

use crate::client::Client;

/// Persists the original decrypted envelope before a history notification is queued.
#[async_trait::async_trait]
pub trait HistoryNotificationHook: Send + Sync {
    async fn persist(&self, message_id: &str, chat: &str, sender: &str, padding_version: u8, plaintext: &[u8]) -> Result<String, String>;
    async fn preserve_downloaded_blob(&self, _job: &str, _blob: &Bytes) -> Result<(), String> { Ok(()) }
    /// Load the exact protected blob previously committed for this job and
    /// authenticated account. `None` means no association was ever committed;
    /// missing, corrupt or mismatched associated data must return `Err`, not
    /// `None`, so a replay cannot silently replace durable evidence from the
    /// network or confirm a delivery whose bytes are unavailable.
    async fn load_preserved_history_blob(&self, _client: &Arc<Client>, _job: &str) -> Result<Option<Bytes>, String> {
        Ok(None)
    }
    /// Opt in to acknowledging the original blob before interpreting it.
    /// `Durable` requires a recoverable, account-scoped association between
    /// this exact job and blob, committed before the method returns. The job
    /// must remain replayable until subsequent protocol processing succeeds.
    async fn accept_raw_history_sync(&self, _client: &Arc<Client>, _job: &str, _blob: &Bytes) -> Result<RawHistorySyncDisposition, String> {
        Ok(RawHistorySyncDisposition::Deferred)
    }
    async fn settled(&self, job: &str) -> Result<(), String>;
    /// Keep durable history notifications pending without download or receipt.
    fn history_processing_paused(&self) -> bool { false }
    /// Preserve and acknowledge history without decoding its contents.
    fn raw_history_only(&self) -> bool { false }
    fn claim(&self, _job: &str) -> bool { true }
    fn release(&self, _job: &str) {}
}

/// The integration holds any file/record leases required to prevent the
/// committed raw evidence changing while the receipt is in flight.
#[async_trait::async_trait]
pub trait RawHistoryReceiptGuard: Send + Sync {
    /// Revalidate the evidence at the final receipt boundary. Implementations
    /// must retain exclusion through Drop, not merely return open file handles.
    async fn validate(&self) -> Result<(), String>;
}

pub enum RawHistorySyncDisposition {
    /// Keep the delivery pending until durable evidence is available.
    Deferred,
    /// The integration guarantees the raw delivery is durably replayable and
    /// supplies a guard kept alive through the transport receipt attempt.
    Durable(Box<dyn RawHistoryReceiptGuard>),
}

pub(crate) async fn send_guarded_raw_history_receipt(
    guard: Box<dyn RawHistoryReceiptGuard>,
    receipt: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    if let Err(error) = guard.validate().await {
        log::warn!("RAW history recovery stage=proof class=failed");
        return Err(error);
    }
    let result = receipt.await;
    if result.is_err() { log::warn!("RAW history recovery stage=receipt class=failed"); }
    // Keep exclusion until the receipt future has resolved, on both paths.
    drop(guard);
    result
}

async fn confirm_raw_history_delivery(
    disposition: RawHistorySyncDisposition,
    receipt: impl Future<Output = Result<(), String>>,
) -> Result<bool, String> {
    match disposition {
        RawHistorySyncDisposition::Deferred => Ok(false),
        RawHistorySyncDisposition::Durable(guard) => {
            send_guarded_raw_history_receipt(guard, receipt).await?;
            Ok(true)
        }
    }
}

/// Test-only seam for an integration fixture to supply a fake transport while
/// exercising the exact guard/receipt boundary used by RAW ingress.
#[cfg(feature = "test-helpers")]
pub async fn test_guarded_raw_receipt<F>(
    guard: Box<dyn RawHistoryReceiptGuard>,
    receipt: F,
) -> Result<(), String>
where
    F: Future<Output = Result<(), String>>,
{
    send_guarded_raw_history_receipt(guard, receipt).await
}

pub struct HistoryNotificationLease {
    hook: Arc<dyn HistoryNotificationHook>,
    job: String,
}

impl std::fmt::Debug for HistoryNotificationLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryNotificationLease").finish_non_exhaustive()
    }
}

impl HistoryNotificationLease {
    fn acquire(hook: Arc<dyn HistoryNotificationHook>, job: String) -> Option<Self> {
        if hook.claim(&job) { Some(Self { hook, job }) } else { None }
    }
}

impl Drop for HistoryNotificationLease {
    fn drop(&mut self) { self.hook.release(&self.job); }
}

#[derive(Debug)]
pub(crate) struct HistoryNotificationPersistenceFailure;

impl std::fmt::Display for HistoryNotificationPersistenceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("History notification persistence failed")
    }
}
impl std::error::Error for HistoryNotificationPersistenceFailure {}

impl Client {
    pub(crate) fn history_notification_identity(info: &crate::types::message::MessageInfo) -> String {
        format!("{}\0{}\0{}", info.source.chat, info.source.sender, info.id)
    }
    pub fn set_history_notification_hook(&self, hook: Arc<dyn HistoryNotificationHook>) -> Result<(), &'static str> {
        self.history_notification_hook.set(hook).map_err(|_| "History notification hook already installed")
    }

    /// Install the experimental atomic ingress backend. It must only be used
    /// after all Signal writers have been verified to share the cycle barrier.
    pub fn set_atomic_signal_store(&self, store: Arc<dyn crate::store::signal_overlay::SignalAtomicStore>) -> Result<(), &'static str> {
        if self.history_notification_hook.get().is_none() { return Err("history notification hook is required") }
        self.atomic_signal_store.set(store).map_err(|_| "atomic Signal store already installed")
    }

    pub fn history_processing_paused(&self) -> bool {
        self.history_notification_hook.get().is_some_and(|hook| hook.history_processing_paused())
    }

    pub fn reserve_history_notification(&self, job: String) -> Option<HistoryNotificationLease> {
        HistoryNotificationLease::acquire(self.history_notification_hook.get()?.clone(), job)
    }

    /// Replay every job from a proven stanza commit. Failure leaves the caller
    /// responsible for withholding the stanza acknowledgement.
    pub async fn replay_signal_stanza_jobs(
        self: &Arc<Self>,
        store: &dyn crate::store::signal_overlay::SignalAtomicStore,
        jobs: &[String],
    ) -> Result<(), String> {
        for job in jobs {
            let envelope = store.load_signal_notification(job).await?;
            if envelope.notification.kind == crate::store::signal_overlay::SignalEnvelopeKind::Unknown {
                return Err("unknown Signal output must remain pending for interpretation".into());
            }
            if envelope.notification.kind == crate::store::signal_overlay::SignalEnvelopeKind::Message {
                self.replay_stored_inbound_message(store, job).await?;
                continue;
            }
            self.validate_stored_inbound(&envelope).await?;
            let node = wacore_binary::OwnedNodeRef::new(envelope.node_bytes).map_err(|e| e.to_string())?;
            let message_id = node.get().attrs().optional_string("id").ok_or("stanza id missing")?.into_owned();
            let lease = self.reserve_history_notification(job.clone()).ok_or_else(|| "history notification is already being processed or hook is unavailable".to_string())?;
            self.replay_reserved_history_notification(message_id, job.clone(), envelope.notification.plaintext.to_vec(), envelope.notification.padding_version, lease).await?;
        }
        Ok(())
    }

    pub async fn replay_history_notification(self: &Arc<Self>, message_id: String, job: String, plaintext: Vec<u8>, padding_version: u8) -> Result<(), String> {
        if self.skip_history_sync_enabled() { return Err("history sync is configured to skip".into()); }
        let (_, notification) = wacore::messages::decode_plaintext_detached_history_sync(plaintext, padding_version).map_err(|e| e.to_string())?;
        let notification = notification.ok_or("Stored envelope has no history notification")?;
        self.handle_history_sync_with_lease(message_id, notification, Some(job), None).await
    }

    /// Recover the downloaded RAW blob for a durable history-notification job
    /// without running the history parser or semantic consumer. The caller must
    /// hold the job's recovery lease and provide the original authenticated
    /// notification plaintext. `Ok(false)` means the integration declined
    /// early receipt; the job remains pending for a later retry.
    pub async fn replay_raw_history_notification(
        self: &Arc<Self>, message_id: String, job: String, plaintext: Vec<u8>, padding_version: u8,
    ) -> Result<bool, String> {
        if self.history_processing_paused() { return Err("history processing is paused".into()); }
        if self.is_shutting_down() || self.skip_history_sync_enabled() {
            return Err("RAW history replay unavailable".into());
        }
        let hook = self.history_notification_hook.get().ok_or("history notification hook unavailable")?;
        let (_, notification) = wacore::messages::decode_plaintext_detached_history_sync(plaintext, padding_version)
            .map_err(|error| { log::warn!("RAW history recovery stage=decode class=failed"); error.to_string() })?;
        let notification = notification.ok_or("stored job has no history notification")?;
        let blob = match hook.load_preserved_history_blob(self, &job).await? {
            Some(blob) => blob,
            None => match notification.inline_payload {
                Some(bytes) => bytes,
                None => {
                    if !self.is_connected() { return Err("client disconnected before history download".into()); }
                    Bytes::from(self.download(&notification.notification).await.map_err(|error| { log::warn!("RAW history recovery stage=download class=failed"); error.to_string() })?)
                }
            },
        };
        hook.preserve_downloaded_blob(&job, &blob).await.map_err(|error| { log::warn!("RAW history recovery stage=persist class=failed"); error })?;
        match hook.accept_raw_history_sync(self, &job, &blob).await.map_err(|error| { log::warn!("RAW history recovery stage=proof class=failed"); error })? {
            RawHistorySyncDisposition::Deferred => { log::warn!("RAW history recovery stage=proof class=deferred"); Ok(false) },
            RawHistorySyncDisposition::Durable(guard) => {
                send_guarded_raw_history_receipt(guard, self.send_protocol_receipt(
                    message_id, crate::types::presence::ReceiptType::HistorySync,
                )).await?;
                log::info!("RAW history recovery stage=receipt class=confirmed");
                // Do not settle the Signal job: protocol metadata processing
                // and any future interpretation remain separately recoverable.
                Ok(true)
            }
        }
    }

    pub async fn replay_reserved_history_notification(self: &Arc<Self>, message_id: String, job: String, plaintext: Vec<u8>, padding_version: u8, lease: HistoryNotificationLease) -> Result<(), String> {
        if self.skip_history_sync_enabled() { return Err("history sync is configured to skip".into()); }
        if lease.job != job || !self.history_notification_hook.get().is_some_and(|hook| Arc::ptr_eq(hook, &lease.hook)) { return Err("History notification reservation does not match".into()); }
        let (_, notification) = wacore::messages::decode_plaintext_detached_history_sync(plaintext, padding_version).map_err(|e| e.to_string())?;
        let notification = notification.ok_or("Stored envelope has no history notification")?;
        self.handle_history_sync_with_lease(message_id, notification, Some(job), Some(lease)).await
    }
}

const HISTORY_MSG_SECRET_SIZE: usize = wacore::reporting_token::MESSAGE_SECRET_SIZE;

pub(crate) struct HistorySyncDecision {
    accepted: bool,
    completion: oneshot::Sender<Result<(), String>>,
}

pub(crate) struct HistorySyncAckRegistry {
    sender: async_lock::Mutex<Option<async_channel::Sender<HistorySyncDelivery>>>,
    next_token: AtomicU64,
}

pub(crate) fn new_history_sync_ack_registry() -> HistorySyncAckRegistry {
    HistorySyncAckRegistry {
        sender: async_lock::Mutex::new(None),
        next_token: AtomicU64::new(1),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HistorySyncDeliveryToken(u64);

pub struct HistorySyncDelivery {
    token: HistorySyncDeliveryToken,
    payload: LazyHistorySync,
    notification_job: Option<String>,
    decision: oneshot::Sender<HistorySyncDecision>,
}

#[cfg(feature = "test-helpers")]
pub struct TestHistoryReceipt(oneshot::Receiver<HistorySyncDecision>);

#[cfg(feature = "test-helpers")]
impl TestHistoryReceipt {
    pub async fn complete(self, result: Result<(), String>) -> Result<bool, String> {
        let decision = self.0.await.map_err(|_| "delivery dropped".to_string())?;
        let accepted = decision.accepted;
        decision.completion.send(result).map_err(|_| "receiver dropped".to_string())?;
        Ok(accepted)
    }
}

#[cfg(feature = "test-helpers")]
pub fn test_history_delivery(payload: LazyHistorySync, token: u64) -> (HistorySyncDelivery, TestHistoryReceipt) {
    let (decision, receiver) = oneshot::channel();
    (HistorySyncDelivery { token: HistorySyncDeliveryToken(token), payload, notification_job: None, decision }, TestHistoryReceipt(receiver))
}

impl HistorySyncDelivery {
    pub fn token(&self) -> HistorySyncDeliveryToken {
        self.token
    }
    pub fn payload(&self) -> &LazyHistorySync {
        &self.payload
    }
    /// Durable source notification job, if the integration persisted one.
    pub fn notification_job(&self) -> Option<&str> {
        self.notification_job.as_deref()
    }
    pub async fn acknowledge(self) -> Result<(), String> {
        self.settle(true).await
    }
    pub async fn reject(self) -> Result<(), String> {
        self.settle(false).await
    }
    async fn settle(self, accepted: bool) -> Result<(), String> {
        let (completion, result) = oneshot::channel();
        self.decision
            .send(HistorySyncDecision {
                accepted,
                completion,
            })
            .map_err(|_| {
                "The history sync worker stopped before receiving its decision".to_string()
            })?;
        result.await.map_err(|_| "The history sync worker stopped before reporting the receipt outcome; delivery is unknown".to_string())?
    }
}

pub struct HistorySyncReceiver(async_channel::Receiver<HistorySyncDelivery>);
impl HistorySyncReceiver {
    pub async fn recv(&self) -> Result<HistorySyncDelivery, async_channel::RecvError> {
        self.0.recv().await
    }
}

enum HistorySyncAckOutcome {
    Decision(HistorySyncDecision),
    ConsumerDropped,
    Shutdown,
}

async fn wait_for_history_sync_ack(
    receiver: oneshot::Receiver<HistorySyncDecision>,
    shutdown: impl Future<Output = ()>,
) -> HistorySyncAckOutcome {
    use futures::future::{Either, select};
    match select(Box::pin(shutdown), receiver).await {
        Either::Right((Ok(decision), _)) => HistorySyncAckOutcome::Decision(decision),
        Either::Right((Err(_), _)) => HistorySyncAckOutcome::ConsumerDropped,
        Either::Left(((), _)) => HistorySyncAckOutcome::Shutdown,
    }
}

async fn complete_history_sync_decision(
    decision: HistorySyncDecision,
    receipt: impl Future<Output = Result<(), String>>,
    shutdown: impl Future<Output = ()>,
) -> bool {
    use futures::future::{Either, select};
    let result = if decision.accepted {
        match select(Box::pin(shutdown), Box::pin(receipt)).await {
            Either::Right((result, _)) => result,
            Either::Left(((), _)) => {
                Err("Shutdown interrupted receipt transmission; delivery is unknown".into())
            }
        }
    } else {
        Ok(())
    };
    let accepted = decision.accepted && result.is_ok();
    let _ = decision.completion.send(result);
    accepted
}

async fn history_receipt_if_needed(
    already_sent: bool,
    receipt: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    if already_sent { Ok(()) } else { receipt.await }
}

impl Client {
    /// Register the unique bounded history-sync consumer before connecting.
    pub async fn subscribe_history_sync(
        &self,
        capacity: usize,
    ) -> Result<HistorySyncReceiver, String> {
        if capacity == 0 {
            return Err("History sync capacity must be positive".into());
        }
        if self.is_connected() {
            return Err("Register the history sync consumer before connecting".into());
        }
        let mut current = self.history_sync_acknowledgements.sender.lock().await;
        if current.as_ref().is_some_and(|sender| !sender.is_closed()) {
            return Err("A history sync consumer is already registered".into());
        }
        let (sender, receiver) = async_channel::bounded(capacity);
        *current = Some(sender);
        Ok(HistorySyncReceiver(receiver))
    }
}

/// Immutable seed policy snapshot shared by the streaming filter and the
/// persistence pass. Keeping one snapshot prevents a long parse from applying
/// different time boundaries at its two stages.
#[derive(Clone, Copy)]
struct HistorySecretSeedConfig {
    enabled: bool,
    policy: MsgSecretPolicy,
    retention: MsgSecretRetention,
    now: i64,
}

impl HistorySecretSeedConfig {
    fn snapshot(config: &crate::cache_config::CacheConfig) -> Self {
        Self {
            enabled: config.seed_msg_secrets_from_history,
            policy: config.msg_secret_policy,
            retention: config.msg_secret_retention,
            now: wacore::time::now_secs(),
        }
    }

    #[inline]
    fn accepts_secret(self, secret_len: usize) -> bool {
        self.enabled && self.policy.persists() && secret_len == HISTORY_MSG_SECRET_SIZE
    }

    fn retained_class(
        self,
        secret_len: usize,
        chat_is_bot: bool,
        is_bot_invocation: bool,
        is_poll_or_event: bool,
        timestamp: Option<u64>,
    ) -> Option<RetentionClass> {
        if !self.accepts_secret(secret_len) {
            return None;
        }
        let class = wacore::msg_secret::classify_from_flags(
            chat_is_bot || is_bot_invocation,
            is_poll_or_event,
        );
        if self.policy.bot_only() && class != RetentionClass::Bot {
            return None;
        }
        if self.policy.prunes()
            && !wacore::msg_secret::within_seed_horizon(&self.retention, class, timestamp, self.now)
        {
            return None;
        }
        Some(class)
    }
}

/// Builds the store's final representation directly from each borrowed core
/// record. The parsed chat is cached per conversation; valid history syncs no
/// longer allocate an intermediate record or parse the same JID per message.
struct HistorySecretSeedCollector {
    config: HistorySecretSeedConfig,
    own_pn: Option<Jid>,
    own_lid: Option<Jid>,
    last_chat_id: String,
    last_chat_is_bot: Option<bool>,
    last_chat: Option<Jid>,
    last_chat_non_ad_id: Option<Arc<str>>,
    entries: Vec<MsgSecretEntry>,
}

impl HistorySecretSeedCollector {
    fn new(config: HistorySecretSeedConfig, own_pn: Option<Jid>, own_lid: Option<Jid>) -> Self {
        Self {
            config,
            own_pn,
            own_lid,
            last_chat_id: String::new(),
            last_chat_is_bot: None,
            last_chat: None,
            last_chat_non_ad_id: None,
            entries: Vec::new(),
        }
    }

    fn collect(&mut self, record: HistoryMsgSecretRecordRef<'_>) {
        if !self.config.accepts_secret(record.secret.len()) {
            return;
        }

        if self.last_chat_id != record.chat_id {
            self.last_chat_id.clear();
            self.last_chat_id.push_str(record.chat_id);
            self.last_chat = None;
            self.last_chat_non_ad_id = None;
            self.last_chat_is_bot =
                wacore_binary::jid::parse_jid_ref(record.chat_id).map(|chat| chat.is_bot());
            if self.last_chat_is_bot.is_none()
                && let Ok(chat) = record.chat_id.parse::<Jid>()
            {
                self.last_chat_is_bot = Some(chat.is_bot());
                self.last_chat_non_ad_id = Some(Arc::from(chat.to_non_ad_string()));
                self.last_chat = Some(chat);
            }
        }

        let Some(class) = self.config.retained_class(
            record.secret.len(),
            self.last_chat_is_bot.unwrap_or(false),
            record.is_bot_invocation,
            record.is_poll_or_event,
            record.timestamp,
        ) else {
            return;
        };
        let expires_at = wacore::msg_secret::expires_at(
            self.config.policy,
            &self.config.retention,
            class,
            record.timestamp,
            self.config.now,
        );
        let message_ts = record
            .timestamp
            .and_then(|timestamp| i64::try_from(timestamp).ok())
            .unwrap_or(0);

        if self.last_chat.is_none() {
            let Ok(chat) = record.chat_id.parse::<Jid>() else {
                return;
            };
            self.last_chat_is_bot = Some(chat.is_bot());
            self.last_chat_non_ad_id = Some(Arc::from(chat.to_non_ad_string()));
            self.last_chat = Some(chat);
        }
        let (Some(chat), Some(chat_non_ad_id)) =
            (self.last_chat.as_ref(), self.last_chat_non_ad_id.as_ref())
        else {
            return;
        };

        let senders =
            history_msg_secret_senders(chat, record, self.own_pn.as_ref(), self.own_lid.as_ref());
        if senders.iter().all(Option::is_none) {
            return;
        }

        let chat_id = Arc::clone(chat_non_ad_id);
        let msg_id: Arc<str> = Arc::from(record.msg_id);
        let secret = match <&[u8; HISTORY_MSG_SECRET_SIZE]>::try_from(record.secret) {
            Ok(secret) => *secret,
            Err(_) => return,
        };
        for sender in senders.into_iter().flatten() {
            let sender_id = MsgSecretEntry::sender_id_for(chat, &chat_id, &sender);
            self.entries.push(MsgSecretEntry {
                chat: Arc::clone(&chat_id),
                sender: sender_id,
                msg_id: Arc::clone(&msg_id),
                secret,
                expires_at,
                message_ts,
            });
        }
    }

    fn into_entries(self) -> Vec<MsgSecretEntry> {
        self.entries
    }
}

impl HistoryMsgSecretRecordVisitor for &mut HistorySecretSeedCollector {
    fn visit(&mut self, record: HistoryMsgSecretRecordRef<'_>) -> usize {
        let previous_len = self.entries.len();
        self.collect(record);
        self.entries.len() - previous_len
    }

    fn reserve(&mut self, additional: usize) {
        self.entries.reserve(additional);
    }

    fn retained_item_size(&self) -> Option<std::num::NonZeroUsize> {
        std::num::NonZeroUsize::new(size_of::<MsgSecretEntry>())
    }
}

impl Client {
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.history_sync", level = "debug", skip_all, fields(msg_id = %message_id)))]
    pub(crate) async fn handle_history_sync(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
        job: Option<String>,
    ) {
        let _ = self.handle_history_sync_with_lease(message_id, notification, job, None).await;
    }

    async fn handle_history_sync_with_lease(
        self: &Arc<Self>, message_id: String, notification: DetachedHistorySyncNotification,
        job: Option<String>, reserved: Option<HistoryNotificationLease>,
    ) -> Result<(), String> {
        if self.history_processing_paused() { return Err("history processing is paused".into()); }
        if self.is_shutting_down() {
            log::debug!(
                "Dropping history sync {} during shutdown (Type: {:?})",
                message_id,
                notification.notification.sync_type
            );
            return Err("history sync unavailable during shutdown".into());
        }

        if self.skip_history_sync_enabled() {
            log::debug!(
                "Skipping history sync for message {} (Type: {:?})",
                message_id,
                notification.notification.sync_type
            );
            // Explicit opt-in discards history and confirms it without persistence.
            if let Err(error) = self
                .send_protocol_receipt(message_id, crate::types::presence::ReceiptType::HistorySync)
                .await
            {
                log::warn!("Failed to send skipped history receipt: {error}");
            }
            return Err("history sync is configured to skip".into());
        }

        let lease = match (reserved, job.as_ref(), self.history_notification_hook.get()) {
            (Some(lease), _, _) => Some(lease),
            (None, Some(job), Some(hook)) => match HistoryNotificationLease::acquire(hook.clone(), job.clone()) {
                Some(lease) => Some(lease),
                // A concurrent holder is already responsible for this durable
                // notification. Do not create a duplicate task.
                None => return Ok(()),
            },
            _ => None,
        };

        // Enqueue a MajorSyncTask for the dedicated sync worker to consume.
        let payload_bytes = notification.inline_payload.as_ref().map_or(0, Bytes::len);
        let tracker = self.begin_history_sync_task(payload_bytes);
        let task = crate::sync_task::MajorSyncTask::HistorySync {
            message_id,
            notification: Box::new(notification),
            tracker,
            job,
            lease,
        };
        if let Err(e) = self.major_sync_task_sender.send(task).await {
            if self.is_shutting_down() {
                log::debug!("Dropping history sync task during shutdown: {e}");
            } else {
                log::error!("Failed to enqueue history sync task: {e}");
            }
            return Err("history sync queue unavailable".into());
        }
        Ok(())
    }

    /// Extract internal history metadata, then deliver the lazy payload to the
    /// registered consumer for durable processing and receipt settlement.
    #[cfg(test)]
    pub(crate) async fn process_history_sync_task(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
    ) {
        let payload_bytes = notification.inline_payload.as_ref().map_or(0, Bytes::len);
        let mut tracker = self.begin_history_sync_task(payload_bytes);
        self.process_history_sync_task_tracked(message_id, notification, &mut tracker, None)
            .await;
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.history_sync_task", level = "debug", skip_all, fields(msg_id = %message_id)))]
    pub(crate) async fn process_history_sync_task_tracked(
        self: &Arc<Self>,
        message_id: String,
        notification: DetachedHistorySyncNotification,
        tracker: &mut crate::sync_task::HistorySyncTaskTracker,
        job: Option<String>,
    ) {
        if self.history_processing_paused() { return; }
        if self.is_shutting_down() {
            log::debug!("Aborting history sync {} before processing", message_id);
            return;
        }

        let DetachedHistorySyncNotification {
            mut notification,
            inline_payload,
        } = notification;

        log::info!(
            "Processing history sync for message {} (Size: {}, Type: {:?})",
            message_id,
            notification.file_length.unwrap_or(0),
            notification.sync_type
        );

        // Prefer already-preserved bytes on replay: the media URL may expire
        // after the receipt. An invalid association is not a cache miss.
        let preserved = match (job.as_deref(), self.history_notification_hook.get()) {
            (Some(job), Some(hook)) => match hook.load_preserved_history_blob(self, job).await {
                Ok(value) => value,
                Err(error) => {
                    log::warn!("History sync preserved blob is unavailable or invalid: {error}");
                    return;
                }
            },
            _ => None,
        };
        // Use take() to avoid cloning large payloads - moves ownership instead
        let (compressed_data, payload_bytes) = if let Some(blob) = preserved {
            let payload_bytes = blob.len();
            (blob, payload_bytes)
        } else if let Some(inline_payload) = inline_payload {
            log::info!(
                "Found inline history sync payload ({} bytes). Using directly.",
                inline_payload.len()
            );
            let payload_bytes = inline_payload.len();
            (inline_payload, payload_bytes)
        } else {
            log::info!("Downloading external history sync blob...");
            if self.is_shutting_down() || !self.is_connected() {
                log::debug!(
                    "Aborting history sync {} before blob download: client disconnected",
                    message_id
                );
                return;
            }
            // The native in-memory downloader streams decryption and safely
            // pre-sizes its fresh retry buffer from the declared file length.
            // Reuse it here so a ~1 MiB history blob does not climb the Vec
            // doubling ladder (1 MiB -> 2 MiB) on every successful download.
            match self.download(&notification).await {
                Ok(bytes) => {
                    log::info!("Successfully downloaded history sync blob.");
                    // Payload accounting uses logical compressed bytes for
                    // both owned Vecs and shared Bytes slices. Bytes does not
                    // expose the capacity of its backing allocation.
                    let payload_bytes = bytes.len();
                    (Bytes::from(bytes), payload_bytes)
                }
                Err(e) => {
                    if self.is_shutting_down() {
                        log::debug!(
                            "History sync blob download aborted during shutdown: {:?}",
                            e
                        );
                    } else {
                        log::error!("Failed to download history sync blob: {:?}", e);
                    }
                    return;
                }
            }
        };
        tracker.set_payload_bytes(payload_bytes);

        let mut raw_receipt_sent = false;
        if let Some(hook) = self.history_notification_hook.get() {
            let Some(job) = job.as_deref() else {
                log::warn!("History sync has no durable notification; leaving delivery unacknowledged");
                return;
            };
            if hook.preserve_downloaded_blob(job, &compressed_data).await.is_err() {
                log::warn!("History sync blob could not be preserved; leaving delivery unacknowledged");
                return;
            }
            match hook.accept_raw_history_sync(self, job, &compressed_data).await {
                Ok(disposition) => match confirm_raw_history_delivery(disposition, self.send_protocol_receipt(
                    message_id.clone(), crate::types::presence::ReceiptType::HistorySync,
                )).await {
                    Ok(true) => raw_receipt_sent = true,
                    Ok(false) => {
                        log::warn!("History sync durability is unconfirmed; leaving delivery unacknowledged");
                        return;
                    }
                    Err(error) => {
                        log::warn!("Failed to confirm durable history sync: {error}");
                        return;
                    }
                },
                Err(error) => {
                    log::warn!("History sync durability check failed: {error}");
                    return;
                }
            }
        }

        if raw_receipt_sent && self.history_notification_hook.get().is_some_and(|hook| hook.raw_history_only()) {
            return;
        }

        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let own_pn = device_snapshot.pn.as_ref().map(|jid| jid.to_non_ad());
        let own_lid = device_snapshot.lid.as_ref().map(|jid| jid.to_non_ad());
        let own_user = own_pn.as_ref().map(|jid| jid.user.clone());
        let secret_seed_config = HistorySecretSeedConfig::snapshot(&self.cache_config);
        let mut secret_collector =
            HistorySecretSeedCollector::new(secret_seed_config, own_pn, own_lid);

        // Carry the compressed input through without an additional copy or inflate.
        // Small blobs (PushName, Recent): decode inline to avoid spawn_blocking overhead.
        // Large blobs: use blocking thread to avoid stalling the async runtime.
        const INLINE_THRESHOLD: usize = 256 * 1024;
        let parse_result = if compressed_data.len() < INLINE_THRESHOLD {
            let result = process_history_sync_bytes_with_record_sink(
                compressed_data,
                own_user.as_deref(),
                true,
                &mut secret_collector,
            );
            Some((result, secret_collector.into_entries()))
        } else {
            let (result_tx, result_rx) = oneshot::channel();
            let blocking_fut = self.runtime.spawn_blocking(Box::new(move || {
                let result = process_history_sync_bytes_with_record_sink(
                    compressed_data,
                    own_user.as_deref(),
                    true,
                    &mut secret_collector,
                );
                let _ = result_tx.send((result, secret_collector.into_entries()));
            }));
            self.runtime
                .spawn(Box::pin(async move {
                    blocking_fut.await;
                }))
                .detach();
            result_rx.await.ok()
        };

        if self.is_shutting_down() {
            log::debug!(
                "Aborting history sync {} after parse during shutdown",
                message_id
            );
            return;
        }

        match parse_result {
            Some((Ok(sync_result), secret_entries)) => {
                log::info!(
                    "Successfully processed HistorySync (message {message_id}); {} conversations",
                    sync_result.conversations_processed
                );

                // Update own push name if found
                if let Some(new_name) = sync_result.own_pushname {
                    log::info!("Updating own push name from history sync to '{new_name}'");
                    self.update_push_name_and_notify(new_name).await;
                }

                // Store NCT salt if found.
                // WA Web: storeNctSaltFromHistorySync in MsgHandlerAction.js
                if let Some(salt) = sync_result.nct_salt {
                    log::info!(
                        "History sync provided NCT salt ({} bytes); applying as backfill only",
                        salt.len()
                    );
                    self.persistence_manager
                        .process_command(
                            wacore::store::commands::DeviceCommand::SetNctSaltFromHistorySync(salt),
                        )
                        .await;
                }

                // Store tctokens extracted during streaming (move to avoid cloning)
                for candidate in sync_result.tc_token_candidates {
                    self.store_tc_token_candidate(candidate).await;
                }

                self.store_history_sync_msg_secret_entries(secret_entries, secret_seed_config)
                    .await;

                // Bulk PN-LID identity seed from field 15; persist and migrations
                // run detached, like the other batch learn paths. `Other`
                // matches WA Web's `learningSource: "other"` for this harvest
                // (WAWebHistorySyncChunk): a conservative seed that only adds
                // new LIDs and never clobbers a live-learned mapping.
                if !sync_result.lid_mappings.is_empty() {
                    let pairs: Vec<(String, String)> = sync_result
                        .lid_mappings
                        .into_iter()
                        .map(|m| (m.lid, m.phone_number))
                        .collect();
                    log::info!(
                        "History sync provided {} PN-LID mappings; learning",
                        pairs.len()
                    );
                    self.learn_lid_pn_mappings_batch(
                        pairs,
                        crate::lid_pn_cache::LearningSource::Other,
                        false,
                    )
                    .await;
                }

                if let Some(compressed) = sync_result.compressed_bytes {
                    let lazy_hs = LazyHistorySync::new(
                        compressed,
                        sync_result.decompressed_size,
                        notification.sync_type.map(|t| t as i32).unwrap_or(0),
                        notification.chunk_order,
                        notification.progress,
                    )
                    .with_peer_data_request_session_id(
                        notification.peer_data_request_session_id.take(),
                    );
                    let sender = self
                        .history_sync_acknowledgements
                        .sender
                        .lock()
                        .await
                        .clone();
                    let Some(sender) = sender else {
                        log::warn!("No history sync consumer; leaving page unacknowledged");
                        return;
                    };
                    let token = match self.history_sync_acknowledgements.next_token.fetch_update(
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                        |value| value.checked_add(1),
                    ) {
                        Ok(value) => HistorySyncDeliveryToken(value),
                        Err(_) => {
                            log::error!("History sync delivery token space exhausted");
                            return;
                        }
                    };
                    let (decision_tx, decision_rx) = oneshot::channel();
                    let delivery = HistorySyncDelivery {
                        token,
                        payload: lazy_hs,
                        notification_job: job.clone(),
                        decision: decision_tx,
                    };
                    use futures::future::{Either, select};
                    match select(
                        Box::pin(sender.send(delivery)),
                        Box::pin(self.shutdown_notifier.listen()),
                    )
                    .await
                    {
                        Either::Left((Ok(()), _)) => {}
                        Either::Left((Err(_), _)) | Either::Right(((), _)) => {
                            log::warn!(
                                "History sync consumer unavailable; leaving page unacknowledged"
                            );
                            return;
                        }
                    }
                    let cancelled = async {
                        let _ = select(
                            Box::pin(sender.closed()),
                            Box::pin(self.shutdown_notifier.listen()),
                        )
                        .await;
                    };
                    match wait_for_history_sync_ack(decision_rx, cancelled).await {
                        HistorySyncAckOutcome::Decision(decision) => {
                            if !decision.accepted {
                                log::warn!(
                                    "History sync {} was rejected by its consumer; leaving it unacknowledged",
                                    message_id
                                );
                            }
                            let completed = complete_history_sync_decision(
                                decision,
                                history_receipt_if_needed(raw_receipt_sent, async {
                                    self.send_protocol_receipt(
                                        message_id.clone(),
                                        crate::types::presence::ReceiptType::HistorySync,
                                    ).await
                                }),
                                async {
                                    let _ = select(
                                        Box::pin(sender.closed()),
                                        Box::pin(self.shutdown_notifier.listen()),
                                    )
                                    .await;
                                },
                            )
                            .await;
                            if completed {
                                if let (Some(job), Some(hook)) = (job.as_deref(), self.history_notification_hook.get()) {
                                    if hook.settled(job).await.is_err() {
                                        log::warn!("Failed to settle durable history notification job");
                                    }
                                }
                            }
                        }
                        HistorySyncAckOutcome::ConsumerDropped => {
                            log::warn!(
                                "History sync {} consumer dropped its acknowledgement; leaving it unacknowledged",
                                message_id
                            );
                        }
                        HistorySyncAckOutcome::Shutdown => {
                            log::debug!(
                                "History sync {} cancelled during shutdown; leaving it unacknowledged",
                                message_id
                            );
                        }
                    }
                }
            }
            Some((Err(e), _)) => {
                log::error!("Failed to process HistorySync data: {:?}", e);
            }
            None => {
                log::error!("History sync blocking task was cancelled");
            }
        }
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.history.secrets.store",
            level = "debug",
            skip_all,
            fields(entries = entries.len() as u64)
        )
    )]
    async fn store_history_sync_msg_secret_entries(
        &self,
        entries: Vec<MsgSecretEntry>,
        seed_config: HistorySecretSeedConfig,
    ) -> usize {
        if !seed_config.enabled {
            // Opt-out of the pairing-time seed; live capture still runs.
            log::debug!(
                target: "Client/MsgSecret",
                "Skipping history-sync msg_secret seed (seed_msg_secrets_from_history = false)"
            );
            return 0;
        }
        if !seed_config.policy.persists() {
            // Disabled: rely on the resolver / app store, seed nothing.
            log::debug!(
                target: "Client/MsgSecret",
                "Skipping history-sync msg_secret seed (policy = {:?})",
                seed_config.policy
            );
            return 0;
        }

        if entries.is_empty() {
            return 0;
        }

        // This is already the final owned batch. Routing it through the live
        // write-behind would retain the Vec alongside its keyed Arc map and
        // flush snapshot; the backend consumes it directly and applies its
        // own bounded statement batching.
        match self
            .persistence_manager
            .backend()
            .put_msg_secrets(entries)
            .await
        {
            Ok(stored) => stored,
            Err(e) => {
                log::warn!("failed to persist history-sync messageSecrets: {e:?}");
                0
            }
        }
    }

    /// Ask the phone to re-upload a history-sync blob whose download failed,
    /// by sending a `<receipt type="server-error" category="peer">` with the
    /// blob's `media_key`.
    ///
    /// WA Web (`WAWebHandleHistorySyncNotification`) sends this on a non-network
    /// download failure; the encrypted payload is the same `ServerErrorReceipt`
    /// used for media retries. Exposed for consumers that detect an undownloadable
    /// or unwanted history-sync chunk and want the phone to re-send it.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.media.history_sync_error_receipt", level = "debug", skip_all, fields(msg_id = %message_id), err(Debug)))]
    pub async fn send_history_sync_server_error_receipt(
        &self,
        message_id: &str,
        media_key: &[u8],
    ) -> Result<(), anyhow::Error> {
        let own_jid = self
            .pn()
            .ok_or(crate::client::ClientError::NotLoggedIn)?
            .to_non_ad();
        let (ciphertext, iv) =
            wacore::media_retry::encrypt_media_retry_receipt(media_key, message_id)?;
        let node = wacore::media_retry::build_history_sync_server_error_receipt(
            &own_jid,
            message_id,
            &ciphertext,
            &iv,
        );
        self.send_node(node).await?;
        Ok(())
    }

    /// Store a tctoken candidate extracted during history sync streaming.
    async fn store_tc_token_candidate(&self, candidate: TcTokenCandidate) {
        let jid: Jid = match candidate.id.parse() {
            Ok(j) => j,
            Err(_) => return,
        };

        let resolved_lid = if jid.is_lid() {
            None
        } else {
            self.lid_pn_cache.get_current_lid(&jid.user).await
        };
        let token_key: &str = resolved_lid.as_deref().unwrap_or(&jid.user);

        let backend = self.persistence_manager.backend();

        // Newer-wins lives in the store now (atomic, lock-free), so concurrent
        // history-sync chunks and the privacy path converge without a
        // get-then-store or a lock.
        if let Err(e) = backend
            .store_received_tc_token(
                token_key,
                &candidate.tc_token,
                candidate.tc_token_timestamp as i64,
            )
            .await
        {
            log::warn!(target: "Client/TcToken", "Failed to store history sync tctoken for {}: {e}", jid.observe());
            return;
        }
        if let Some(sender_ts) = candidate.tc_token_sender_timestamp
            && let Err(e) = backend
                .touch_tc_token_sender_timestamp(token_key, sender_ts as i64)
                .await
        {
            log::warn!(target: "Client/TcToken", "Failed to record history sync sender_timestamp for {}: {e}", jid.observe());
        }
        log::debug!(target: "Client/TcToken", "Stored tctoken from history sync for {} (t={})", jid.observe(), candidate.tc_token_timestamp);
    }
}

/// At most two aliases are persisted for one secret: the account's PN/LID
/// pair for an outgoing message, or an incoming bot chat plus the account LID.
const MAX_HISTORY_SECRET_SENDERS: usize = 2;
type HistorySecretSenders = [Option<Jid>; MAX_HISTORY_SECRET_SENDERS];

fn history_msg_secret_senders(
    chat: &Jid,
    record: HistoryMsgSecretRecordRef<'_>,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
) -> HistorySecretSenders {
    let mut senders = std::array::from_fn(|_| None);

    if record.from_me {
        if let Some(lid) = own_lid {
            push_unique_sender(&mut senders, lid.to_non_ad());
        }
        if let Some(pn) = own_pn {
            push_unique_sender(&mut senders, pn.to_non_ad());
        }
        return senders;
    }

    if chat.is_pn() || chat.is_lid() || chat.is_bot() {
        push_unique_sender(&mut senders, chat.to_non_ad());
        if chat.is_bot()
            && let Some(lid) = own_lid
        {
            push_unique_sender(&mut senders, lid.to_non_ad());
        }
        return senders;
    }

    if let Some(raw_sender) = record.key_participant.or(record.web_msg_participant)
        && let Ok(sender) = raw_sender.parse::<Jid>()
    {
        push_unique_sender(&mut senders, sender.to_non_ad());
    }

    senders
}

fn push_unique_sender(senders: &mut HistorySecretSenders, sender: Jid) {
    if senders.iter().flatten().any(|existing| existing == &sender) {
        return;
    }
    let empty = senders.iter_mut().find(|slot| slot.is_none());
    debug_assert!(empty.is_some(), "history secret sender capacity exhausted");
    if let Some(slot) = empty {
        *slot = Some(sender);
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use buffa::Message as ProtoMessage;
    use flate2::{Compression, write::ZlibEncoder};
    use futures::FutureExt;
    use std::io::Write;
    use std::sync::atomic::Ordering;
    use waproto::whatsapp as wa;
    use waproto::whatsapp::message::HistorySyncNotification;

    struct LeaseTestHook(Arc<std::sync::Mutex<std::collections::HashSet<String>>>);

    #[async_trait::async_trait]
    impl HistoryNotificationHook for LeaseTestHook {
        async fn persist(&self, _: &str, _: &str, _: &str, _: u8, _: &[u8]) -> Result<String, String> { unreachable!() }
        async fn settled(&self, _: &str) -> Result<(), String> { unreachable!() }
        fn claim(&self, job: &str) -> bool { self.0.lock().unwrap().insert(job.to_string()) }
        fn release(&self, job: &str) { self.0.lock().unwrap().remove(job); }
    }

    struct PausedHistoryHook(Arc<std::sync::Mutex<std::collections::HashSet<String>>>);
    #[async_trait::async_trait]
    impl HistoryNotificationHook for PausedHistoryHook {
        async fn persist(&self, _: &str, _: &str, _: &str, _: u8, _: &[u8]) -> Result<String, String> { panic!("gate must not persist") }
        async fn settled(&self, _: &str) -> Result<(), String> { panic!("gate must not settle") }
        fn history_processing_paused(&self) -> bool { true }
        fn claim(&self, job: &str) -> bool { self.0.lock().unwrap().insert(job.to_owned()) }
        fn release(&self, job: &str) { self.0.lock().unwrap().remove(job); }
    }

    #[tokio::test]
    async fn paused_history_blocks_direct_reserved_and_raw_replay_before_io() {
        let client = crate::test_utils::create_test_client_with_name("paused_history_gate").await;
        let active = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        client.set_history_notification_hook(Arc::new(PausedHistoryHook(active.clone()))).unwrap();
        let notification = HistorySyncNotification::default();
        assert_eq!(client.handle_history_sync_with_lease("direct".into(), notification.clone().into(), None, None).await.unwrap_err(), "history processing is paused");
        let lease = client.reserve_history_notification("job".into()).unwrap();
        assert!(active.lock().unwrap().contains("job"));
        assert_eq!(client.handle_history_sync_with_lease("reserved".into(), notification.into(), Some("job".into()), Some(lease)).await.unwrap_err(), "history processing is paused");
        assert!(!active.lock().unwrap().contains("job"));
        assert_eq!(client.replay_raw_history_notification("raw".into(), "job".into(), vec![], 0).await.unwrap_err(), "history processing is paused");
        let jid: Jid = "15551234567@s.whatsapp.net".parse().unwrap();
        assert_eq!(client.fetch_message_history_with_id(&jid, "anchor", false, 1, 10, "request").await.unwrap_err().to_string(), "history processing is paused");
    }

    #[test]
    fn atomic_raw_ingress_requires_explicit_opt_in() {
        use crate::types::durability_hook::{InboundDurabilityError, InboundDurabilityHook, InboundMessage};
        struct DefaultHook;
        #[async_trait::async_trait]
        impl InboundDurabilityHook for DefaultHook {
            async fn on_messages(&self, _: Arc<Client>, _: &[InboundMessage]) -> Result<(), InboundDurabilityError> {
                Ok(())
            }
        }
        assert!(!DefaultHook.atomic_raw_ingress_enabled());
    }

    #[test]
    fn history_notification_lease_is_singleton_across_reconnect_and_released_on_drop() {
        let active = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let first: Arc<dyn HistoryNotificationHook> = Arc::new(LeaseTestHook(active.clone()));
        let reconnect: Arc<dyn HistoryNotificationHook> = Arc::new(LeaseTestHook(active));
        let lease = HistoryNotificationLease::acquire(first, "job".into()).unwrap();
        assert!(HistoryNotificationLease::acquire(reconnect.clone(), "job".into()).is_none());
        drop(lease);
        assert!(HistoryNotificationLease::acquire(reconnect, "job".into()).is_some());
        let restarted: Arc<dyn HistoryNotificationHook> = Arc::new(LeaseTestHook(Arc::default()));
        assert!(HistoryNotificationLease::acquire(restarted, "job".into()).is_some());
    }

    async fn finish_test_history_sync(
        client: &Arc<Client>,
        id: &str,
        notification: HistorySyncNotification,
    ) -> LazyHistorySync {
        let receiver = client.subscribe_history_sync(4).await.unwrap();
        let worker = client.process_history_sync_task(id.to_string(), notification.into());
        let consumer = async {
            let delivery = receiver.recv().await.unwrap();
            let payload = delivery.payload().clone();
            delivery.reject().await.unwrap();
            payload
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let (_, payload) = tokio::join!(worker, consumer);
            payload
        })
        .await
        .expect("history worker and test consumer must settle")
    }

    fn test_delivery(token: u64) -> (HistorySyncDelivery, oneshot::Receiver<HistorySyncDecision>) {
        let (decision, receiver) = oneshot::channel();
        (
            HistorySyncDelivery {
                token: HistorySyncDeliveryToken(token),
                payload: LazyHistorySync::new(Bytes::from_static(b"payload"), 7, 1, None, None),
                notification_job: None,
                decision,
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn raw_history_receipt_requires_commit_before_parser() {
        use std::sync::Mutex;
        struct Guard;
        #[async_trait::async_trait]
        impl RawHistoryReceiptGuard for Guard {
            async fn validate(&self) -> Result<(), String> { Ok(()) }
        }
        let events = Mutex::new(Vec::new());
        let ready = confirm_raw_history_delivery(RawHistorySyncDisposition::Deferred, async {
            events.lock().unwrap().push("receipt");
            Ok(())
        }).await.unwrap();
        if ready { events.lock().unwrap().push("parser"); }
        assert!(events.lock().unwrap().is_empty());

        events.lock().unwrap().push("commit");
        let ready = confirm_raw_history_delivery(RawHistorySyncDisposition::Durable(Box::new(Guard)), async {
            events.lock().unwrap().push("receipt");
            Ok(())
        }).await.unwrap();
        if ready { events.lock().unwrap().push("parser"); }
        assert_eq!(*events.lock().unwrap(), vec!["commit", "receipt", "parser"]);
    }

    #[tokio::test]
    async fn raw_receipt_guard_survives_transport_and_invalid_proof_fails_closed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Guard { held: Arc<AtomicBool>, valid: bool }
        impl Drop for Guard {
            fn drop(&mut self) { self.held.store(false, Ordering::SeqCst); }
        }
        #[async_trait::async_trait]
        impl RawHistoryReceiptGuard for Guard {
            async fn validate(&self) -> Result<(), String> {
                if self.valid { Ok(()) } else { Err("stale proof".into()) }
            }
        }
        let held = Arc::new(AtomicBool::new(true));
        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        let mut pending = Box::pin(send_guarded_raw_history_receipt(
            Box::new(Guard { held: held.clone(), valid: true }),
            async { rx.await.unwrap() },
        ));
        assert!(pending.as_mut().now_or_never().is_none());
        assert!(held.load(Ordering::SeqCst));
        tx.send(Err("transport failed".into())).unwrap();
        assert_eq!(pending.await.unwrap_err(), "transport failed");
        assert!(!held.load(Ordering::SeqCst));

        held.store(true, Ordering::SeqCst);
        let sent = AtomicBool::new(false);
        let result = send_guarded_raw_history_receipt(
            Box::new(Guard { held: held.clone(), valid: false }),
            async { sent.store(true, Ordering::SeqCst); Ok(()) },
        ).await;
        assert_eq!(result.unwrap_err(), "stale proof");
        assert!(!sent.load(Ordering::SeqCst));
        assert!(!held.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn durable_raw_receipt_is_not_sent_twice_and_legacy_errors_propagate() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let result = history_receipt_if_needed(true, async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }).await;
        assert!(result.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let result = history_receipt_if_needed(false, async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("transport failed".to_string())
        }).await;
        assert_eq!(result.unwrap_err(), "transport failed");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn identical_deliveries_are_settled_by_owner_in_reverse_order() {
        let (first, first_rx) = test_delivery(1);
        let (second, second_rx) = test_delivery(2);
        assert!(first.token() != second.token());
        let worker = async {
            let second_decision = second_rx.await.unwrap();
            assert!(!second_decision.accepted);
            second_decision.completion.send(Ok(())).unwrap();
            let first_decision = first_rx.await.unwrap();
            assert!(first_decision.accepted);
            first_decision.completion.send(Ok(())).unwrap();
        };
        let consumer = async {
            second.reject().await.unwrap();
            first.acknowledge().await.unwrap();
        };
        futures::join!(worker, consumer);
    }

    #[tokio::test]
    async fn receipt_outcome_waits_for_transport_and_reports_errors_and_shutdown() {
        let (completion, mut result) = oneshot::channel();
        let (transport_tx, transport_rx) = oneshot::channel::<Result<(), String>>();
        let mut worker = Box::pin(complete_history_sync_decision(
            HistorySyncDecision {
                accepted: true,
                completion,
            },
            async { transport_rx.await.unwrap() },
            futures::future::pending(),
        ));
        assert!(worker.as_mut().now_or_never().is_none());
        assert!(result.try_recv().unwrap().is_none());
        transport_tx.send(Err("socket failed".into())).unwrap();
        worker.await;
        assert_eq!(result.await.unwrap().unwrap_err(), "socket failed");

        let (completion, result) = oneshot::channel();
        complete_history_sync_decision(
            HistorySyncDecision {
                accepted: true,
                completion,
            },
            futures::future::pending(),
            futures::future::ready(()),
        )
        .await;
        assert!(
            result
                .await
                .unwrap()
                .unwrap_err()
                .contains("delivery is unknown")
        );

        let (completion, result) = oneshot::channel();
        complete_history_sync_decision(
            HistorySyncDecision {
                accepted: true,
                completion,
            },
            async { Ok(()) },
            futures::future::pending(),
        )
        .await;
        assert_eq!(result.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn receipt_reject_and_cancel_are_explicit() {
        let (delivery, rx) = test_delivery(1);
        drop(delivery);
        assert!(rx.await.is_err());
        let (delivery, rx) = test_delivery(2);
        drop(rx);
        assert!(
            delivery
                .acknowledge()
                .await
                .unwrap_err()
                .contains("stopped")
        );
        let (completion, result) = oneshot::channel();
        complete_history_sync_decision(
            HistorySyncDecision {
                accepted: false,
                completion,
            },
            async { panic!("rejected receipt must never be sent") },
            futures::future::pending(),
        )
        .await;
        assert_eq!(result.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn subscriber_is_unique_and_channel_is_bounded() {
        let client =
            crate::test_utils::create_test_client_with_name("history_unique_receiver").await;
        assert!(client.subscribe_history_sync(0).await.is_err());
        let receiver = client.subscribe_history_sync(1).await.unwrap();
        assert!(client.subscribe_history_sync(1).await.is_err());
        let sender = client
            .history_sync_acknowledgements
            .sender
            .lock()
            .await
            .clone()
            .unwrap();
        let (first, _) = test_delivery(1);
        let (second, _) = test_delivery(2);
        assert!(sender.send(first).await.is_ok());
        let mut blocked = Box::pin(sender.send(second));
        assert!(blocked.as_mut().now_or_never().is_none());
        drop(receiver);
        assert!(blocked.await.is_err());
        assert!(client.subscribe_history_sync(1).await.is_ok());
    }

    #[tokio::test]
    async fn closing_consumer_aborts_wait_even_if_delivery_is_retained() {
        let (sender, receiver) = async_channel::bounded::<HistorySyncDelivery>(1);
        let (delivery, decision_rx) = test_delivery(1);
        assert!(sender.send(delivery).await.is_ok());
        let delivery = receiver.recv().await.unwrap();
        drop(receiver);
        assert!(matches!(
            wait_for_history_sync_ack(decision_rx, sender.closed()).await,
            HistorySyncAckOutcome::Shutdown
        ));
        assert!(delivery.acknowledge().await.is_err());
    }

    #[tokio::test]
    async fn cancellation_after_decision_does_not_claim_delivery() {
        let (delivery, rx) = test_delivery(1);
        let mut consumer = Box::pin(delivery.acknowledge());
        assert!(consumer.as_mut().now_or_never().is_none());
        let decision = rx.await.unwrap();
        assert!(decision.accepted);
        drop(consumer);
        assert!(
            decision
                .completion
                .send(Err("delivery is unknown".into()))
                .is_err()
        );

        let (delivery, rx) = test_delivery(3);
        let (cancel, cancelled) = oneshot::channel::<()>();
        let worker = async {
            let decision = rx.await.unwrap();
            complete_history_sync_decision(decision, futures::future::pending(), async {
                let _ = cancelled.await;
            })
            .await;
        };
        let consumer = async {
            let mut acknowledgement = Box::pin(delivery.acknowledge());
            assert!(acknowledgement.as_mut().now_or_never().is_none());
            cancel.send(()).unwrap();
            assert!(
                acknowledgement
                    .await
                    .unwrap_err()
                    .contains("delivery is unknown")
            );
        };
        futures::join!(worker, consumer);
    }

    #[tokio::test]
    async fn history_worker_with_no_consumer_returns_without_ack() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.set_skip_history_sync(false);
        let history = wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            ..Default::default()
        };
        let compressed = compress_history_sync(&history);
        let notification = HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.process_history_sync_task("fixture".into(), notification.into()),
        )
        .await
        .expect("worker must not block without a consumer");
        assert!(transport.sent().is_empty());
    }

    #[tokio::test]
    async fn explicit_skip_emits_receipt_without_consumer() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.set_skip_history_sync(true);
        let notification = HistorySyncNotification::default();
        client
            .handle_history_sync("fixture".into(), notification.into(), None)
            .await;
        assert_eq!(transport.sent().len(), 1);
        let node = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(node.tag(), "receipt");
    }

    #[tokio::test]
    async fn delivery_ack_waits_for_actual_mock_transport_receipt() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.set_connected_for_test(false);
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.set_skip_history_sync(false);
        let receiver = client.subscribe_history_sync(1).await.unwrap();
        client.set_connected_for_test(true);
        let compressed = compress_history_sync(&wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            ..Default::default()
        });
        let notification = HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        };
        let worker = client.process_history_sync_task("fixture".into(), notification.into());
        let consumer = async {
            let delivery = receiver.recv().await.unwrap();
            assert!(transport.sent().is_empty());
            delivery.acknowledge().await.unwrap();
            assert_eq!(transport.sent().len(), 1);
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(worker, consumer);
        })
        .await
        .expect("history receipt must complete");
        assert_eq!(
            crate::test_utils::decode_sent_iq(&transport, 0).await.tag(),
            "receipt"
        );
    }

    #[tokio::test]
    async fn identical_live_deliveries_settle_in_reverse_without_cross_ack() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.set_connected_for_test(false);
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        let receiver = client.subscribe_history_sync(2).await.unwrap();
        client.set_connected_for_test(true);
        let compressed = compress_history_sync(&wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            ..Default::default()
        });
        let notification = HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        };
        let first = client.process_history_sync_task("first".into(), notification.clone().into());
        let second = client.process_history_sync_task("second".into(), notification.into());
        let consumer = async {
            let a = receiver.recv().await.unwrap();
            let b = receiver.recv().await.unwrap();
            assert!(a.token() != b.token());
            b.reject().await.unwrap();
            assert!(transport.sent().is_empty());
            a.acknowledge().await.unwrap();
            assert_eq!(transport.sent().len(), 1);
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(first, second, consumer);
        })
        .await
        .expect("concurrent pages must settle");
    }

    fn compress_history_sync(history_sync: &wa::HistorySync) -> Vec<u8> {
        let raw = history_sync.encode_to_vec();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).expect("zlib write");
        encoder.finish().expect("zlib finish")
    }

    fn sender_record(from_me: bool) -> HistoryMsgSecretRecordRef<'static> {
        HistoryMsgSecretRecordRef {
            conversation_index: 0,
            chat_id: "",
            from_me,
            key_participant: None,
            web_msg_participant: None,
            msg_id: "M",
            secret: &[],
            timestamp: None,
            is_poll_or_event: false,
            is_bot_invocation: false,
        }
    }

    #[test]
    fn fixed_sender_capacity_covers_outgoing_and_incoming_bot_aliases() {
        let pn: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let lid: Jid = "111222333444555@lid".parse().unwrap();
        let bot: Jid = "867051314767696@bot".parse().unwrap();

        let outgoing = history_msg_secret_senders(&bot, sender_record(true), Some(&pn), Some(&lid));
        assert_eq!(
            outgoing.into_iter().flatten().collect::<Vec<_>>(),
            vec![lid.to_non_ad(), pn.to_non_ad()],
            "outgoing messages return before the chat-alias branch"
        );

        let incoming =
            history_msg_secret_senders(&bot, sender_record(false), Some(&pn), Some(&lid));
        assert_eq!(
            incoming.into_iter().flatten().collect::<Vec<_>>(),
            vec![bot.to_non_ad(), lid.to_non_ad()],
            "incoming bot messages retain the chat and account-LID aliases"
        );
    }

    #[test]
    fn collector_refreshes_chat_cache_when_id_changes_within_conversation() {
        const CONVERSATION_INDEX: usize = 0;
        const FIRST_CHAT: &str = "15550000001@s.whatsapp.net";
        const FIRST_MSG_ID: &str = "FIRST";
        const SECOND_CHAT: &str = "15550000002@s.whatsapp.net";
        const SECOND_MSG_ID: &str = "SECOND";
        const SECRET: [u8; HISTORY_MSG_SECRET_SIZE] = [0x5a; HISTORY_MSG_SECRET_SIZE];
        let config = HistorySecretSeedConfig {
            enabled: true,
            policy: MsgSecretPolicy::Full,
            retention: MsgSecretRetention::default(),
            now: 0,
        };
        let mut collector = HistorySecretSeedCollector::new(config, None, None);

        for (chat_id, msg_id) in [(FIRST_CHAT, FIRST_MSG_ID), (SECOND_CHAT, SECOND_MSG_ID)] {
            collector.collect(HistoryMsgSecretRecordRef {
                conversation_index: CONVERSATION_INDEX,
                chat_id,
                from_me: false,
                key_participant: None,
                web_msg_participant: None,
                msg_id,
                secret: &SECRET,
                timestamp: None,
                is_poll_or_event: false,
                is_bot_invocation: false,
            });
        }

        let entries = collector.into_entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].chat.as_ref(), FIRST_CHAT);
        assert_eq!(entries[0].sender, entries[0].chat);
        assert_eq!(entries[1].chat.as_ref(), SECOND_CHAT);
        assert_eq!(entries[1].sender, entries[1].chat);
    }

    #[tokio::test]
    async fn process_history_sync_task_stores_message_secrets_without_handlers() {
        let client = crate::test_utils::create_test_client_with_name("history_msg_secret").await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.is_running.store(true, Ordering::Relaxed);

        let chat = "5511777776666@s.whatsapp.net";
        let parent_id = "HIST_PARENT";
        let secret = vec![0x44u8; 32];
        let history_sync = wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            conversations: vec![wa::Conversation {
                id: chat.to_string(),
                messages: vec![wa::HistorySyncMsg {
                    message: buffa::MessageField::some(wa::WebMessageInfo {
                        key: buffa::MessageField::some(wa::MessageKey {
                            remote_jid: Some(chat.to_string()),
                            from_me: Some(false),
                            id: Some(parent_id.to_string()),
                            participant: None,
                        }),
                        message: buffa::MessageField::some(wa::Message {
                            conversation: Some("historical".to_string()),
                            ..Default::default()
                        }),
                        message_secret: Some(secret.clone()),
                        ..Default::default()
                    }),
                    msg_order_id: Some(1),
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let compressed = compress_history_sync(&history_sync);
        let notification = HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        };

        finish_test_history_sync(&client, "HIST_SYNC_SECRET", notification).await;

        let got = client
            .persistence_manager
            .backend()
            .get_msg_secret(chat, chat, parent_id)
            .await
            .unwrap();
        assert_eq!(got, Some(secret));
    }

    #[tokio::test]
    async fn process_history_sync_task_learns_lid_mappings() {
        let client = crate::test_utils::create_test_client_with_name("history_lid_mappings").await;
        client.is_running.store(true, Ordering::Relaxed);

        let history_sync = wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            phone_number_to_lid_mappings: vec![wa::PhoneNumberToLIDMapping {
                pn_jid: Some("5511777776666@s.whatsapp.net".to_string()),
                lid_jid: Some("111222333444555@lid".to_string()),
            }],
            ..Default::default()
        };
        let compressed = compress_history_sync(&history_sync);
        let notification = HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        };

        finish_test_history_sync(&client, "HIST_SYNC_LID", notification).await;

        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid("5511777776666")
                .await
                .as_deref(),
            Some("111222333444555"),
            "history-sync mapping must be learned into the LID-PN cache"
        );
    }

    #[tokio::test]
    async fn process_history_sync_task_dispatches_compressed_lazy_event() {
        let client = crate::test_utils::create_test_client_with_name("history_lazy_event").await;
        client.is_running.store(true, Ordering::Relaxed);

        let chat = "5511777776666@s.whatsapp.net";
        let history_sync = wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            conversations: vec![wa::Conversation {
                id: chat.to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let raw_len = history_sync.encode_to_vec().len();
        let compressed = compress_history_sync(&history_sync);
        let compressed_copy = compressed.clone();
        let notification = HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        };

        let lazy = finish_test_history_sync(&client, "HIST_LAZY_EVENT", notification).await;

        // The event carries the original compressed payload plus the exact
        // inflated size, and every consumption path works.
        assert_eq!(lazy.compressed_bytes().as_ref(), &compressed_copy[..]);
        assert_eq!(lazy.decompressed_size(), raw_len);
        let decoded = lazy.get().expect("decodes");
        assert_eq!(decoded.conversations[0].id, chat);
        let mut stream = lazy.stream();
        assert_eq!(
            stream.next_conversation().unwrap().unwrap().id,
            chat,
            "stream still works after get()"
        );
    }

    #[tokio::test]
    async fn process_history_sync_task_stores_bot_dm_secret_alias() {
        let client =
            crate::test_utils::create_test_client_with_name("history_bot_msg_secret").await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetLid(Some(
                "999888777666555:0@lid".parse().unwrap(),
            )))
            .await;
        client.is_running.store(true, Ordering::Relaxed);

        let chat = "867051314767696@bot";
        let parent_id = "HIST_BOT_PARENT";
        let secret = vec![0x61u8; 32];
        let history_sync = wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            conversations: vec![wa::Conversation {
                id: chat.to_string(),
                messages: vec![wa::HistorySyncMsg {
                    message: buffa::MessageField::some(wa::WebMessageInfo {
                        key: buffa::MessageField::some(wa::MessageKey {
                            remote_jid: Some(chat.to_string()),
                            from_me: Some(false),
                            id: Some(parent_id.to_string()),
                            participant: None,
                        }),
                        message: buffa::MessageField::some(wa::Message {
                            conversation: Some("bot historical".to_string()),
                            ..Default::default()
                        }),
                        message_secret: Some(secret.clone()),
                        ..Default::default()
                    }),
                    msg_order_id: Some(1),
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let compressed = compress_history_sync(&history_sync);
        let notification = HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        };

        finish_test_history_sync(&client, "HIST_SYNC_BOT_SECRET", notification).await;

        let backend = client.persistence_manager.backend();
        let primary = backend.get_msg_secret(chat, chat, parent_id).await.unwrap();
        let alias = backend
            .get_msg_secret(chat, "999888777666555@lid", parent_id)
            .await
            .unwrap();

        assert_eq!(primary, Some(secret.clone()));
        assert_eq!(alias, Some(secret));
    }

    /// One inbound history message in `chat`, stamped at `ts_secs`, optionally a
    /// poll-creation message, carrying `secret`.
    fn history_msg(
        chat: &str,
        msg_id: &str,
        secret: &[u8],
        ts_secs: u64,
        is_poll: bool,
    ) -> wa::HistorySyncMsg {
        let message = if is_poll {
            wa::Message {
                poll_creation_message: buffa::MessageField::some(
                    wa::message::PollCreationMessage::default(),
                ),
                ..Default::default()
            }
        } else {
            wa::Message {
                conversation: Some("historical".to_string()),
                ..Default::default()
            }
        };
        wa::HistorySyncMsg {
            message: buffa::MessageField::some(wa::WebMessageInfo {
                key: buffa::MessageField::some(wa::MessageKey {
                    remote_jid: Some(chat.to_string()),
                    from_me: Some(false),
                    id: Some(msg_id.to_string()),
                    participant: None,
                }),
                message: buffa::MessageField::some(message),
                message_secret: Some(secret.to_vec()),
                message_timestamp: Some(ts_secs),
                ..Default::default()
            }),
            msg_order_id: Some(1),
        }
    }

    fn history_notification(
        chat: &str,
        messages: Vec<wa::HistorySyncMsg>,
    ) -> HistorySyncNotification {
        let history_sync = wa::HistorySync {
            sync_type: wa::history_sync::HistorySyncType::INITIAL_BOOTSTRAP,
            conversations: vec![wa::Conversation {
                id: chat.to_string(),
                messages,
                ..Default::default()
            }],
            ..Default::default()
        };
        let compressed = compress_history_sync(&history_sync);
        HistorySyncNotification {
            file_length: Some(compressed.len() as u64),
            sync_type: Some(wa::message::HistorySyncType::INITIAL_BOOTSTRAP),
            initial_hist_bootstrap_inline_payload: Some(compressed),
            ..Default::default()
        }
    }

    async fn seeded_client(name: &str, policy: MsgSecretPolicy) -> Arc<Client> {
        let cfg = crate::cache_config::CacheConfig {
            msg_secret_policy: policy,
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            name,
            Arc::new(crate::test_utils::MockHttpClient),
            cfg,
        )
        .await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.is_running.store(true, Ordering::Relaxed);
        client
    }

    #[tokio::test]
    async fn history_seed_managed_drops_old_text_keeps_recent() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_managed_text", MsgSecretPolicy::Managed).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let old_ts = now - 60 * 86_400; // past the 30d text horizon
        let recent_ts = now - 86_400; // within it

        let notification = history_notification(
            chat,
            vec![
                history_msg(chat, "OLD_TEXT", &[0x11u8; 32], old_ts, false),
                history_msg(chat, "RECENT_TEXT", &[0x22u8; 32], recent_ts, false),
            ],
        );
        finish_test_history_sync(&client, "S1", notification).await;

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend
                .get_msg_secret(chat, chat, "OLD_TEXT")
                .await
                .unwrap(),
            None,
            "a text secret past its 30d horizon must not be seeded"
        );
        assert_eq!(
            backend
                .get_msg_secret(chat, chat, "RECENT_TEXT")
                .await
                .unwrap(),
            Some(vec![0x22u8; 32]),
            "a recent text secret must be seeded"
        );
    }

    #[tokio::test]
    async fn history_seed_managed_keeps_old_poll_within_90d() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_managed_poll", MsgSecretPolicy::Managed).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let ts = now - 60 * 86_400; // past 30d text but within 90d poll/event

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "OLD_POLL", &[0x33u8; 32], ts, true)],
        );
        finish_test_history_sync(&client, "S2", notification).await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "OLD_POLL")
                .await
                .unwrap(),
            Some(vec![0x33u8; 32]),
            "a poll parent within the 90d horizon must be seeded even past 30d"
        );
    }

    #[tokio::test]
    async fn history_seed_full_keeps_old_text() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_full", MsgSecretPolicy::Full).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let old_ts = now - 365 * 86_400; // a year old

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "ANCIENT", &[0x44u8; 32], old_ts, false)],
        );
        finish_test_history_sync(&client, "S3", notification).await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "ANCIENT")
                .await
                .unwrap(),
            Some(vec![0x44u8; 32]),
            "Full seeds everything regardless of age"
        );
    }

    #[tokio::test]
    async fn history_seed_disabled_stores_nothing() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_disabled", MsgSecretPolicy::Disabled).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "ANY", &[0x55u8; 32], now - 60, false)],
        );
        finish_test_history_sync(&client, "S4", notification).await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "ANY")
                .await
                .unwrap(),
            None,
            "Disabled persists nothing"
        );
    }

    #[tokio::test]
    async fn history_seed_managed_stamps_expires_at_from_message_time() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_expires", MsgSecretPolicy::Managed).await;
        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs();
        let msg_ts = (now - 86_400) as u64; // 1 day old text → expires at msg_ts + 30d

        let notification = history_notification(
            chat,
            vec![history_msg(chat, "RECENT", &[0x66u8; 32], msg_ts, false)],
        );
        finish_test_history_sync(&client, "S5", notification).await;

        let backend = client.persistence_manager.backend();
        // Deadline is msg_ts + 30d ≈ now + 29d: a prune at "now" keeps it.
        backend.delete_expired_msg_secrets(now).await.unwrap();
        assert!(
            backend
                .get_msg_secret(chat, chat, "RECENT")
                .await
                .unwrap()
                .is_some(),
            "row must survive a prune before its deadline"
        );
        // A prune past msg_ts + 30d removes it, proving the deadline tracks
        // message time, not seed time.
        let removed = backend
            .delete_expired_msg_secrets(now + 31 * 86_400)
            .await
            .unwrap();
        assert_eq!(removed, 1);
        assert!(
            backend
                .get_msg_secret(chat, chat, "RECENT")
                .await
                .unwrap()
                .is_none(),
            "row must be pruned once its message-time deadline passes"
        );
    }

    #[tokio::test]
    async fn history_seed_skipped_when_flag_disabled() {
        use crate::cache_config::{CacheConfig, MsgSecretPolicy};
        let cfg = CacheConfig {
            msg_secret_policy: MsgSecretPolicy::Managed,
            seed_msg_secrets_from_history: false,
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "seed_flag_off",
            Arc::new(crate::test_utils::MockHttpClient),
            cfg,
        )
        .await;
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                "5511000000001:0@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client.is_running.store(true, Ordering::Relaxed);

        let chat = "5511777776666@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;
        let notification = history_notification(
            chat,
            vec![history_msg(chat, "RECENT", &[0x77u8; 32], now - 60, false)],
        );
        finish_test_history_sync(&client, "S6", notification).await;

        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_msg_secret(chat, chat, "RECENT")
                .await
                .unwrap(),
            None,
            "seed flag off must skip history seeding even under Managed"
        );
    }

    /// A group message in `chat` from `participant`, optionally carrying
    /// botMetadata (a bot invocation), with `secret`.
    fn group_history_msg(
        chat: &str,
        participant: &str,
        msg_id: &str,
        secret: &[u8],
        ts_secs: u64,
        bot_prompt: bool,
    ) -> wa::HistorySyncMsg {
        let message_context_info = bot_prompt.then(|| wa::MessageContextInfo {
            bot_metadata: buffa::MessageField::some(wa::BotMetadata {
                persona_id: Some("867051314767696".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        wa::HistorySyncMsg {
            message: buffa::MessageField::some(wa::WebMessageInfo {
                key: buffa::MessageField::some(wa::MessageKey {
                    remote_jid: Some(chat.to_string()),
                    from_me: Some(false),
                    id: Some(msg_id.to_string()),
                    participant: Some(participant.to_string()),
                }),
                message: buffa::MessageField::some(wa::Message {
                    extended_text_message: buffa::MessageField::some(
                        wa::message::ExtendedTextMessage {
                            text: Some("hi".into()),
                            ..Default::default()
                        },
                    ),
                    message_context_info: message_context_info.into(),
                    ..Default::default()
                }),
                message_secret: Some(secret.to_vec()),
                message_timestamp: Some(ts_secs),
                ..Default::default()
            }),
            msg_order_id: Some(1),
        }
    }

    #[tokio::test]
    async fn history_seed_botonly_keeps_group_bot_prompt_skips_plain() {
        use crate::cache_config::MsgSecretPolicy;
        let client = seeded_client("seed_botonly_bot", MsgSecretPolicy::BotOnly).await;
        let group = "120363021033254949@g.us";
        let participant = "5511888887777@s.whatsapp.net";
        let now = wacore::time::now_secs() as u64;

        let notification = history_notification(
            group,
            vec![
                group_history_msg(
                    group,
                    participant,
                    "BOT_PROMPT",
                    &[0x88u8; 32],
                    now - 60,
                    true,
                ),
                group_history_msg(
                    group,
                    participant,
                    "PLAIN_GRP",
                    &[0x99u8; 32],
                    now - 60,
                    false,
                ),
            ],
        );
        finish_test_history_sync(&client, "SB", notification).await;

        let backend = client.persistence_manager.backend();
        assert_eq!(
            backend
                .get_msg_secret(group, participant, "BOT_PROMPT")
                .await
                .unwrap(),
            Some(vec![0x88u8; 32]),
            "BotOnly must seed a group bot prompt (botMetadata = bot context)"
        );
        assert_eq!(
            backend
                .get_msg_secret(group, participant, "PLAIN_GRP")
                .await
                .unwrap(),
            None,
            "BotOnly must skip a plain group message"
        );
    }

    #[tokio::test]
    async fn history_sync_tctoken_replaces_byteless_placeholder() {
        let client = crate::test_utils::create_test_client_with_name("history_tctoken_ph").await;
        let backend = client.persistence_manager.backend();

        // Post-send issuance wrote a placeholder: no bytes, token_timestamp is a
        // recent sender epoch (newer than the real token minted earlier).
        backend
            .touch_tc_token_sender_timestamp("555000999", 2000)
            .await
            .unwrap();

        client
            .store_tc_token_candidate(TcTokenCandidate {
                id: "555000999@lid".to_string(),
                tc_token: vec![0xAB, 0xCD],
                tc_token_timestamp: 1000,
                tc_token_sender_timestamp: None,
            })
            .await;

        let stored = backend.get_tc_token("555000999").await.unwrap().unwrap();
        assert_eq!(
            stored.token,
            vec![0xAB, 0xCD],
            "history-sync token must replace the placeholder despite its older timestamp"
        );
        assert_eq!(stored.token_timestamp, 1000);
        assert_eq!(
            stored.sender_timestamp,
            Some(2000),
            "the placeholder's sender bucket must be preserved"
        );
    }

    #[tokio::test]
    async fn history_sync_tctoken_seeds_sender_bucket() {
        let client = crate::test_utils::create_test_client_with_name("history_tctoken_seed").await;
        let backend = client.persistence_manager.backend();

        // No prior local state — the candidate's own sender timestamp seeds it.
        client
            .store_tc_token_candidate(TcTokenCandidate {
                id: "555000998@lid".to_string(),
                tc_token: vec![0x01],
                tc_token_timestamp: 1000,
                tc_token_sender_timestamp: Some(1500),
            })
            .await;

        let stored = backend.get_tc_token("555000998").await.unwrap().unwrap();
        assert_eq!(stored.token, vec![0x01]);
        assert_eq!(stored.sender_timestamp, Some(1500));
    }
}
