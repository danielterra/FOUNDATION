//! Bounded metadata for an account-scoped pending-message journal.
//! The caller owns the transaction that updates a bucket and its journal row.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use whatsapp_rust::wacore::store::traits::pending_group_sender;

pub const MAX_SENDERS: usize = 400;
pub const MAX_SENDER_BYTES: usize = 128;
pub const MAX_BUCKET_BYTES: usize = 128 * 1024;
pub const MAX_RECORD_BYTES: usize = 4096;
const STORAGE_PREDICATE: &str = "foundation:whatsappStoragePayload";
const STORAGE_CLASS: &str = "foundation:WhatsAppStorageRecord";
const ORIGIN: &str = "whatsapp_local_store";

// @story foundation:UserStory_1794857495179
// @ac foundation:AcceptanceCriterion_1794898585915
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingGroupBucket {
    version: u8,
    senders: Vec<String>,
}

impl PendingGroupBucket {
    pub fn empty() -> Self {
        Self {
            version: 1,
            senders: Vec::new(),
        }
    }

    /// Input must already have been read through the bounded Core API.
    pub fn decode(value: &str) -> Result<Self, &'static str> {
        if value.len() > MAX_BUCKET_BYTES {
            return Err("pending group metadata exceeds bound");
        }
        let bucket: Self =
            serde_json::from_str(value).map_err(|_| "invalid pending group metadata")?;
        if bucket.version != 1 || bucket.senders.len() > MAX_SENDERS {
            return Err("invalid pending group metadata");
        }
        let mut unique = HashSet::new();
        for sender in &bucket.senders {
            if sender.is_empty() || sender.len() > MAX_SENDER_BYTES || !unique.insert(sender) {
                return Err("invalid pending group metadata");
            }
            // The upstream validator checks syntax and the physical sender bound.
            pending_group_sender(&mut std::iter::empty(), sender)
                .map_err(|_| "invalid pending group metadata")?;
        }
        Ok(bucket)
    }

    pub fn insert(&mut self, sender: &str) -> Result<bool, &'static str> {
        if sender.is_empty() || sender.len() > MAX_SENDER_BYTES {
            return Err("invalid pending group sender");
        }
        pending_group_sender(&mut std::iter::empty(), sender)
            .map_err(|_| "invalid pending group sender")?;
        if self.senders.iter().any(|old| old == sender) {
            return Ok(false);
        }
        if self.senders.len() >= MAX_SENDERS {
            return Err("pending group sender limit reached");
        }
        self.senders.push(sender.to_owned());
        self.senders.sort_unstable();
        Ok(true)
    }

    pub fn remove(&mut self, sender: &str) -> bool {
        let original = self.senders.len();
        self.senders.retain(|old| old != sender);
        original != self.senders.len()
    }

    pub fn select(&self, sender: &str) -> Result<Option<String>, &'static str> {
        pending_group_sender(&mut self.senders.iter().map(|s| Some(s.as_str())), sender)
            .map_err(|_| "ambiguous or invalid pending group sender")
    }

    pub fn encode(&self) -> Result<String, &'static str> {
        let value = serde_json::to_string(self).map_err(|_| "invalid pending group metadata")?;
        if value.len() > MAX_BUCKET_BYTES {
            return Err("pending group metadata exceeds bound");
        }
        Ok(value)
    }
}

/// Length framing prevents distinct account/chat/id tuples sharing a key.
pub fn bucket_key(scope: &str, chat: &str, id: &str) -> Result<String, &'static str> {
    if scope.is_empty()
        || chat.is_empty()
        || id.is_empty()
        || scope.len() > 1024
        || chat.len() > 1024
        || id.len() > 1024
    {
        return Err("invalid pending group identity");
    }
    let mut hash = Sha256::new();
    hash.update(b"foundation-pending-group-v1\0");
    for part in [scope, chat, id] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    Ok(hex::encode(hash.finalize()))
}

/// A reference to a separately persisted private file, never the message bytes.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingFileRef {
    pub marker: String,
    pub identity: String,
    pub row_hash: String,
    pub digest: String,
    pub path: String,
    pub size: i64,
}

#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub struct PendingMetadataSnapshot {
    pub group_revision: Option<i64>,
    pub row_revision: Option<i64>,
    pub row_value: Option<String>,
    pub file: Option<PendingFileRef>,
}

