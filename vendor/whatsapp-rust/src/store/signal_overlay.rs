//! Isolated Signal state for a future atomic inbound durability boundary.
//!
//! This module does not replace the live shared cache. Its caller must obtain
//! a coordinated snapshot and atomically commit the read set, writes and job.

use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroU32;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum SignalCommitError {
    #[error("Signal state changed concurrently")]
    Conflict,
    #[error("Signal storage failed: {0}")]
    Storage(String),
    #[error("Signal work unit is already committed")]
    AlreadyCommitted,
    #[error("Signal commit returned an unexpected job count")]
    UnexpectedJobCount,
    #[error("Signal stanza was already committed")]
    StanzaCommitted(Vec<String>),
}

#[derive(Clone, PartialEq, Eq)]
pub struct SignalStanzaIdentity {
    pub message_id: String,
    pub chat: String,
    pub sender: String,
}

#[derive(Clone)]
pub struct SignalStanzaEnvelope {
    pub identity: SignalStanzaIdentity,
    pub node_bytes: bytes::Bytes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SignalEnvelopeKind { History, Message, Unknown }

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SignalEnvelopeEncoding { SessionPreKey, Session, Group }

#[derive(Clone)]
pub struct SignalNotification {
    pub ordinal: u32,
    pub padding_version: u8,
    pub plaintext: bytes::Bytes,
    pub kind: SignalEnvelopeKind,
    pub enc_type: SignalEnvelopeEncoding,
}

pub struct SignalStoredEnvelope {
    pub node_bytes: bytes::Bytes,
    pub notification: SignalNotification,
}

pub enum SignalStanzaResult<T> {
    Processed { value: T, jobs: Vec<String> },
    Replay { jobs: Vec<String> },
}

#[derive(Debug, thiserror::Error)]
pub enum SignalAttemptError {
    #[error("Signal snapshot failed: {0}")]
    Snapshot(String),
    #[error("Signal decrypt failed: {0}")]
    Decrypt(String),
    #[error(transparent)]
    Commit(#[from] SignalCommitError),
    #[error("Signal conflict retry limit reached")]
    ConflictsExhausted,
}

/// Runs one local decrypt attempt at a time. The closure must not perform
/// network I/O or acknowledge a stanza. Each conflict starts with a new
/// snapshot and requires the closure to decrypt again from original ciphertext.
pub async fn run_signal_attempts<T, F, Fut>(
    store: Arc<dyn SignalAtomicStore>,
    stanza: SignalStanzaEnvelope,
    limit: NonZeroU32,
    mut decrypt: F,
) -> Result<SignalStanzaResult<T>, SignalAttemptError>
where
    F: FnMut(Arc<SignalUnitOfWork>) -> Fut,
    Fut: Future<Output = Result<(T, Vec<SignalNotification>), String>>,
{
    for _ in 0..limit.get() {
        if let Some(jobs) = store
            .find_signal_stanza_commit(&stanza)
            .await
            .map_err(SignalAttemptError::Snapshot)?
        {
            return Ok(SignalStanzaResult::Replay { jobs });
        }
        let work = Arc::new(
            SignalUnitOfWork::begin(store.clone())
                .await
                .map_err(SignalAttemptError::Snapshot)?,
        );
        let (value, jobs) = decrypt(work.clone())
            .await
            .map_err(SignalAttemptError::Decrypt)?;
        match work.commit(stanza.clone(), jobs).await {
            Ok(jobs) => return Ok(SignalStanzaResult::Processed { value, jobs }),
            Err(SignalCommitError::StanzaCommitted(jobs)) => {
                return Ok(SignalStanzaResult::Replay { jobs });
            }
            Err(SignalCommitError::Conflict) => continue,
            Err(error) => return Err(SignalAttemptError::Commit(error)),
        }
    }
    Err(SignalAttemptError::ConflictsExhausted)
}

/// Version 2 keeps retry attempts separate while preserving the logical key.
/// This is not connected to the live receive path.
pub async fn run_signal_attempts_v2<T, F, Fut>(
    store: Arc<dyn SignalAtomicStore>,
    stanza: SignalStanzaEnvelope,
    limit: NonZeroU32,
    mut decrypt: F,
) -> Result<SignalStanzaResult<T>, SignalAttemptError>
where
    F: FnMut(Arc<SignalUnitOfWork>) -> Fut,
    Fut: Future<Output = Result<(T, Vec<SignalNotification>), String>>,
{
    let fingerprint = crate::message::isolated_decrypt::retry_envelope_fingerprint(&stanza.node_bytes)
        .map_err(SignalAttemptError::Snapshot)?;
    for _ in 0..limit.get() {
        if let Some(jobs) = store.find_signal_attempt_v2(&stanza, fingerprint).await
            .map_err(SignalAttemptError::Snapshot)? {
            return Ok(SignalStanzaResult::Replay { jobs });
        }
        let work = Arc::new(SignalUnitOfWork::begin(store.clone()).await.map_err(SignalAttemptError::Snapshot)?);
        let (value, jobs) = decrypt(work.clone()).await.map_err(SignalAttemptError::Decrypt)?;
        match work.commit_v2(stanza.clone(), fingerprint, jobs).await {
            Ok(jobs) => return Ok(SignalStanzaResult::Processed { value, jobs }),
            Err(SignalCommitError::StanzaCommitted(jobs)) => return Ok(SignalStanzaResult::Replay { jobs }),
            Err(SignalCommitError::Conflict) => continue,
            Err(error) => return Err(SignalAttemptError::Commit(error)),
        }
    }
    Err(SignalAttemptError::ConflictsExhausted)
}

/// Storage boundary for the atomic Signal-state and inbound-job transaction.
/// The implementation must validate both the store generation and every read
/// revision, including retained tombstones, in the same transaction.
#[async_trait::async_trait]
pub trait SignalAtomicStore: Send + Sync {
    fn msg_secret_policy(&self) -> Option<wacore::msg_secret::MsgSecretPolicy> {
        None
    }

    async fn validate_plaintext_policy(&self, _notifications: &[SignalNotification]) -> Result<(), String> {
        Err("plaintext policy validation is not supported".into())
    }

    async fn signal_snapshot(&self, keys: Vec<SignalKey>) -> Result<SignalSnapshot, String>;

    /// Commit a flush after validating generation and all read revisions.
    async fn commit_signal_delta(&self, delta: SignalDelta) -> Result<(), SignalCommitError>;

    /// Version 2 identifies a ciphertext attempt separately from its logical
    /// message. Implementations must recompute and validate the fingerprint.
    async fn find_signal_attempt_v2(
        &self, _stanza: &SignalStanzaEnvelope, _fingerprint: [u8; 32],
    ) -> Result<Option<Vec<String>>, String> {
        Err("Signal attempt v2 lookup is not supported".into())
    }

