use crate::client::Client;
use anyhow::Result;
pub use anyhow::Error as InboundDurabilityError;
use std::sync::Arc;
pub use wacore::types::events::InboundMessage;

/// Authenticated bot output; fields may contain secrets and must only be
/// persisted using protected local storage. Deliberately does not implement
/// Debug or serialization.
pub struct AtomicRawBotOutput {
    pub ordinal: u32,
    pub path: Vec<u32>,
    pub plaintext: Vec<u8>,
    pub message_secret: Vec<u8>,
}

/// Structural description of every encrypted output of a preserved stanza.
/// This is not semantic classification of the plaintext.
pub struct AtomicRawStanzaOutput {
    pub path_version: u8,
    pub ordinal: u32,
    pub path: Vec<u32>,
    pub signal_job_iri: Option<String>,
    pub is_bot: bool,
}

pub struct AtomicRawStanzaEvidence {
    pub stanza_record_iri: String,
    pub outputs: Vec<AtomicRawStanzaOutput>,
}

/// Domain state observed under the logical stanza lease by the semantic gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayDomainBaseline {
    pub subject_iri: String,
    pub last_tx: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayDomainContext {
    pub job_iri: String,
    pub baseline: ReplayDomainBaseline,
    /// Present only for an output authenticated as part of a mixed stanza.
    pub stanza: Option<ReplayDomainStanza>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayDomainStanza {
    pub stanza_record_iri: String,
    pub current_output: ReplayStanzaOutput,
    pub outputs: Vec<ReplayStanzaOutput>,
}

/// Evidence that the current stanza passed local plaintext preflight while
/// holding its logical lease. It does not establish equivalence to prior stanzas.
pub struct ReplayBotPreflight<'a> {
    pub(crate) lease: &'a crate::store::signal_overlay::UninterpretedStanzaLease,
    pub(crate) stanza_record_iri: &'a str,
    pub(crate) plaintext: &'a [u8],
    pub(crate) related: &'a [AuthenticatedBotStanza],
    pub(crate) outputs: &'a [ReplayStanzaOutput],
    pub(crate) current_output: &'a ReplayStanzaOutput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayOutputKind {
    MessageCandidate,
    History,
    SenderKeyControl,
    Replica { original_path: Vec<u32> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayStanzaOutput {
    pub path_version: u8,
    pub path: Vec<u32>,
    pub ordinal: u32,
    pub is_bot: bool,
    pub kind: Option<ReplayOutputKind>,
    pub signal_job_iri: Option<String>,
}

pub struct AuthenticatedBotOutput {
    pub(crate) path: Vec<u32>,
    pub(crate) plaintext: Vec<u8>,
}

impl AuthenticatedBotOutput {
    pub fn path(&self) -> &[u32] { &self.path }
    pub fn plaintext(&self) -> &[u8] { &self.plaintext }
}

pub struct AuthenticatedBotStanza {
    pub(crate) record_iri: String,
    pub(crate) envelope: crate::store::signal_overlay::SignalStanzaEnvelope,
    pub(crate) plaintexts: Vec<Vec<u8>>,
    pub(crate) outputs: Vec<AuthenticatedBotOutput>,
}

impl AuthenticatedBotStanza {
    pub fn record_iri(&self) -> &str { &self.record_iri }
    pub fn envelope(&self) -> &crate::store::signal_overlay::SignalStanzaEnvelope { &self.envelope }
    pub fn plaintexts(&self) -> &[Vec<u8>] { &self.plaintexts }
    pub fn outputs(&self) -> &[AuthenticatedBotOutput] { &self.outputs }
}

impl<'a> ReplayBotPreflight<'a> {
    pub fn lease(&self) -> &crate::store::signal_overlay::UninterpretedStanzaLease { self.lease }
    pub fn stanza_record_iri(&self) -> &str { self.stanza_record_iri }
    pub fn matches_plaintext(&self, plaintext: &[u8]) -> bool { self.plaintext == plaintext }
    pub fn related_stanzas(&self) -> &[AuthenticatedBotStanza] { self.related }
    pub fn outputs(&self) -> &[ReplayStanzaOutput] { self.outputs }
    pub fn current_output(&self) -> &ReplayStanzaOutput { self.current_output }
}

/// Hook invoked for every decrypted inbound user message before it is
/// acknowledged to the server, turning the consumer from at-most-once into
/// at-least-once delivery.
///
/// The transport ack tells the server to drop the message from its offline
/// queue. By default the SDK acks as soon as a message is decrypted, so a crash
/// (or a failed DB write) before the consumer persists the message loses it for
/// good. When a hook is registered, the ack is deferred until the hook returns
/// `Ok`: the decrypted messages are buffered durably first, the hook runs, and
/// only on success are their acks sent and the buffer cleared. On `Err` (or a
/// crash) the messages stay unacked and the server redelivers them on the next
/// connect, where the hook runs again from the buffered copies.
///
/// This is at-least-once, not exactly-once: a crash after the consumer commits
/// but before the ack lands replays the message, so the hook MUST be idempotent.
/// A failed batch is redelivered whole, so a partially-applied batch commit
/// must also be safe to re-run. Deduplicate by the message source AND id —
/// `(info.source.chat, info.source.sender, info.id)` — not `info.id` alone:
/// stanza ids are only unique within a `(chat, sender)`, so two chats can
/// reuse the same id.
///
/// Durable replay across process crashes requires a backend that implements the
/// `ProtocolStore` pending-inbound methods (the bundled `SqliteStore` does).
/// With a backend that does not, the hook still runs and still gates the ack for
/// the live attempt, but a crash mid-commit cannot be replayed.
///
/// The hook is awaited inside the receive pipeline, so a slow hook backpressures
/// inbound processing (the same trade-off as whatsmeow's synchronous ack). Do
/// not perform blocking client operations for a sender present in the batch
/// (e.g. a synchronous reply) — that can deadlock against the per-sender Signal
/// lock held while a 1:1 message is processed; persist and return, and spawn
/// any reply.
///
/// Scope and known limitations:
/// - Covers end-to-end encrypted messages (1:1 and group). Newsletter / broadcast
///   channel messages are not encrypted and are acked on their own path, so the
///   hook does not gate them (they dispatch event-only). The same applies to PDO
///   placeholder recoveries (`info.unavailable_request_id` is set): their ack runs
///   on the PDO path, so the hook never sees them.
/// - If the durable buffer write itself fails (e.g. disk full, after retries),
///   the acks are suppressed, but if the process does not crash the Signal
///   ratchet still advances and those messages degrade to at-most-once on their
///   next redelivery (they can no longer be decrypted, and there is no buffered
///   copy to replay). The guarantee holds whenever the buffer write succeeds.
/// - On a redelivery replay the `info` is re-parsed from the stanza, so a few
///   fields derived during the first dispatch (the ephemeral timer, encrypted
///   comment threading) may be absent. The `message` body is always the original.
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
pub trait InboundDurabilityHook: wacore::sync_marker::MaybeSendSync {
    /// Enable the experimental whole-stanza RAW route. Default remains the
    /// established receive path. Implementations must be restart-safe before
    /// enabling this, including history notifications and protocol controls.
    fn atomic_raw_ingress_enabled(&self) -> bool { false }

    fn wake_pending_raw(&self, _stanza: &crate::store::signal_overlay::SignalStanzaEnvelope, _account: &wacore_binary::Jid) {}

    /// Called while the logical stanza lease is held, after the Signal state
    /// and all decrypted outputs have committed atomically. Return Ok only
    /// after every job is durably linked to the authenticated account and is
    /// recoverable without this callback or a transport redelivery. Unknown
    /// outputs and secret-policy failures must not be silently discarded.
    /// This hook must not mark the Signal jobs completed merely because they
    /// were captured: protocol and domain replay can still be pending.
    async fn on_atomic_raw_stanza(
        &self,
        _client: Arc<Client>,
        _lease: &crate::store::signal_overlay::UninterpretedStanzaLease,
        _jobs: &[String],
    ) -> Result<Box<dyn crate::history_sync::RawHistoryReceiptGuard>> {
        Err(anyhow::anyhow!("atomic RAW stanza persistence is not supported"))
    }

    /// Bot and mixed stanzas require evidence for both Signal jobs and every
    /// authenticated bot output. Success must imply protected durable RAW and
    /// replay for all outputs, not merely the decryptable subset.
    async fn on_atomic_raw_bot_stanza(
        &self,
        _client: Arc<Client>,
        _lease: &crate::store::signal_overlay::UninterpretedStanzaLease,
        _signal_jobs: &[String],
        _evidence: &AtomicRawStanzaEvidence,
        _bot_outputs: &[AtomicRawBotOutput],
    ) -> Result<Box<dyn crate::history_sync::RawHistoryReceiptGuard>> {
        Err(anyhow::anyhow!("atomic RAW bot persistence is not supported"))
    }

    async fn on_replay_mixed_signal(
        &self,
        _client: Arc<Client>,
        _job_iri: &str,
        _preflight: &ReplayBotPreflight<'_>,
    ) -> Result<()> {
        Err(anyhow::anyhow!("guarded mixed Signal replay is not supported"))
    }

    async fn on_replay_bot_message(
        &self,
        _client: Arc<Client>,
        _item: &InboundMessage,
        _plaintext: &[u8],
        _padding_version: u8,
        _preflight: &ReplayBotPreflight<'_>,
    ) -> Result<()> {
        Err(anyhow::anyhow!("guarded bot replay persistence is not supported"))
    }

    /// Persist the replayed message and bind its job only after revalidating
    /// the observed domain baseline in the same transaction.
    async fn on_replay_message(
        &self,
        _client: Arc<Client>,
        _item: &InboundMessage,
        _padded_plaintext: &[u8],
        _padding_version: u8,
        _context: &ReplayDomainContext,
    ) -> Result<()> {
        Err(anyhow::anyhow!("guarded replay persistence is not supported"))
    }

    /// Persist a recovered message only after validating its original plaintext.
    async fn on_raw_message(
        &self,
        _client: Arc<Client>,
        _item: &InboundMessage,
        _padded_plaintext: &[u8],
        _padding_version: u8,
    ) -> Result<()> {
        Err(anyhow::anyhow!("raw inbound persistence is not supported"))
    }

    /// Durably commit the whole batch, all-or-nothing, in slice order (e.g. one
    /// multi-row INSERT transaction). Return `Ok(())` only after the commit is
    /// durable; the SDK then acks every message in the batch. Return `Err` to
    /// suppress all their acks and have the server redeliver them.
    ///
    /// Live messages arrive as batches of one. During the offline drain the
    /// SDK accumulates and commits per batch (WA Web's MessageProcessorCache
    /// granularity), so one round-trip covers the lot.
    /// [`Event::Messages`](wacore::types::events::Event::Messages) then
    /// carries the exact same items: what this method committed is what event
    /// consumers observe.
    async fn on_messages(&self, client: Arc<Client>, batch: &[InboundMessage]) -> Result<()>;
}