/// The caller holds one read transaction while this returns group and row.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn read_pending_metadata(
    conn: &crate::owl::Connection,
    scope: &str,
    chat: &str,
    sender: &str,
    id: &str,
) -> Result<PendingMetadataSnapshot, String> {
    let snapshot =
        crate::owl::current_snapshot_tx(conn).map_err(|_| "pending snapshot unavailable")?;
    let group = format!(
        "foundation:WhatsAppPendingGroup_{}",
        bucket_key(scope, chat, id)?
    );
    let row = format!(
        "foundation:WhatsAppPendingRow_{}",
        row_key(scope, chat, sender, id)?
    );
    let group_state = crate::owl::bounded_string_literal_state_as_of(
        conn,
        &group,
        STORAGE_PREDICATE,
        snapshot,
        MAX_BUCKET_BYTES,
    )
    .map_err(|_| "pending group metadata unavailable")?;
    let row_state = crate::owl::bounded_string_literal_state_as_of(
        conn,
        &row,
        STORAGE_PREDICATE,
        snapshot,
        MAX_RECORD_BYTES,
    )
    .map_err(|_| "pending row metadata unavailable")?;
    let bucket = group_state
        .value
        .as_deref()
        .map(PendingGroupBucket::decode)
        .transpose()?;
    let indexed = bucket
        .as_ref()
        .is_some_and(|b| b.senders.iter().any(|s| s == sender));
    if indexed != row_state.value.is_some() {
        return Err("pending index and row disagree".into());
    }
    let file = row_state
        .value
        .as_deref()
        .map(|value| -> Result<PendingFileRef, String> {
            let file: PendingFileRef =
                serde_json::from_str(value).map_err(|_| "invalid pending file reference")?;
            file.validate()?;
            if file.row_hash != row_key(scope, chat, sender, id)? {
                return Err("pending file scope conflict".into());
            }
            Ok(file)
        })
        .transpose()?;
    Ok(PendingMetadataSnapshot {
        group_revision: group_state.revision_tx,
        row_revision: row_state.revision_tx,
        row_value: row_state.value,
        file,
    })
}

/// Resolve a group alias without leaving the caller's read snapshot.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn read_group_pending_metadata(
    conn: &crate::owl::Connection,
    scope: &str,
    chat: &str,
    sender: &str,
    id: &str,
) -> Result<Option<(String, PendingMetadataSnapshot)>, String> {
    let snapshot =
        crate::owl::current_snapshot_tx(conn).map_err(|_| "pending snapshot unavailable")?;
    let group = format!(
        "foundation:WhatsAppPendingGroup_{}",
        bucket_key(scope, chat, id)?
    );
    let group_state = crate::owl::bounded_string_literal_state_as_of(
        conn,
        &group,
        STORAGE_PREDICATE,
        snapshot,
        MAX_BUCKET_BYTES,
    )
    .map_err(|_| "pending group metadata unavailable")?;
    let Some(bucket) = group_state
        .value
        .as_deref()
        .map(PendingGroupBucket::decode)
        .transpose()?
    else {
        return Ok(None);
    };
    let Some(physical_sender) = bucket.select(sender)? else {
        return Ok(None);
    };
    let row = read_pending_metadata(conn, scope, chat, &physical_sender, id)?;
    if row.file.is_none() {
        return Err("pending index and row disagree".into());
    }
    Ok(Some((physical_sender, row)))
}

#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
impl PendingFileRef {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        let lower_hex = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        };
        let file_id = self.marker.strip_prefix("foundation:File_");
        let digest = self.digest.strip_prefix("sha256:");
        if !file_id.is_some_and(lower_hex)
            || !digest.is_some_and(lower_hex)
            || !lower_hex(&self.row_hash)
            || !self.identity.starts_with("v1:")
            || self.identity.len() > 128
            || self.path
                != format!(
                    "appdata://whatsapp/inbound_envelopes/journal_{}_{}.pending",
                    self.row_hash,
                    digest.unwrap_or("")
                )
            || self.size < 0
            || self.size > 64 * 1024 * 1024
        {
            return Err("invalid pending file reference");
        }
        Ok(())
    }
}

#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
fn cleanup_subject(proof: &PendingFileRef) -> Result<String, String> {
    proof.validate()?;
    let mut hash = Sha256::new();
    hash.update(b"foundation-pending-cleanup-v1\0");
    hash.update(proof.row_hash.as_bytes());
    hash.update(proof.digest.as_bytes());
    Ok(format!(
        "foundation:WhatsAppPendingCleanup_{}",
        hex::encode(hash.finalize())
    ))
}