    async fn commit_signal_attempt_v2(
        &self, _delta: SignalDelta, _stanza: SignalStanzaEnvelope,
        _fingerprint: [u8; 32], _notifications: Vec<SignalNotification>,
    ) -> Result<Vec<String>, SignalCommitError> {
        Err(SignalCommitError::Storage("Signal attempt v2 commit is not supported".into()))
    }

    async fn find_signal_stanza_commit(
        &self,
        stanza: &SignalStanzaEnvelope,
    ) -> Result<Option<Vec<String>>, String>;

    async fn load_signal_notification(
        &self,
        _job: &str,
    ) -> Result<SignalStoredEnvelope, String> {
        Err("Signal notification lookup is not supported".into())
    }

    /// Mark a job complete only after its domain data is durably persisted.
    async fn complete_inbound_job(&self, _job: &str) -> Result<(), String> {
        Err("Signal inbound completion is not supported".into())
    }

    async fn is_inbound_job_complete(&self, _job: &str) -> Result<bool, String> {
        Err("Signal inbound completion lookup is not supported".into())
    }

    async fn put_msg_secrets_if_absent_or_equal(
        &self,
        _entries: Vec<wacore::store::traits::MsgSecretEntry>,
    ) -> Result<(), String> {
        Err("conditional message-secret persistence is not supported".into())
    }

    async fn persist_uninterpreted_stanza(&self, _stanza: SignalStanzaEnvelope) -> Result<(), String> {
        Err("uninterpreted stanza persistence is not supported".into())
    }

    /// Hold a durable, account-scoped proof of the original bytes through ACK.
    async fn persist_uninterpreted_for_ack(&self, _stanza: SignalStanzaEnvelope, _account: wacore_binary::Jid) -> Result<Box<dyn crate::history_sync::RawHistoryReceiptGuard>, String> {
        Err("uninterpreted stanza proof unavailable".into())
    }


    async fn related_bot_stanzas(
        &self, _identity: &SignalStanzaIdentity, _cursor: Option<String>,
    ) -> Result<(Vec<(String, SignalStanzaEnvelope)>, Option<String>), String> {
        Err("related bot stanza lookup is not supported".into())
    }

    fn claim_uninterpreted_stanza(&self, _stanza: &SignalStanzaEnvelope) -> bool { false }
    fn release_uninterpreted_stanza(&self, _stanza: &SignalStanzaEnvelope) {}

    async fn commit_signal_notifications(
        &self,
        delta: SignalDelta,
        stanza: SignalStanzaEnvelope,
        notifications: Vec<SignalNotification>,
    ) -> Result<Vec<String>, SignalCommitError>;
}

pub struct UninterpretedStanzaLease {
    store: Arc<dyn SignalAtomicStore>,
    stanza: SignalStanzaEnvelope,
}

impl UninterpretedStanzaLease {
    pub fn acquire(store: Arc<dyn SignalAtomicStore>, stanza: SignalStanzaEnvelope) -> Option<Self> {
        if store.claim_uninterpreted_stanza(&stanza) { Some(Self { store, stanza }) } else { None }
    }

    pub fn identity(&self) -> &SignalStanzaIdentity { &self.stanza.identity }

    pub fn envelope(&self) -> &SignalStanzaEnvelope { &self.stanza }

    pub fn store_for(&self, identity: &SignalStanzaIdentity) -> Result<Arc<dyn SignalAtomicStore>, String> {
        if &self.stanza.identity != identity { return Err("lease belongs to a different logical message".into()); }
        Ok(self.store.clone())
    }
}

impl Drop for UninterpretedStanzaLease {
    fn drop(&mut self) { self.store.release_uninterpreted_stanza(&self.stanza); }
}

/// A single coordinator must be shared by every user of one Signal store.
/// It is intentionally not connected to the live cache until every writer and
/// flush path participates in the same protocol.
#[derive(Clone, Default)]
pub struct SignalCoordinator {
    lock: Arc<async_lock::Mutex<()>>,
}

pub struct SignalCoordinatorGuard {
    _guard: async_lock::MutexGuardArc<()>,
}

impl SignalCoordinator {
    pub async fn acquire(&self) -> SignalCoordinatorGuard {
        SignalCoordinatorGuard {
            _guard: self.lock.clone().lock_arc().await,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SignalKeyKind {
    Session,
    Identity,
    PreKey,
    SignedPreKey,
    SenderKey,
    LocalIdentity,
    RegistrationId,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SignalKey {
    pub kind: SignalKeyKind,
    /// Canonical key encoding shared by the snapshot and commit backends.
    pub id: Vec<u8>,
}

impl SignalKey {
    /// Use the same canonical group/sender identifier as the legacy backend.
    pub fn sender_key(name: &wacore::libsignal::store::sender_key_name::SenderKeyName) -> Self {
        Self {
            kind: SignalKeyKind::SenderKey,
            id: name.cache_key().as_bytes().to_vec(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SignalRevision(pub u64);

#[derive(Clone, PartialEq, Eq)]
pub struct VersionedSignalValue {
    /// A tombstone retains its revision after deletion, including absent keys.
    pub revision: SignalRevision,
    pub value: Option<Vec<u8>>,
}

pub struct SignalSnapshot {
    pub generation: u64,
    pub entries: BTreeMap<SignalKey, VersionedSignalValue>,
}

#[derive(Clone)]
pub struct SignalDelta {
    pub base_generation: u64,
    pub reads: BTreeMap<SignalKey, SignalRevision>,
    /// `None` is a deletion, not an unloaded key.
    pub writes: BTreeMap<SignalKey, Option<Vec<u8>>>,
}

impl SignalDelta {
    /// Keys whose shared clean-cache copies must be invalidated after commit.
    pub fn cache_keys(&self) -> Vec<wacore::store::traits::SignalRecordKey> {
        use wacore::store::traits::{SignalRecordKey, SignalRecordKind};
        self.writes
            .keys()
            .map(|key| SignalRecordKey {
                kind: match key.kind {
                    SignalKeyKind::Session => SignalRecordKind::Session,
                    SignalKeyKind::Identity => SignalRecordKind::Identity,
                    SignalKeyKind::PreKey => SignalRecordKind::PreKey,
                    SignalKeyKind::SignedPreKey => SignalRecordKind::SignedPreKey,
                    SignalKeyKind::SenderKey => SignalRecordKind::SenderKey,
                    SignalKeyKind::LocalIdentity => SignalRecordKind::LocalIdentity,
                    SignalKeyKind::RegistrationId => SignalRecordKind::RegistrationId,
                },
                id: key.id.clone(),
            })
            .collect()
    }
}

pub struct SignalOverlay {
    snapshot: SignalSnapshot,
    reads: BTreeMap<SignalKey, SignalRevision>,
    writes: BTreeMap<SignalKey, Option<Vec<u8>>>,
    committed: bool,
}

/// A message-local unit of work; no operation writes the shared Signal cache.
/// The caller is responsible for coordinating legacy writers before use.
pub struct SignalUnitOfWork {
    store: Arc<dyn SignalAtomicStore>,
    overlay: async_lock::Mutex<SignalOverlay>,
}

impl SignalUnitOfWork {
    pub async fn begin(store: Arc<dyn SignalAtomicStore>) -> Result<Self, String> {
        let snapshot = store.signal_snapshot(Vec::new()).await?;
        Ok(Self {
            store,
            overlay: async_lock::Mutex::new(SignalOverlay::new(snapshot)),
        })
    }

    pub async fn read(&self, key: &SignalKey) -> Result<Option<Vec<u8>>, String> {
        let mut overlay = self.overlay.lock().await;
        if overlay.committed {
            return Err("Signal work unit is already committed".into());
        }
        if let Ok(value) = overlay.get(key) {
            return Ok(value.map(<[u8]>::to_vec));
        }
        let snapshot = self.store.signal_snapshot(vec![key.clone()]).await?;
        overlay
            .merge_snapshot(snapshot)
            .map_err(|_| "Signal snapshot changed during processing".to_string())?;
        overlay
            .get(key)
            .map(|value| value.map(<[u8]>::to_vec))
            .map_err(|_| "Signal snapshot omitted requested key".to_string())
    }

    pub async fn write(&self, key: SignalKey, value: Option<Vec<u8>>) -> Result<(), String> {
        // Every write first loads the version, including absent/tombstoned keys.
        self.read(&key).await?;
        let mut overlay = self.overlay.lock().await;
        if overlay.committed {
            return Err("Signal work unit is already committed".into());
        }
        overlay
            .put(key, value)
            .map_err(|_| "Signal key is not loaded".to_string())
    }

    /// Capture pending work without committing or clearing it.
    pub async fn delta(&self) -> SignalDelta {
        self.overlay.lock().await.delta()
    }

    /// Commit all notifications of the same stanza with its Signal delta.
    /// An ordinary stanza uses the same CAS boundary without creating a job.
    pub async fn commit(
        &self,
        stanza: SignalStanzaEnvelope,
        notifications: Vec<SignalNotification>,
    ) -> Result<Vec<String>, SignalCommitError> {
        let mut overlay = self.overlay.lock().await;
        if overlay.committed {
            return Err(SignalCommitError::AlreadyCommitted);
        }
        let delta = overlay.delta();
        let expected = notifications.len();
        let result = if notifications.is_empty() {
            self.store.commit_signal_delta(delta).await?;
            Ok(Vec::new())
        } else {
            self.store.validate_plaintext_policy(&notifications).await.map_err(SignalCommitError::Storage)?;
            self.store
                .commit_signal_notifications(delta, stanza, notifications)
                .await
        };
        match result {
            Ok(jobs) => {
                overlay.committed = true;
                if jobs.len() != expected {
                    return Err(SignalCommitError::UnexpectedJobCount);
                }
                Ok(jobs)
            }
            Err(error) => Err(error),
        }
    }

    pub async fn commit_v2(
        &self, stanza: SignalStanzaEnvelope, fingerprint: [u8; 32], notifications: Vec<SignalNotification>,
    ) -> Result<Vec<String>, SignalCommitError> {
        let mut overlay = self.overlay.lock().await;
        if overlay.committed { return Err(SignalCommitError::AlreadyCommitted); }
        if notifications.is_empty() { return Err(SignalCommitError::Storage("Signal attempt requires durable jobs".into())); }
        self.store.validate_plaintext_policy(&notifications).await.map_err(SignalCommitError::Storage)?;
        let expected = notifications.len();
        let jobs = self.store.commit_signal_attempt_v2(overlay.delta(), stanza, fingerprint, notifications).await?;
        overlay.committed = true;
        if jobs.len() != expected { return Err(SignalCommitError::UnexpectedJobCount); }
        Ok(jobs)
    }
}

/// Session adapter over an isolated work unit, not the shared write-behind cache.
#[derive(Clone)]
pub struct OverlaySessionStore(pub Arc<SignalUnitOfWork>);

#[derive(Clone)]
pub struct OverlaySenderKeyStore(pub Arc<SignalUnitOfWork>);

#[derive(Clone)]
pub struct OverlayPreKeyStore(pub Arc<SignalUnitOfWork>);

#[derive(Clone)]
pub struct OverlaySignedPreKeyStore(pub Arc<SignalUnitOfWork>);

#[derive(Clone)]
pub struct OverlayIdentityStore {
    pub work: Arc<SignalUnitOfWork>,
}

pub struct OverlayProtocolStores {
    pub session_store: OverlaySessionStore,
    pub identity_store: OverlayIdentityStore,
    pub pre_key_store: OverlayPreKeyStore,
    pub signed_pre_key_store: OverlaySignedPreKeyStore,
    pub sender_key_store: OverlaySenderKeyStore,
}

impl OverlayProtocolStores {
    pub fn new(work: Arc<SignalUnitOfWork>) -> Self {
        Self {
            session_store: OverlaySessionStore(work.clone()),
            identity_store: OverlayIdentityStore { work: work.clone() },
            pre_key_store: OverlayPreKeyStore(work.clone()),
            signed_pre_key_store: OverlaySignedPreKeyStore(work.clone()),
            sender_key_store: OverlaySenderKeyStore(work),
        }
    }

    pub fn as_signal_stores(&mut self) -> wacore::send::SignalStores<'_> {
        wacore::send::SignalStores {
            session_store: &mut self.session_store,
            identity_store: &mut self.identity_store,
            prekey_store: &mut self.pre_key_store,
            signed_prekey_store: &self.signed_pre_key_store,
            sender_key_store: &mut self.sender_key_store,
        }
    }
}

fn identity_key(address: &wacore::libsignal::protocol::ProtocolAddress) -> SignalKey {
    SignalKey {
        kind: SignalKeyKind::Identity,
        id: address.as_str().as_bytes().to_vec(),
    }
}

fn prekey_key(id: u32) -> SignalKey {
    SignalKey {
        kind: SignalKeyKind::PreKey,
        id: id.to_string().into_bytes(),
    }
}

fn overlay_error(message: String) -> wacore::libsignal::protocol::SignalProtocolError {
    wacore::libsignal::protocol::SignalProtocolError::BackendError(
        "isolated Signal state",
        Box::new(std::io::Error::other(message)),
    )
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl wacore::libsignal::protocol::SessionStore for OverlaySessionStore {
    async fn load_session(
        &self,
        address: &wacore::libsignal::protocol::ProtocolAddress,
    ) -> Result<
        Option<wacore::libsignal::protocol::SessionRecord>,
        wacore::libsignal::protocol::SignalProtocolError,
    > {
        let key = SignalKey {
            kind: SignalKeyKind::Session,
            id: address.as_str().as_bytes().to_vec(),
        };
        self.0
            .read(&key)
            .await
            .map_err(overlay_error)?
            .map(|bytes| wacore::libsignal::protocol::SessionRecord::deserialize(&bytes))
            .transpose()
    }

    async fn has_session(
        &self,
        address: &wacore::libsignal::protocol::ProtocolAddress,
    ) -> Result<bool, wacore::libsignal::protocol::SignalProtocolError> {
        let key = SignalKey {
            kind: SignalKeyKind::Session,
            id: address.as_str().as_bytes().to_vec(),
        };
        Ok(self.0.read(&key).await.map_err(overlay_error)?.is_some())
    }

    async fn store_session(
        &mut self,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        record: wacore::libsignal::protocol::SessionRecord,
    ) -> Result<(), wacore::libsignal::protocol::SignalProtocolError> {
        let key = SignalKey {
            kind: SignalKeyKind::Session,
            id: address.as_str().as_bytes().to_vec(),
        };
        self.0
            .write(key, Some(record.serialize()?))
            .await
            .map_err(overlay_error)
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl wacore::libsignal::protocol::SenderKeyStore for OverlaySenderKeyStore {
    async fn store_sender_key(
        &mut self,
        name: &wacore::libsignal::store::sender_key_name::SenderKeyName,
        record: wacore::libsignal::protocol::SenderKeyRecord,
    ) -> Result<(), wacore::libsignal::protocol::SignalProtocolError> {
        self.0
            .write(SignalKey::sender_key(name), Some(record.serialize()?))
            .await
            .map_err(overlay_error)
    }

    async fn load_sender_key(
        &self,
        name: &wacore::libsignal::store::sender_key_name::SenderKeyName,
    ) -> Result<
        Option<wacore::libsignal::protocol::SenderKeyRecord>,
        wacore::libsignal::protocol::SignalProtocolError,
    > {
        self.0
            .read(&SignalKey::sender_key(name))
            .await
            .map_err(overlay_error)?
            .map(|bytes| wacore::libsignal::protocol::SenderKeyRecord::deserialize(&bytes))
            .transpose()
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl wacore::libsignal::protocol::PreKeyStore for OverlayPreKeyStore {
    async fn get_pre_key(
        &self,
        id: wacore::libsignal::protocol::PreKeyId,
    ) -> Result<
        wacore::libsignal::protocol::PreKeyRecord,
        wacore::libsignal::protocol::SignalProtocolError,
    > {
        use wacore::libsignal::protocol::{KeyPair, PrivateKey, SignalProtocolError};
        use wacore::libsignal::store::record_helpers;
        let id: u32 = id.into();
        let bytes = self
            .0
            .read(&prekey_key(id))
            .await
            .map_err(overlay_error)?
            .ok_or(SignalProtocolError::InvalidPreKeyId)?;
        if let Ok(record) = waproto::codec::pre_key_record_decode(&bytes) {
            return record_helpers::prekey_structure_to_record(record);
        }
        let private =
            PrivateKey::deserialize(&bytes).map_err(|_| SignalProtocolError::InvalidPreKeyId)?;
        let public = private
            .public_key()
            .map_err(|_| SignalProtocolError::InvalidPreKeyId)?;
        record_helpers::prekey_structure_to_record(record_helpers::new_pre_key_record(
            id,
            &KeyPair::new(public, private),
        ))
    }

    async fn save_pre_key(
        &mut self,
        _: wacore::libsignal::protocol::PreKeyId,
        _: &wacore::libsignal::protocol::PreKeyRecord,
    ) -> Result<(), wacore::libsignal::protocol::SignalProtocolError> {
        Err(overlay_error(
            "writing a prekey is not supported by the isolated inbound store".into(),
        ))
    }

    async fn remove_pre_key(
        &mut self,
        id: wacore::libsignal::protocol::PreKeyId,
    ) -> Result<(), wacore::libsignal::protocol::SignalProtocolError> {
        self.0
            .write(prekey_key(id.into()), None)
            .await
            .map_err(overlay_error)
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl wacore::libsignal::protocol::SignedPreKeyStore for OverlaySignedPreKeyStore {
    async fn get_signed_pre_key(
        &self,
        id: wacore::libsignal::protocol::SignedPreKeyId,
    ) -> Result<
        wacore::libsignal::protocol::SignedPreKeyRecord,
        wacore::libsignal::protocol::SignalProtocolError,
    > {
        use wacore::libsignal::protocol::SignalProtocolError;
        let id: u32 = id.into();
        let key = SignalKey {
            kind: SignalKeyKind::SignedPreKey,
            id: id.to_string().into_bytes(),
        };
        let bytes = self
            .0
            .read(&key)
            .await
            .map_err(overlay_error)?
            .ok_or(SignalProtocolError::InvalidSignedPreKeyId)?;
        let record = waproto::codec::signed_pre_key_record_decode(&bytes)
            .map_err(|e| overlay_error(e.to_string()))?;
        wacore::libsignal::store::record_helpers::signed_prekey_structure_to_record(record)
    }

    async fn save_signed_pre_key(
        &mut self,
        _: wacore::libsignal::protocol::SignedPreKeyId,
        _: &wacore::libsignal::protocol::SignedPreKeyRecord,
    ) -> Result<(), wacore::libsignal::protocol::SignalProtocolError> {
        Err(overlay_error(
            "writing a signed prekey is not supported by the isolated inbound store".into(),
        ))
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl wacore::libsignal::protocol::IdentityKeyStore for OverlayIdentityStore {
    async fn get_identity_key_pair(
        &self,
    ) -> Result<
        wacore::libsignal::protocol::IdentityKeyPair,
        wacore::libsignal::protocol::SignalProtocolError,
    > {
        let key = SignalKey {
            kind: SignalKeyKind::LocalIdentity,
            id: Vec::new(),
        };
        let bytes = self
            .work
            .read(&key)
            .await
            .map_err(overlay_error)?
            .ok_or_else(|| overlay_error("local Signal identity missing".into()))?;
        wacore::libsignal::protocol::IdentityKeyPair::try_from(bytes.as_slice())
    }

    async fn get_local_registration_id(
        &self,
    ) -> Result<u32, wacore::libsignal::protocol::SignalProtocolError> {
        let key = SignalKey {
            kind: SignalKeyKind::RegistrationId,
            id: Vec::new(),
        };
        let bytes = self
            .work
            .read(&key)
            .await
            .map_err(overlay_error)?
            .ok_or_else(|| overlay_error("local Signal registration missing".into()))?;
        let bytes: [u8; 4] = bytes
            .try_into()
            .map_err(|_| overlay_error("invalid Signal registration ID".into()))?;
        Ok(u32::from_le_bytes(bytes))
    }

    async fn save_identity(
        &mut self,
        address: &wacore::libsignal::protocol::ProtocolAddress,
        identity: &wacore::libsignal::protocol::IdentityKey,
    ) -> Result<
        wacore::libsignal::protocol::IdentityChange,
        wacore::libsignal::protocol::SignalProtocolError,
    > {
        use wacore::libsignal::protocol::IdentityChange;
        let previous = self.get_identity(address).await?;
        self.work
            .write(
                identity_key(address),
                Some(identity.public_key().public_key_bytes().to_vec()),
            )
            .await
            .map_err(overlay_error)?;
        Ok(match previous {
            Some(existing) if &existing != identity => IdentityChange::ReplacedExisting,
            _ => IdentityChange::NewOrUnchanged,
        })
    }

    async fn is_trusted_identity(
        &self,
        _: &wacore::libsignal::protocol::ProtocolAddress,
        _: &wacore::libsignal::protocol::IdentityKey,
        _: wacore::libsignal::protocol::Direction,
    ) -> Result<bool, wacore::libsignal::protocol::SignalProtocolError> {
        Ok(true)
    }

    async fn get_identity(
        &self,
        address: &wacore::libsignal::protocol::ProtocolAddress,
    ) -> Result<
        Option<wacore::libsignal::protocol::IdentityKey>,
        wacore::libsignal::protocol::SignalProtocolError,
    > {
        use wacore::libsignal::protocol::{IdentityKey, PublicKey};
        match self
            .work
            .read(&identity_key(address))
            .await
            .map_err(overlay_error)?
        {
            Some(data) if !data.is_empty() => Ok(Some(IdentityKey::new(
                PublicKey::from_djb_public_key_bytes(&data)?,
            ))),
            _ => Ok(None),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct KeyNotLoaded;

#[derive(Debug, PartialEq, Eq)]
pub enum SnapshotMergeError {
    GenerationChanged,
    ConflictingEntry,
}

impl SignalOverlay {
    pub fn new(snapshot: SignalSnapshot) -> Self {
        Self {
            snapshot,
            reads: BTreeMap::new(),
            writes: BTreeMap::new(),
            committed: false,
        }
    }

    /// Extend a snapshot for keys discovered during decrypt. A caller must
    /// retry from a new snapshot when the authoritative store generation moves.
    pub fn merge_snapshot(&mut self, next: SignalSnapshot) -> Result<(), SnapshotMergeError> {
        if next.generation != self.snapshot.generation {
            return Err(SnapshotMergeError::GenerationChanged);
        }
        for (key, value) in &next.entries {
            if self
                .snapshot
                .entries
                .get(key)
                .is_some_and(|existing| existing != value)
            {
                return Err(SnapshotMergeError::ConflictingEntry);
            }
        }
        self.snapshot.entries.extend(next.entries);
        Ok(())
    }

    pub fn get(&mut self, key: &SignalKey) -> Result<Option<&[u8]>, KeyNotLoaded> {
        let base = self.snapshot.entries.get(key).ok_or(KeyNotLoaded)?;
        self.reads.insert(key.clone(), base.revision);
        Ok(self.writes.get(key).unwrap_or(&base.value).as_deref())
    }

    pub fn put(&mut self, key: SignalKey, value: Option<Vec<u8>>) -> Result<(), KeyNotLoaded> {
        let base = self.snapshot.entries.get(&key).ok_or(KeyNotLoaded)?;
        self.reads.insert(key.clone(), base.revision);
        self.writes.insert(key, value);
        Ok(())
    }

    /// Capture is reentrant and never publishes or clears pending changes.
    pub fn delta(&self) -> SignalDelta {
        SignalDelta {
            base_generation: self.snapshot.generation,
            reads: self.reads.clone(),
            writes: self.writes.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_exposes_only_its_original_store_and_logical_identity() {
        struct Store(std::sync::atomic::AtomicBool);
        #[async_trait::async_trait]
        impl SignalAtomicStore for Store {
            async fn signal_snapshot(&self, _: Vec<SignalKey>) -> Result<SignalSnapshot, String> { unreachable!() }
            async fn commit_signal_delta(&self, _: SignalDelta) -> Result<(), SignalCommitError> { unreachable!() }
            async fn find_signal_stanza_commit(&self, _: &SignalStanzaEnvelope) -> Result<Option<Vec<String>>, String> { unreachable!() }
            async fn commit_signal_notifications(&self, _: SignalDelta, _: SignalStanzaEnvelope, _: Vec<SignalNotification>) -> Result<Vec<String>, SignalCommitError> { unreachable!() }
            fn claim_uninterpreted_stanza(&self, _: &SignalStanzaEnvelope) -> bool { !self.0.swap(true, std::sync::atomic::Ordering::AcqRel) }
            fn release_uninterpreted_stanza(&self, _: &SignalStanzaEnvelope) { self.0.store(false, std::sync::atomic::Ordering::Release); }
        }
        let store: Arc<dyn SignalAtomicStore> = Arc::new(Store(Default::default()));
        let stanza = SignalStanzaEnvelope {
            identity: SignalStanzaIdentity { message_id: "id".into(), chat: "chat".into(), sender: "sender".into() },
            node_bytes: bytes::Bytes::from_static(b"ciphertext"),
        };
        let lease = UninterpretedStanzaLease::acquire(store.clone(), stanza.clone()).unwrap();
        let outputs = [crate::types::durability_hook::ReplayStanzaOutput { path_version: 1, path: vec![1, 0], ordinal: 1, is_bot: true, kind: Some(crate::types::durability_hook::ReplayOutputKind::MessageCandidate), signal_job_iri: None }, crate::types::durability_hook::ReplayStanzaOutput { path_version: 1, path: vec![2, 0], ordinal: 2, is_bot: true, kind: Some(crate::types::durability_hook::ReplayOutputKind::Replica { original_path: vec![1, 0] }), signal_job_iri: None }];
        let preflight = crate::types::durability_hook::ReplayBotPreflight {
            lease: &lease, stanza_record_iri: "test:record", plaintext: b"original", related: &[], outputs: &outputs, current_output: &outputs[1],
        };
        assert!(std::ptr::eq(preflight.lease(), &lease));
        assert_eq!(preflight.stanza_record_iri(), "test:record");
        assert!(preflight.matches_plaintext(b"original"));
        assert!(!preflight.matches_plaintext(b"different"));
        assert_eq!(preflight.current_output().ordinal, 2);
        assert_eq!(preflight.current_output().path, vec![2, 0]);
        assert!(lease.identity() == &stanza.identity);
        assert!(Arc::ptr_eq(&lease.store_for(&stanza.identity).unwrap(), &store));
        let mut other = stanza.identity.clone();
        other.chat = "another-chat".into();
        assert!(lease.store_for(&other).is_err());
        assert!(UninterpretedStanzaLease::acquire(store.clone(), stanza.clone()).is_none());
        drop(lease);
        assert!(UninterpretedStanzaLease::acquire(store, stanza).is_some());
    }

    #[tokio::test]
    async fn v2_same_ciphertext_replays_and_new_ciphertext_stages_again() {
        struct Store(std::sync::Mutex<BTreeMap<[u8; 32], Vec<String>>>);
        #[async_trait::async_trait]
        impl SignalAtomicStore for Store {
            async fn signal_snapshot(&self, keys: Vec<SignalKey>) -> Result<SignalSnapshot, String> { SnapshotStore.signal_snapshot(keys).await }
            async fn validate_plaintext_policy(&self, _: &[SignalNotification]) -> Result<(), String> { Ok(()) }
            async fn commit_signal_delta(&self, _: SignalDelta) -> Result<(), SignalCommitError> { unreachable!() }
            async fn find_signal_stanza_commit(&self, _: &SignalStanzaEnvelope) -> Result<Option<Vec<String>>, String> { unreachable!() }
            async fn commit_signal_notifications(&self, _: SignalDelta, _: SignalStanzaEnvelope, _: Vec<SignalNotification>) -> Result<Vec<String>, SignalCommitError> { unreachable!() }
            async fn find_signal_attempt_v2(&self, stanza: &SignalStanzaEnvelope, fingerprint: [u8;32]) -> Result<Option<Vec<String>>, String> {
                assert_eq!(fingerprint, crate::message::isolated_decrypt::retry_envelope_fingerprint(&stanza.node_bytes)?);
                Ok(self.0.lock().unwrap().get(&fingerprint).cloned())
            }
            async fn commit_signal_attempt_v2(&self, _: SignalDelta, stanza: SignalStanzaEnvelope, fingerprint: [u8;32], _: Vec<SignalNotification>) -> Result<Vec<String>, SignalCommitError> {
                assert_eq!(fingerprint, crate::message::isolated_decrypt::retry_envelope_fingerprint(&stanza.node_bytes).unwrap());
                let mut attempts = self.0.lock().unwrap();
                let job = format!("job-{}", attempts.len());
                attempts.insert(fingerprint, vec![job.clone()]);
                Ok(vec![job])
            }
        }
        fn stanza(count: &str, ciphertext: u8) -> SignalStanzaEnvelope {
            use wacore_binary::builder::NodeBuilder;
            let node = NodeBuilder::new("message").attr("id", "same")
                .children([NodeBuilder::new("enc").attr("type", "msg").attr("v", "2")
                    .attr("count", count).bytes(vec![ciphertext]).build()]).build();
            let node = crate::test_utils::node_to_owned_ref(&node);
            SignalStanzaEnvelope { identity: SignalStanzaIdentity { message_id: "same".into(), chat: "chat".into(), sender: "sender".into() }, node_bytes: crate::message::isolated_decrypt::encode_stanza_tree(&node).unwrap() }
        }
        let store: Arc<dyn SignalAtomicStore> = Arc::new(Store(Default::default()));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let run = |stanza| {
            let calls = calls.clone();
            let store = store.clone();
            async move {
                run_signal_attempts_v2(store, stanza, NonZeroU32::new(2).unwrap(), |_| {
                    calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    async { Ok(((), vec![SignalNotification { ordinal: 0, padding_version: 2, plaintext: bytes::Bytes::from_static(b"body"), kind: SignalEnvelopeKind::Message, enc_type: SignalEnvelopeEncoding::Session }])) }
                }).await.unwrap()
            }
        };
        assert!(matches!(run(stanza("1", 1)).await, SignalStanzaResult::Processed { .. }));
        assert!(matches!(run(stanza("2", 1)).await, SignalStanzaResult::Replay { .. }));
        assert!(matches!(run(stanza("2", 2)).await, SignalStanzaResult::Processed { .. }));
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    struct CommitStore {
        calls: std::sync::atomic::AtomicUsize,
        fail: std::sync::atomic::AtomicBool,
    }

    #[tokio::test]
    async fn unknown_plaintext_policy_fails_before_commit() {
        struct Store(std::sync::atomic::AtomicUsize);
        #[async_trait::async_trait]
        impl SignalAtomicStore for Store {
            async fn signal_snapshot(&self, keys: Vec<SignalKey>) -> Result<SignalSnapshot, String> { SnapshotStore.signal_snapshot(keys).await }
            async fn commit_signal_delta(&self, _: SignalDelta) -> Result<(), SignalCommitError> { unreachable!() }
            async fn find_signal_stanza_commit(&self, _: &SignalStanzaEnvelope) -> Result<Option<Vec<String>>, String> { Ok(None) }
            async fn commit_signal_notifications(&self, _: SignalDelta, _: SignalStanzaEnvelope, _: Vec<SignalNotification>) -> Result<Vec<String>, SignalCommitError> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(vec!["job".into()])
            }
        }
        let store = Arc::new(Store(Default::default()));
        let work = SignalUnitOfWork::begin(store.clone()).await.unwrap();
        let stanza = SignalStanzaEnvelope { identity: SignalStanzaIdentity { message_id: "id".into(), chat: "chat".into(), sender: "sender".into() }, node_bytes: bytes::Bytes::new() };
        let notifications = vec![SignalNotification { ordinal: 0, padding_version: 2, plaintext: bytes::Bytes::from_static(b"data"), kind: SignalEnvelopeKind::Message, enc_type: SignalEnvelopeEncoding::Session }];
        assert!(work.commit(stanza.clone(), notifications.clone()).await.is_err());
        assert!(work.commit_v2(stanza, [0; 32], notifications).await.is_err());
        assert_eq!(store.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[async_trait::async_trait]
    impl SignalAtomicStore for CommitStore {
        async fn validate_plaintext_policy(&self, _: &[SignalNotification]) -> Result<(), String> { Ok(()) }
        async fn signal_snapshot(&self, keys: Vec<SignalKey>) -> Result<SignalSnapshot, String> {
            SnapshotStore.signal_snapshot(keys).await
        }
        async fn commit_signal_delta(&self, _: SignalDelta) -> Result<(), SignalCommitError> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(SignalCommitError::Storage("failure".into()));
            }
            Ok(())
        }
        async fn find_signal_stanza_commit(
            &self,
            _: &SignalStanzaEnvelope,
        ) -> Result<Option<Vec<String>>, String> {
            Ok(None)
        }
        async fn commit_signal_notifications(
            &self,
            _: SignalDelta,
            _: SignalStanzaEnvelope,
            jobs: Vec<SignalNotification>,
        ) -> Result<Vec<String>, SignalCommitError> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(SignalCommitError::Storage("failure".into()));
            }
            Ok(jobs
                .into_iter()
                .map(|job| job.ordinal.to_string())
                .collect())
        }
    }

    #[tokio::test]
    async fn stanza_commit_selects_one_atomic_boundary_and_retains_delta_on_failure() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let backend = Arc::new(CommitStore {
            calls: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
        });
        let work = SignalUnitOfWork::begin(backend.clone()).await.unwrap();
        work.write(key(1), Some(vec![4])).await.unwrap();
        let stanza = SignalStanzaEnvelope { identity: SignalStanzaIdentity {
            message_id: "id".into(),
            chat: "chat".into(),
            sender: "sender".into(),
        }, node_bytes: bytes::Bytes::from_static(b"node") };
        assert!(
            work.commit(stanza.clone(), Vec::new())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(work.commit(stanza.clone(), Vec::new()).await.is_err());
        assert!(work.write(key(1), None).await.is_err());
        assert_eq!(backend.calls.load(Ordering::Relaxed), 1);
        let work = SignalUnitOfWork::begin(backend.clone()).await.unwrap();
        work.write(key(1), Some(vec![4])).await.unwrap();
        backend.fail.store(true, Ordering::Relaxed);
        let jobs = vec![
            SignalNotification {
                ordinal: 0,
                padding_version: 1,
                plaintext: bytes::Bytes::from_static(b"a"),
                kind: SignalEnvelopeKind::Message,
                enc_type: SignalEnvelopeEncoding::Session,
            },
            SignalNotification {
                ordinal: 1,
                padding_version: 1,
                plaintext: bytes::Bytes::from_static(b"b"),
                kind: SignalEnvelopeKind::History,
                enc_type: SignalEnvelopeEncoding::Session,
            },
        ];
        assert!(work.commit(stanza.clone(), jobs.clone()).await.is_err());
        assert_eq!(work.delta().await.writes.get(&key(1)), Some(&Some(vec![4])));
        backend.fail.store(false, Ordering::Relaxed);
        assert_eq!(work.commit(stanza, jobs).await.unwrap(), vec!["0", "1"]);
        assert_eq!(backend.calls.load(Ordering::Relaxed), 3);
    }

    struct SnapshotStore;

    struct ConflictOnceStore(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl SignalAtomicStore for ConflictOnceStore {
        async fn signal_snapshot(&self, keys: Vec<SignalKey>) -> Result<SignalSnapshot, String> {
            SnapshotStore.signal_snapshot(keys).await
        }
        async fn find_signal_stanza_commit(
            &self,
            _: &SignalStanzaEnvelope,
        ) -> Result<Option<Vec<String>>, String> {
            Ok(None)
        }
        async fn commit_signal_delta(&self, _: SignalDelta) -> Result<(), SignalCommitError> {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Err(SignalCommitError::Conflict)
            } else {
                Ok(())
            }
        }
        async fn commit_signal_notifications(
            &self,
            _: SignalDelta,
            _: SignalStanzaEnvelope,
            _: Vec<SignalNotification>,
        ) -> Result<Vec<String>, SignalCommitError> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn conflict_retries_with_fresh_decrypt_and_no_job() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let backend = Arc::new(ConflictOnceStore(AtomicUsize::new(0)));
        let decrypts = Arc::new(AtomicUsize::new(0));
        let stanza = SignalStanzaEnvelope { identity: SignalStanzaIdentity {
            message_id: "id".into(),
            chat: "chat".into(),
            sender: "sender".into(),
        }, node_bytes: bytes::Bytes::from_static(b"node") };
        let result = run_signal_attempts(
            backend.clone(),
            stanza,
            NonZeroU32::new(2).unwrap(),
            |work| {
                let decrypts = decrypts.clone();
                async move {
                    decrypts.fetch_add(1, Ordering::SeqCst);
                    work.write(key(1), Some(vec![4])).await?;
                    Ok((42, Vec::new()))
                }
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(result, SignalStanzaResult::Processed { value: 42, jobs } if jobs.is_empty())
        );
        assert_eq!(decrypts.load(Ordering::SeqCst), 2);
        assert_eq!(backend.0.load(Ordering::SeqCst), 2);
    }

    #[async_trait::async_trait]
    impl SignalAtomicStore for SnapshotStore {
        async fn signal_snapshot(&self, keys: Vec<SignalKey>) -> Result<SignalSnapshot, String> {
            Ok(SignalSnapshot {
                generation: 1,
                entries: keys
                    .into_iter()
                    .map(|key| {
                        (
                            key,
                            VersionedSignalValue {
                                revision: SignalRevision(2),
                                value: Some(vec![3]),
                            },
                        )
                    })
                    .collect(),
            })
        }

        async fn commit_signal_delta(&self, _: SignalDelta) -> Result<(), SignalCommitError> {
            panic!("reading or writing overlay must not flush")
        }

        async fn find_signal_stanza_commit(
            &self,
            _: &SignalStanzaEnvelope,
        ) -> Result<Option<Vec<String>>, String> {
            Ok(None)
        }

        async fn commit_signal_notifications(
            &self,
            _: SignalDelta,
            _: SignalStanzaEnvelope,
            _: Vec<SignalNotification>,
        ) -> Result<Vec<String>, SignalCommitError> {
            panic!("reading or writing overlay must not commit")
        }
    }

    #[tokio::test]
    async fn unit_of_work_captures_local_writes_without_publishing() {
        let work = SignalUnitOfWork::begin(Arc::new(SnapshotStore))
            .await
            .unwrap();
        assert_eq!(work.read(&key(1)).await.unwrap(), Some(vec![3]));
        work.write(key(1), Some(vec![4])).await.unwrap();
        work.write(key(2), None).await.unwrap();
        let delta = work.delta().await;
        assert!(delta.reads.get(&key(1)) == Some(&SignalRevision(2)));
        assert!(delta.reads.get(&key(2)) == Some(&SignalRevision(2)));
        assert_eq!(delta.writes.get(&key(1)), Some(&Some(vec![4])));
        assert_eq!(delta.writes.get(&key(2)), Some(&None));
        let invalidations = delta.cache_keys();
        assert_eq!(invalidations.len(), 2);
        assert!(
            invalidations
                .iter()
                .all(|key| key.kind == wacore::store::traits::SignalRecordKind::PreKey)
        );
    }

    #[tokio::test]
    async fn session_adapter_roundtrips_only_in_local_delta() {
        use wacore::libsignal::protocol::{ProtocolAddress, SessionRecord, SessionStore};
        let work = Arc::new(
            SignalUnitOfWork::begin(Arc::new(SnapshotStore))
                .await
                .unwrap(),
        );
        let mut session = OverlaySessionStore(work.clone());
        let address = ProtocolAddress::new("15550001000", 0u32.into());
        session
            .store_session(&address, SessionRecord::new_fresh())
            .await
            .unwrap();
        assert!(session.has_session(&address).await.unwrap());
        assert!(session.load_session(&address).await.unwrap().is_some());
        assert_eq!(work.delta().await.writes.len(), 1);
    }

    #[tokio::test]
    async fn sender_adapter_roundtrips_only_in_local_delta() {
        use wacore::libsignal::protocol::{SenderKeyRecord, SenderKeyStore};
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        let work = Arc::new(
            SignalUnitOfWork::begin(Arc::new(SnapshotStore))
                .await
                .unwrap(),
        );
        let mut sender = OverlaySenderKeyStore(work.clone());
        let name = SenderKeyName::from_parts("group@g.us", "sender@s.whatsapp.net:0");
        sender
            .store_sender_key(&name, SenderKeyRecord::new_empty())
            .await
            .unwrap();
        assert!(sender.load_sender_key(&name).await.unwrap().is_some());
        assert_eq!(work.delta().await.writes.len(), 1);
    }

    #[tokio::test]
    async fn consumed_prekey_is_only_tombstoned_locally() {
        use wacore::libsignal::protocol::PreKeyStore;
        let work = Arc::new(
            SignalUnitOfWork::begin(Arc::new(SnapshotStore))
                .await
                .unwrap(),
        );
        let mut store = OverlayPreKeyStore(work.clone());
        store.remove_pre_key(42u32.into()).await.unwrap();
        let delta = work.delta().await;
        assert_eq!(delta.writes.get(&prekey_key(42)), Some(&None));
        assert!(delta.reads.get(&prekey_key(42)) == Some(&SignalRevision(2)));
    }

    #[tokio::test]
    async fn invalid_signed_prekey_fails_without_committing() {
        use wacore::libsignal::protocol::SignedPreKeyStore;
        let work = Arc::new(
            SignalUnitOfWork::begin(Arc::new(SnapshotStore))
                .await
                .unwrap(),
        );
        let store = OverlaySignedPreKeyStore(work.clone());
        assert!(store.get_signed_pre_key(42u32.into()).await.is_err());
        assert!(work.delta().await.writes.is_empty());
    }

    fn key(id: u8) -> SignalKey {
        SignalKey {
            kind: SignalKeyKind::PreKey,
            id: vec![id],
        }
    }

    #[test]
    fn coordinator_clones_share_the_same_lock() {
        let coordinator = SignalCoordinator::default();
        let concurrent = coordinator.clone();
        let guard = coordinator.lock.try_lock().expect("uncontended lock");
        assert!(concurrent.lock.try_lock().is_none());
        drop(guard);
        assert!(concurrent.lock.try_lock().is_some());
    }

    #[test]
    fn sender_key_uses_legacy_group_and_sender_key() {
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        let first = SenderKeyName::from_parts("group@g.us", "alice@s.whatsapp.net:0");
        let second = SenderKeyName::from_parts("group@g.us", "bob@s.whatsapp.net:0");
        let first_key = SignalKey::sender_key(&first);
        let second_key = SignalKey::sender_key(&second);
        assert!(first_key != second_key);
        assert_eq!(first_key.id, first.cache_key().as_bytes());

        let mut entries = BTreeMap::new();
        entries.insert(
            first_key.clone(),
            VersionedSignalValue {
                revision: SignalRevision(41),
                value: Some(vec![7]),
            },
        );
        entries.insert(
            second_key.clone(),
            VersionedSignalValue {
                revision: SignalRevision(42),
                value: Some(vec![8]),
            },
        );
        let mut overlay = SignalOverlay::new(SignalSnapshot {
            generation: 4,
            entries,
        });
        assert_eq!(overlay.get(&first_key).unwrap(), Some([7].as_slice()));
        overlay.put(first_key.clone(), None).unwrap();
        overlay.put(second_key.clone(), Some(vec![9])).unwrap();
        let delta = overlay.delta();
        assert!(delta.reads.get(&first_key) == Some(&SignalRevision(41)));
        assert!(delta.reads.get(&second_key) == Some(&SignalRevision(42)));
        assert_eq!(delta.writes.get(&first_key), Some(&None));
        assert_eq!(delta.writes.get(&second_key), Some(&Some(vec![9])));
        assert_eq!(overlay.delta().base_generation, 4);
    }

    #[test]
    fn tombstone_is_distinct_from_unloaded_and_flush_is_reentrant() {
        let mut entries = BTreeMap::new();
        entries.insert(
            key(1),
            VersionedSignalValue {
                revision: SignalRevision(9),
                value: Some(vec![42]),
            },
        );
        entries.insert(
            key(2),
            VersionedSignalValue {
                revision: SignalRevision(12),
                value: None,
            },
        );
        let mut overlay = SignalOverlay::new(SignalSnapshot {
            generation: 3,
            entries,
        });
        assert_eq!(overlay.get(&key(2)).unwrap(), None);
        assert_eq!(overlay.get(&key(3)), Err(KeyNotLoaded));
        overlay.put(key(1), None).unwrap();
        assert_eq!(overlay.get(&key(1)).unwrap(), None);
        let first = overlay.delta();
        let second = overlay.delta();
        assert!(first.reads.get(&key(1)) == Some(&SignalRevision(9)));
        assert!(first.reads.get(&key(2)) == Some(&SignalRevision(12)));
        assert_eq!(first.writes.get(&key(1)), Some(&None));
        assert_eq!(second.writes.get(&key(1)), Some(&None));
        assert_eq!(second.base_generation, 3);
        assert!(overlay.put(key(3), Some(vec![0])).is_err());
    }

    #[test]
    fn incremental_snapshot_rejects_reset_and_conflicting_entries_atomically() {
        let mut entries = BTreeMap::new();
        entries.insert(
            key(1),
            VersionedSignalValue {
                revision: SignalRevision(4),
                value: Some(vec![1]),
            },
        );
        let mut overlay = SignalOverlay::new(SignalSnapshot {
            generation: 5,
            entries,
        });
        let mut next = BTreeMap::new();
        next.insert(
            key(2),
            VersionedSignalValue {
                revision: SignalRevision(0),
                value: None,
            },
        );
        assert_eq!(
            overlay.merge_snapshot(SignalSnapshot {
                generation: 6,
                entries: next.clone()
            }),
            Err(SnapshotMergeError::GenerationChanged)
        );
        assert_eq!(overlay.get(&key(2)), Err(KeyNotLoaded));
        next.insert(
            key(1),
            VersionedSignalValue {
                revision: SignalRevision(9),
                value: Some(vec![2]),
            },
        );
        assert_eq!(
            overlay.merge_snapshot(SignalSnapshot {
                generation: 5,
                entries: next
            }),
            Err(SnapshotMergeError::ConflictingEntry)
        );
        assert_eq!(overlay.get(&key(2)), Err(KeyNotLoaded));
        let mut accepted = BTreeMap::new();
        accepted.insert(
            key(2),
            VersionedSignalValue {
                revision: SignalRevision(0),
                value: None,
            },
        );
        overlay
            .merge_snapshot(SignalSnapshot {
                generation: 5,
                entries: accepted,
            })
            .unwrap();
        assert_eq!(overlay.get(&key(2)), Ok(None));
    }
}