/// Called in the same write transaction that retracts the pending row.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn register_pending_cleanup(
    conn: &mut crate::owl::Connection,
    proof: &PendingFileRef,
) -> Result<(), String> {
    use crate::owl::{Object, Triple};
    let subject = cleanup_subject(proof)?;
    let value = serde_json::to_string(proof).map_err(|_| "invalid pending cleanup")?;
    if value.len() > MAX_RECORD_BYTES {
        return Err("invalid pending cleanup".into());
    }
    let snapshot =
        crate::owl::current_snapshot_tx(conn).map_err(|_| "pending cleanup unavailable")?;
    let existing = crate::owl::bounded_string_literal_state_as_of(
        conn,
        &subject,
        STORAGE_PREDICATE,
        snapshot,
        MAX_RECORD_BYTES,
    )
    .map_err(|_| "pending cleanup unavailable")?;
    if let Some(old) = existing.value {
        if old == value {
            return Ok(());
        }
        return Err("pending cleanup conflict".into());
    }
    let triples = [
        Triple::new(&subject, "rdf:type", Object::Iri(STORAGE_CLASS.into())),
        Triple::new(
            &subject,
            STORAGE_PREDICATE,
            Object::Literal {
                value,
                datatype: Some("xsd:string".into()),
                language: None,
            },
        ),
    ];
    crate::owl::assert_raw_triples_with_tx(conn, &triples, ORIGIN)
        .map_err(|_| "pending cleanup write failed")?;
    Ok(())
}

/// Check the exact cleanup marker and ensure no live row still names this file.
/// The caller must hold a read/write transaction and the SDK identity lease.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn pending_cleanup_is_safe(
    conn: &crate::owl::Connection,
    proof: &PendingFileRef,
) -> Result<bool, String> {
    let subject = cleanup_subject(proof)?;
    let snapshot =
        crate::owl::current_snapshot_tx(conn).map_err(|_| "pending cleanup unavailable")?;
    let marker = crate::owl::bounded_string_literal_state_as_of(
        conn,
        &subject,
        STORAGE_PREDICATE,
        snapshot,
        MAX_RECORD_BYTES,
    )
    .map_err(|_| "pending cleanup unavailable")?;
    let expected = serde_json::to_string(proof).map_err(|_| "invalid pending cleanup")?;
    if marker.value.as_deref() != Some(expected.as_str()) {
        return Ok(false);
    }
    let row = format!("foundation:WhatsAppPendingRow_{}", proof.row_hash);
    let active = crate::owl::bounded_string_literal_state_as_of(
        conn,
        &row,
        STORAGE_PREDICATE,
        snapshot,
        MAX_RECORD_BYTES,
    )
    .map_err(|_| "pending row metadata unavailable")?;
    if let Some(value) = active.value {
        let current: PendingFileRef =
            serde_json::from_str(&value).map_err(|_| "invalid pending file reference")?;
        current.validate()?;
        if current.row_hash != proof.row_hash {
            return Err("pending file scope conflict".into());
        }
        if current.path == proof.path {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Retract the exact cleanup marker after file deletion. The caller holds the
/// same immediate write transaction used for the safety check.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn finish_pending_cleanup(
    conn: &mut crate::owl::Connection,
    proof: &PendingFileRef,
) -> Result<bool, String> {
    use crate::owl::{Object, Triple};
    if !pending_cleanup_is_safe(conn, proof)? {
        return Ok(false);
    }
    let subject = cleanup_subject(proof)?;
    let value = serde_json::to_string(proof).map_err(|_| "invalid pending cleanup")?;
    let marker = Triple::new(
        &subject,
        STORAGE_PREDICATE,
        Object::Literal {
            value,
            datatype: Some("xsd:string".into()),
            language: None,
        },
    );
    crate::owl::retract_raw_triples(conn, &[marker], ORIGIN)
        .map_err(|_| "pending cleanup finish failed")?;
    Ok(true)
}

/// Verify the protected file marker in the same snapshot as the pending row.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn verify_pending_file_reference_at(
    conn: &crate::owl::Connection,
    proof: &PendingFileRef,
    snapshot: i64,
) -> Result<(), String> {
    proof.validate()?;
    if proof.marker
        != crate::whatsapp_store::stable_iri(
            "File",
            &format!("internal-file-identity\0{}", proof.identity),
        )
    {
        return Err("pending file provenance invalid".into());
    }
    for (subject, predicate, expected) in [
        (&proof.marker, "rdf:type", "foundation:File"),
        (&proof.marker, "foundation:hasStatus", "foundation:Pending"),
    ] {
        let actual =
            crate::owl::bounded_reference_state_as_of(conn, subject, predicate, snapshot, 256)
                .map_err(|_| "pending file provenance invalid")?;
        if actual.value.as_deref() != Some(expected) {
            return Err("pending file provenance invalid".into());
        }
    }
    for (subject, predicate, expected) in [
        (
            &proof.marker,
            crate::core_ontology::file_protection::IDENTITY_PROPERTY,
            proof.identity.as_str(),
        ),
        (
            &proof.marker,
            crate::core_ontology::file_protection::PUBLICATION_STATE_PROPERTY,
            "published",
        ),
        (&proof.marker, "foundation:fileHash", proof.digest.as_str()),
    ] {
        let actual = crate::owl::bounded_string_literal_state_as_of(
            conn, subject, predicate, snapshot, 1024,
        )
        .map_err(|_| "pending file provenance invalid")?;
        if actual.value.as_deref() != Some(expected) {
            return Err("pending file provenance invalid".into());
        }
    }
    Ok(())
}

pub fn row_key(scope: &str, chat: &str, sender: &str, id: &str) -> Result<String, &'static str> {
    if sender.is_empty() || sender.len() > MAX_SENDER_BYTES {
        return Err("invalid pending sender");
    }
    let group = bucket_key(scope, chat, id)?;
    let mut hash = Sha256::new();
    hash.update(b"foundation-pending-row-v1\0");
    hash.update(group.as_bytes());
    hash.update((sender.len() as u64).to_be_bytes());
    hash.update(sender.as_bytes());
    Ok(hex::encode(hash.finalize()))
}

/// Atomically updates the protected-file reference and its group index.
/// The caller stages and verifies the file and retains the SDK lease through
/// this entire transaction, including any detached writer work.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn put_pending_metadata<F>(
    conn: &mut crate::owl::Connection,
    scope: &str,
    chat: &str,
    sender: &str,
    id: &str,
    expected_group_revision: Option<i64>,
    expected_row_revision: Option<i64>,
    file: &PendingFileRef,
    register_file: F,
) -> Result<bool, String>
where
    F: FnOnce(&mut crate::owl::Connection) -> Result<(), String>,
{
    use crate::owl::{Object, Triple};
    file.validate().map_err(str::to_string)?;
    if file.row_hash != row_key(scope, chat, sender, id)? {
        return Err("pending file scope conflict".into());
    }
    let group = format!(
        "foundation:WhatsAppPendingGroup_{}",
        bucket_key(scope, chat, id)?
    );
    let row = format!(
        "foundation:WhatsAppPendingRow_{}",
        row_key(scope, chat, sender, id)?
    );
    let value = serde_json::to_string(file).map_err(|_| "invalid pending file reference")?;
    if value.len() > MAX_RECORD_BYTES {
        return Err("invalid pending file reference".into());
    }
    crate::owl::with_transaction(conn, |conn| {
        let snapshot =
            crate::owl::current_snapshot_tx(conn).map_err(|_| "pending snapshot unavailable")?;
        let group_state = crate::owl::bounded_string_literal_state_as_of(
            conn,
            &group,
            STORAGE_PREDICATE,
            snapshot,
            MAX_BUCKET_BYTES,
        )
        .map_err(|_| "pending group metadata unavailable")?;
        let row_state = crate::owl::bounded_string_literal_state_as_of(
            conn,
            &row,
            STORAGE_PREDICATE,
            snapshot,
            MAX_RECORD_BYTES,
        )
        .map_err(|_| "pending row metadata unavailable")?;
        if group_state.revision_tx != expected_group_revision
            || row_state.revision_tx != expected_row_revision
        {
            return Ok(false);
        }
        let mut bucket = match group_state.value {
            Some(value) => PendingGroupBucket::decode(&value)?,
            None => PendingGroupBucket::empty(),
        };
        if bucket.senders.iter().any(|old| old == sender) != row_state.value.is_some() {
            return Err("pending index and row disagree".into());
        }
        if let Some(previous) = row_state.value.as_deref() {
            let previous: PendingFileRef =
                serde_json::from_str(previous).map_err(|_| "invalid pending file reference")?;
            previous.validate()?;
            if previous.row_hash != row_key(scope, chat, sender, id)? {
                return Err("pending file scope conflict".into());
            }
        }
        bucket.insert(sender)?;
        let bucket_value = bucket.encode()?;
        register_file(conn)?;
        let literal = |subject: &str, value: String| {
            Triple::new(
                subject,
                STORAGE_PREDICATE,
                Object::Literal {
                    value,
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let triples = [
            Triple::new(&group, "rdf:type", Object::Iri(STORAGE_CLASS.into())),
            Triple::new(&row, "rdf:type", Object::Iri(STORAGE_CLASS.into())),
            literal(&group, bucket_value),
            literal(&row, value),
        ];
        crate::owl::assert_raw_triples_with_tx(conn, &triples, ORIGIN)
            .map_err(|_| "pending metadata write failed")?;
        Ok(true)
    })
    .map_err(|_| "pending metadata transaction failed".into())
}

/// Retract a matching reference and update its index in one transaction.
/// The physical file is deliberately not deleted here: another durable RAW
/// reference may still own the same content.
#[cfg(any(feature = "synthetic-harness", feature = "paired-journal-pilot"))]
pub fn delete_pending_metadata<F>(
    conn: &mut crate::owl::Connection,
    scope: &str,
    chat: &str,
    sender: &str,
    id: &str,
    expected_group_revision: Option<i64>,
    expected_row_revision: Option<i64>,
    expected_row_value: Option<&str>,
    after_retract: F,
) -> Result<bool, String>
where
    F: FnOnce(&mut crate::owl::Connection) -> Result<(), String>,
{
    use crate::owl::{Object, Triple};
    if expected_row_value.is_some_and(|value| value.len() > MAX_RECORD_BYTES) {
        return Err("invalid pending row metadata".into());
    }
    let group = format!(
        "foundation:WhatsAppPendingGroup_{}",
        bucket_key(scope, chat, id)?
    );
    let row = format!(
        "foundation:WhatsAppPendingRow_{}",
        row_key(scope, chat, sender, id)?
    );
    crate::owl::with_transaction(conn, |conn| {
        let snapshot =
            crate::owl::current_snapshot_tx(conn).map_err(|_| "pending snapshot unavailable")?;
        let group_state = crate::owl::bounded_string_literal_state_as_of(
            conn,
            &group,
            STORAGE_PREDICATE,
            snapshot,
            MAX_BUCKET_BYTES,
        )
        .map_err(|_| "pending group metadata unavailable")?;
        let row_state = crate::owl::bounded_string_literal_state_as_of(
            conn,
            &row,
            STORAGE_PREDICATE,
            snapshot,
            MAX_RECORD_BYTES,
        )
        .map_err(|_| "pending row metadata unavailable")?;
        if group_state.revision_tx != expected_group_revision
            || row_state.revision_tx != expected_row_revision
            || row_state.value.as_deref() != expected_row_value
        {
            return Ok(false);
        }
        let mut bucket = match group_state.value.as_deref() {
            Some(value) => PendingGroupBucket::decode(value)?,
            None => PendingGroupBucket::empty(),
        };
        if bucket.senders.iter().any(|old| old == sender) != row_state.value.is_some() {
            return Err("pending index and row disagree".into());
        }
        let Some(row_value) = row_state.value else {
            return Ok(true);
        };
        let file: PendingFileRef =
            serde_json::from_str(&row_value).map_err(|_| "invalid pending file reference")?;
        file.validate()?;
        if file.row_hash != row_key(scope, chat, sender, id)? {
            return Err("pending file scope conflict".into());
        }
        if !bucket.remove(sender) {
            return Err("pending group sender missing".into());
        }
        let literal = |subject: &str, value: String| {
            Triple::new(
                subject,
                STORAGE_PREDICATE,
                Object::Literal {
                    value,
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        crate::owl::retract_raw_triples(conn, &[literal(&row, row_value)], ORIGIN)
            .map_err(|_| "pending row retraction failed")?;
        after_retract(conn)?;
        crate::owl::assert_raw_triples_with_tx(conn, &[literal(&group, bucket.encode()?)], ORIGIN)
            .map_err(|_| "pending group write failed")?;
        Ok(true)
    })
    .map_err(|_| "pending metadata transaction failed".into())
}
