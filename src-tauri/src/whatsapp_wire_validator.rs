//! Streaming validation of protobuf field occurrences before decoding.
//!
//! The schema must be supplied by the exact descriptor used by the decoder.
//! Structural validation never establishes that a field was interpreted.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireKind<'a> {
    Varint,
    Enum(&'a str),
    Fixed64,
    Bytes,
    String,
    Message(&'a str),
    Map(&'a str, u32),
    Fixed32,
    Group,
}

#[derive(Clone, Copy, Debug)]
pub struct Field<'a> {
    pub kind: WireKind<'a>,
    pub repeated: bool,
}

/// Adapter for the descriptor actually used by the protobuf decoder.
pub trait Schema {
    fn field<'a>(&'a self, message: &str, number: u32) -> Option<Field<'a>>;
    fn enum_contains(&self, name: &str, value: i32) -> bool;
    fn required_fields(&self, _message: &str) -> Option<Vec<u32>> {
        Some(Vec::new())
    }
    fn oneof_index(&self, _message: &str, _number: u32) -> Option<u16> {
        None
    }
    fn map_field<'a>(
        &'a self,
        _message: &str,
        _number: u32,
        _entry_field: u32,
    ) -> Option<Field<'a>> {
        None
    }
    fn is_message_secret_field(&self, _message: &str, _number: u32) -> Option<bool> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationError {
    SizeLimit,
    DepthLimit,
    FieldLimit,
    InvalidWire,
    UnknownField,
    UnknownEnum,
    UnsupportedGroup,
    InvalidCompression,
    SchemaUnavailable,
    BucketLimit,
    MissingRequired,
    OccurrenceLimit,
    CoverageIncomplete,
    CoverageMismatch,
    CoverageUnsupportedPacked,
    SecretField,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_depth: usize,
    pub max_fields: usize,
}

/// Validate the entire original zlib HistorySync block, not just conversations.
/// Successful structural validation alone never authorizes acknowledgement.
// @story foundation:UserStory_1794857495179
pub fn validate_history_sync_zlib(
    compressed: &[u8],
    max_compressed_bytes: usize,
    limits: Limits,
) -> Result<(), ValidationError> {
    let schema = cached_schema()?;
    let decompressed = inflate_limited(compressed, max_compressed_bytes, limits.max_bytes)?;
    validate(schema, "whatsapp.HistorySync", &decompressed, limits)
}

/// Check every field in the original decoded Message payload against the linked descriptor.
/// This verifies structure, not whether each known field has been interpreted.
// @story foundation:UserStory_1794857495179
pub fn validate_message_payload(bytes: &[u8], limits: Limits) -> Result<(), ValidationError> {
    validate(cached_schema()?, "whatsapp.Message", bytes, limits)
}

// @story foundation:UserStory_1794857495179
pub fn validate_message_without_secret(
    bytes: &[u8],
    limits: Limits,
) -> Result<(), ValidationError> {
    if bytes.len() > limits.max_bytes {
        return Err(ValidationError::SizeLimit);
    }
    let mut fields = 0;
    validate_message(
        cached_schema()?,
        "whatsapp.Message",
        bytes,
        limits,
        0,
        &mut fields,
        true,
    )
}

fn cached_schema() -> Result<&'static WaprotoSchema, ValidationError> {
    use std::sync::OnceLock;
    static SCHEMA: OnceLock<Result<WaprotoSchema, ()>> = OnceLock::new();
    SCHEMA
        .get_or_init(|| WaprotoSchema::new().map_err(|_| ()))
        .as_ref()
        .map_err(|_| ValidationError::SchemaUnavailable)
}

fn inflate_limited(
    compressed: &[u8],
    max_compressed_bytes: usize,
    max_bytes: usize,
) -> Result<Vec<u8>, ValidationError> {
    if compressed.len() > max_compressed_bytes {
        return Err(ValidationError::SizeLimit);
    }
    let mut decoder = flate2::Decompress::new(true);
    let mut decompressed = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let before_in = decoder.total_in();
        let before_out = decoder.total_out();
        let input_offset =
            usize::try_from(before_in).map_err(|_| ValidationError::InvalidCompression)?;
        let status = decoder
            .decompress(
                &compressed[input_offset..],
                &mut buffer,
                flate2::FlushDecompress::None,
            )
            .map_err(|_| ValidationError::InvalidCompression)?;
        let written = usize::try_from(decoder.total_out() - before_out)
            .map_err(|_| ValidationError::SizeLimit)?;
        if written > max_bytes.saturating_sub(decompressed.len()) {
            return Err(ValidationError::SizeLimit);
        }
        decompressed.extend_from_slice(&buffer[..written]);
        if status == flate2::Status::StreamEnd {
            if decoder.total_in() != compressed.len() as u64 {
                return Err(ValidationError::InvalidCompression);
            }
            break;
        }
        if decoder.total_in() == before_in && decoder.total_out() == before_out {
            return Err(ValidationError::InvalidCompression);
        }
    }
    Ok(decompressed)
}

/// Path identity is stable only for the same exact compressed block and version.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct OccurrenceSegment {
    pub tag: u32,
    pub ordinal: u32,
}

pub struct RawOccurrence {
    path: Vec<OccurrenceSegment>,
    bytes: std::ops::Range<usize>,
    wire_type: u8,
    node: usize,
    local_anomaly: bool,
    direct_anomaly: bool,
    ancestor_anomaly: bool,
    packed: bool,
}

impl RawOccurrence {
    pub fn path(&self) -> &[OccurrenceSegment] {
        &self.path
    }
    pub fn wire_type(&self) -> u8 {
        self.wire_type
    }
    /// Structural anomalies in this occurrence's message and descendants.
    pub fn local_anomaly(&self) -> bool {
        self.local_anomaly
    }
    /// Structural anomalies on the field's immediate parent/message only.
    pub fn direct_anomaly(&self) -> bool {
        self.direct_anomaly
    }
    /// Direct structural anomalies in any ancestor message.
    pub fn ancestor_anomaly(&self) -> bool {
        self.ancestor_anomaly
    }
}

impl HistoryOccurrences {
    /// Approximate heap retained by an extracted history page, including its
    /// payload buffer, occurrence table, and per-occurrence paths. This lets
    /// callers place a strict memory budget on page caches without exposing
    /// the stored payload bytes.
    pub(crate) fn retained_memory_bytes(&self) -> usize {
        self.data.capacity()
            + self.occurrences.capacity() * std::mem::size_of::<RawOccurrence>()
            + self
                .occurrences
                .iter()
                .map(|occurrence| {
                    occurrence.path.capacity() * std::mem::size_of::<OccurrenceSegment>()
                })
                .sum::<usize>()
    }
}

struct OccurrenceNode {
    parent: Option<usize>,
    direct_anomaly: bool,
}

/// Diagnostic result. The returned slices can contain sensitive data.
/// Structural evidence never proves semantic interpretation or permits ACK.
pub struct HistoryOccurrences {
    data: Vec<u8>,
    occurrences: Vec<RawOccurrence>,
    inconclusive: bool,
    complete_inventory: bool,
    session_bound: bool,
    compressed_digest: [u8; 32],
}

/// Opaque identity produced only from an occurrence in the supplied wire block.
/// It binds provenance, not a database commit or semantic interpretation.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OccurrenceIdentity {
    binding: [u8; 32],
    path: Vec<OccurrenceSegment>,
}

/// Text and context read from a single unmerged wire occurrence.
/// This object is not proof of persistence or complete page interpretation.
#[derive(Clone)]
pub(crate) struct VerifiedHistoryText {
    identity: OccurrenceIdentity,
    conversation_id: String,
    remote_jid: String,
    message_id: String,
    participant: Option<String>,
    timestamp: i64,
    text: String,
}

pub(crate) struct VerifiedHistorySecret {
    identity: OccurrenceIdentity,
    conversation_id: String,
    remote_jid: String,
    message_id: String,
    sender: String,
    timestamp: i64,
    secret: [u8; 32],
}

pub(crate) const HISTORY_SECRET_WANTED: &[&[u32]] = &[
    &[2, 1],
    &[2, 2, 1, 1],
    &[2, 2, 1, 1, 1],
    &[2, 2, 1, 1, 2],
    &[2, 2, 1, 1, 3],
    &[2, 2, 1, 1, 4],
    &[2, 2, 1, 3],
    &[2, 2, 1, 5],
    &[2, 2, 1, 2],
    &[2, 2, 1, 2, 35, 3],
];

fn plain_text_secret_only(mut message: &[u8], secret: &[u8; 32]) -> bool {
    let (mut text_seen, mut context_seen) = (false, false);
    while !message.is_empty() {
        let Ok(tag) = varint(&mut message) else {
            return false;
        };
        if tag & 7 != 2 {
            return false;
        }
        let Ok(len) = varint(&mut message) else {
            return false;
        };
        let Ok(len) = usize::try_from(len) else {
            return false;
        };
        if len > message.len() {
            return false;
        }
        let (value, tail) = message.split_at(len);
        message = tail;
        match tag >> 3 {
            1 if !text_seen && std::str::from_utf8(value).is_ok_and(|s| !s.trim().is_empty()) => {
                text_seen = true
            }
            35 if !context_seen => {
                let mut context = value;
                if varint(&mut context).ok() != Some(26)
                    || varint(&mut context).ok() != Some(32)
                    || context != secret
                {
                    return false;
                }
                context_seen = true;
            }
            _ => return false,
        }
    }
    text_seen && context_seen
}

impl VerifiedHistorySecret {
    pub(crate) fn identity(&self) -> &OccurrenceIdentity {
        &self.identity
    }
    pub(crate) fn conversation_id(&self) -> &str {
        &self.conversation_id
    }
    pub(crate) fn remote_jid(&self) -> &str {
        &self.remote_jid
    }
    pub(crate) fn message_id(&self) -> &str {
        &self.message_id
    }
    pub(crate) fn sender(&self) -> &str {
        &self.sender
    }
    pub(crate) fn from_me(&self) -> bool {
        false
    }
    pub(crate) fn timestamp(&self) -> i64 {
        self.timestamp
    }
    pub(crate) fn secret(&self) -> &[u8; 32] {
        &self.secret
    }
}

pub(crate) const HISTORY_TEXT_WANTED: &[&[u32]] = &[
    &[2, 1],
    &[2, 2, 1, 1],
    &[2, 2, 1, 1, 1],
    &[2, 2, 1, 1, 2],
    &[2, 2, 1, 1, 3],
    &[2, 2, 1, 1, 4],
    &[2, 2, 1, 3],
    &[2, 2, 1, 5],
    &[2, 2, 1, 2, 1],
];

impl VerifiedHistoryText {
    pub(crate) fn identity(&self) -> &OccurrenceIdentity {
        &self.identity
    }
    pub(crate) fn conversation_id(&self) -> &str {
        &self.conversation_id
    }
    pub(crate) fn remote_jid(&self) -> &str {
        &self.remote_jid
    }
    pub(crate) fn message_id(&self) -> &str {
        &self.message_id
    }
    pub(crate) fn participant(&self) -> Option<&str> {
        self.participant.as_deref()
    }
    pub(crate) fn from_me(&self) -> bool {
        false
    }
    pub(crate) fn timestamp(&self) -> i64 {
        self.timestamp
    }
    pub(crate) fn text(&self) -> &str {
        &self.text
    }
}

impl OccurrenceIdentity {
    pub(crate) fn verify_source(&self, session: &str, digest: &str) -> bool {
        if session.trim().is_empty() {
            return false;
        }
        let Some(hex_digest) = digest.strip_prefix("sha256:") else {
            return false;
        };
        let mut raw_digest = [0u8; 32];
        if hex::decode_to_slice(hex_digest, &mut raw_digest).is_err() {
            return false;
        }
        self.binding == occurrence_binding(session, &raw_digest)
    }

    pub(crate) fn canonical_path(&self) -> String {
        use std::fmt::Write;
        let mut path = String::new();
        for segment in &self.path {
            let _ = write!(path, "/{}:{}", segment.tag, segment.ordinal);
        }
        path
    }

    pub(crate) fn version(&self) -> &'static str {
        "v1"
    }
}

/// Evidence asserted by the owning handler only after its durable commit.
/// Creating a value does not itself verify that a database commit occurred.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SemanticDisposition {
    Persisted,
    ProvenEphemeralControl,
    Structural,
}

pub(crate) struct SemanticClaim {
    version: u8,
    compressed_digest: [u8; 32],
    path: Vec<OccurrenceSegment>,
    disposition: SemanticDisposition,
}

pub trait SemanticPolicy {
    fn allows(&self, occurrence: &RawOccurrence, disposition: SemanticDisposition) -> bool;
}

impl HistoryOccurrences {
    pub(crate) fn verified_received_secrets(&self) -> Vec<VerifiedHistorySecret> {
        use whatsapp_rust::wacore_binary::JidExt as _;
        let mut result = Vec::new();
        for (index, occurrence) in self.occurrences.iter().enumerate() {
            let path = &occurrence.path;
            if path.len() != 6 || !path.iter().map(|s| s.tag).eq([2, 2, 1, 2, 35, 3]) {
                continue;
            }
            let Some(identity) = self.occurrence_identity(index) else {
                continue;
            };
            let Some(secret) = self
                .payload(index)
                .and_then(|v| <[u8; 32]>::try_from(v).ok())
            else {
                continue;
            };
            let info_prefix = &path[..3];
            let Some((_, message)) = self.unique_clean_scalar(info_prefix, 2, 2) else {
                continue;
            };
            if !plain_text_secret_only(message, &secret) {
                continue;
            }
            let string = |prefix: &[OccurrenceSegment], tag| -> Option<String> {
                let (_, bytes) = self.unique_clean_scalar(prefix, tag, 2)?;
                let value = std::str::from_utf8(bytes).ok()?;
                (!value.trim().is_empty()).then(|| value.to_owned())
            };
            let Some(conversation_id) = string(&path[..1], 1) else {
                continue;
            };
            let Some((key_index, _)) = self.unique_clean_scalar(info_prefix, 1, 2) else {
                continue;
            };
            let key = &self.occurrences[key_index].path;
            let Some(remote_jid) = string(key, 1) else {
                continue;
            };
            if remote_jid != conversation_id {
                continue;
            }
            if !whatsapp_rust::wacore_binary::jid::parse_jid_ref(&remote_jid)
                .is_some_and(|chat| !chat.is_bot())
            {
                continue;
            }
            let Some(message_id) = string(key, 3) else {
                continue;
            };
            let Some((_, from_me)) = self.unique_clean_scalar(key, 2, 0) else {
                continue;
            };
            let mut bytes = from_me;
            if varint(&mut bytes).ok() != Some(0) || !bytes.is_empty() {
                continue;
            }
            let Some((_, timestamp)) = self.unique_clean_scalar(info_prefix, 3, 0) else {
                continue;
            };
            let mut bytes = timestamp;
            let Some(timestamp) = varint(&mut bytes).ok().and_then(|v| i64::try_from(v).ok())
            else {
                continue;
            };
            if !bytes.is_empty() {
                continue;
            }
            let Some(key_sender) = self.optional_clean_string(key, 4) else {
                continue;
            };
            let Some(info_sender) = self.optional_clean_string(info_prefix, 5) else {
                continue;
            };
            if key_sender.as_ref().is_some_and(|v| v.trim().is_empty())
                || info_sender.as_ref().is_some_and(|v| v.trim().is_empty())
                || key_sender
                    .as_ref()
                    .zip(info_sender.as_ref())
                    .is_some_and(|(a, b)| a != b)
            {
                continue;
            }
            let sender = if remote_jid.ends_with("@g.us") {
                let Some(sender) = key_sender.or(info_sender) else {
                    continue;
                };
                sender
            } else if remote_jid.ends_with("@s.whatsapp.net") || remote_jid.ends_with("@lid") {
                if key_sender.as_deref().is_some_and(|v| v != remote_jid)
                    || info_sender.as_deref().is_some_and(|v| v != remote_jid)
                {
                    continue;
                }
                remote_jid.clone()
            } else {
                continue;
            };
            result.push(VerifiedHistorySecret {
                identity,
                conversation_id,
                remote_jid,
                message_id,
                sender,
                timestamp,
                secret,
            });
        }
        result
    }
    pub fn inconclusive(&self) -> bool {
        self.inconclusive
    }
    pub fn occurrences(&self) -> &[RawOccurrence] {
        &self.occurrences
    }
    pub fn payload(&self, index: usize) -> Option<&[u8]> {
        self.data.get(self.occurrences.get(index)?.bytes.clone())
    }

    /// Identity is unavailable for unbound, ambiguous, or packed occurrences.
    pub(crate) fn occurrence_identity(&self, index: usize) -> Option<OccurrenceIdentity> {
        let occurrence = self.occurrences.get(index)?;
        if !self.session_bound
            || occurrence.local_anomaly
            || occurrence.ancestor_anomaly
            || occurrence.packed
        {
            return None;
        }
        Some(OccurrenceIdentity {
            binding: self.compressed_digest,
            path: occurrence.path.clone(),
        })
    }

    /// Narrow received-text subset; all paths must be present in the extraction.
    /// Missing, duplicated, ambiguous or mismatching context is never inferred.
    pub(crate) fn verified_received_texts(&self) -> Vec<VerifiedHistoryText> {
        let mut result = Vec::new();
        for (index, occurrence) in self.occurrences.iter().enumerate() {
            let path = &occurrence.path;
            if path.len() != 5 || !path.iter().map(|s| s.tag).eq([2, 2, 1, 2, 1]) {
                continue;
            }
            let Some(identity) = self.occurrence_identity(index) else {
                continue;
            };
            let text = match self
                .payload(index)
                .and_then(|v| std::str::from_utf8(v).ok())
            {
                Some(v) if !v.trim().is_empty() => v,
                _ => continue,
            };
            let conversation_prefix = &path[..1];
            let info_prefix = &path[..3];
            let Some((_, conversation)) = self.unique_clean_scalar(conversation_prefix, 1, 2)
            else {
                continue;
            };
            let Ok(conversation) = std::str::from_utf8(conversation) else {
                continue;
            };
            if conversation.is_empty() {
                continue;
            }
            let Some((key_index, _)) = self.unique_clean_scalar(info_prefix, 1, 2) else {
                continue;
            };
            let key_prefix = &self.occurrences[key_index].path;
            let Some((_, remote)) = self.unique_clean_scalar(key_prefix, 1, 2) else {
                continue;
            };
            let Ok(remote) = std::str::from_utf8(remote) else {
                continue;
            };
            if remote.is_empty() || remote != conversation {
                continue;
            }
            let Some((_, message_id)) = self.unique_clean_scalar(key_prefix, 3, 2) else {
                continue;
            };
            let Ok(message_id) = std::str::from_utf8(message_id) else {
                continue;
            };
            if message_id.is_empty() {
                continue;
            }
            let Some((_, from_me)) = self.unique_clean_scalar(key_prefix, 2, 0) else {
                continue;
            };
            let mut bool_bytes = from_me;
            if varint(&mut bool_bytes).ok() != Some(0) || !bool_bytes.is_empty() {
                continue;
            }
            let Some((_, timestamp)) = self.unique_clean_scalar(info_prefix, 3, 0) else {
                continue;
            };
            let mut timestamp_bytes = timestamp;
            let Some(timestamp) = varint(&mut timestamp_bytes)
                .ok()
                .and_then(|v| i64::try_from(v).ok())
            else {
                continue;
            };
            if !timestamp_bytes.is_empty() {
                continue;
            }
            let participant = match self.optional_clean_string(key_prefix, 4) {
                Some(v) => v,
                None => continue,
            };
            let info_participant = match self.optional_clean_string(info_prefix, 5) {
                Some(v) => v,
                None => continue,
            };
            if info_participant
                .as_ref()
                .is_some_and(|s| s.trim().is_empty())
                || participant
                    .as_ref()
                    .zip(info_participant.as_ref())
                    .is_some_and(|(a, b)| a != b)
            {
                continue;
            }
            if conversation.ends_with("@g.us") && participant.as_deref().is_none_or(str::is_empty) {
                continue;
            }
            if (conversation.ends_with("@s.whatsapp.net") || conversation.ends_with("@lid"))
                && participant.as_deref().is_some_and(|value| value != remote)
            {
                continue;
            }
            if (conversation.ends_with("@s.whatsapp.net") || conversation.ends_with("@lid"))
                && info_participant
                    .as_deref()
                    .is_some_and(|value| value != remote)
            {
                continue;
            }
            result.push(VerifiedHistoryText {
                identity,
                conversation_id: conversation.to_owned(),
                remote_jid: remote.to_owned(),
                message_id: message_id.to_owned(),
                participant,
                timestamp,
                text: text.to_owned(),
            });
        }
        result
    }

    fn unique_clean_scalar<'a>(
        &'a self,
        prefix: &[OccurrenceSegment],
        tag: u32,
        wire: u8,
    ) -> Option<(usize, &'a [u8])> {
        let mut found = None;
        for (index, occurrence) in self.occurrences.iter().enumerate() {
            if occurrence.path.len() != prefix.len() + 1
                || !occurrence.path.starts_with(prefix)
                || occurrence.path.last()?.tag != tag
            {
                continue;
            }
            if found.is_some()
                || occurrence.wire_type != wire
                || occurrence.direct_anomaly
                || occurrence.ancestor_anomaly
            {
                return None;
            }
            found = Some((index, self.payload(index)?));
        }
        found
    }

    fn optional_clean_string(
        &self,
        prefix: &[OccurrenceSegment],
        tag: u32,
    ) -> Option<Option<String>> {
        let present = self
            .occurrences
            .iter()
            .filter(|occurrence| {
                occurrence.path.len() == prefix.len() + 1
                    && occurrence.path.starts_with(prefix)
                    && occurrence
                        .path
                        .last()
                        .is_some_and(|segment| segment.tag == tag)
            })
            .count();
        match present {
            0 => Some(None),
            1 => Some(Some(
                std::str::from_utf8(self.unique_clean_scalar(prefix, tag, 2)?.1)
                    .ok()?
                    .to_owned(),
            )),
            _ => None,
        }
    }

    /// Caller must only invoke after durably persisting the represented fact,
    /// or proving the corresponding structural/control rule as applicable.
    pub(crate) fn claim_after_commit(
        &self,
        index: usize,
        disposition: SemanticDisposition,
    ) -> Option<SemanticClaim> {
        let occurrence = self.occurrences.get(index)?;
        Some(SemanticClaim {
            version: 1,
            compressed_digest: self.compressed_digest,
            path: occurrence.path.clone(),
            disposition,
        })
    }

    /// Checks completeness of handler claims; does not independently prove commits.
    pub(crate) fn verify_coverage<P: SemanticPolicy>(
        &self,
        attestations: &[SemanticClaim],
        policy: &P,
    ) -> Result<(), ValidationError> {
        if !self.complete_inventory || self.inconclusive {
            return Err(ValidationError::CoverageIncomplete);
        }
        if self.occurrences.iter().any(|occurrence| occurrence.packed) {
            return Err(ValidationError::CoverageUnsupportedPacked);
        }
        let by_path: std::collections::BTreeMap<_, _> = self
            .occurrences
            .iter()
            .map(|occurrence| (&occurrence.path, occurrence))
            .collect();
        if by_path.len() != self.occurrences.len() {
            return Err(ValidationError::CoverageMismatch);
        }
        let mut seen = std::collections::BTreeSet::new();
        for attestation in attestations {
            if attestation.version != 1
                || attestation.compressed_digest != self.compressed_digest
                || !seen.insert(&attestation.path)
            {
                return Err(ValidationError::CoverageMismatch);
            }
            let occurrence = by_path
                .get(&attestation.path)
                .ok_or(ValidationError::CoverageMismatch)?;
            if occurrence.local_anomaly
                || occurrence.ancestor_anomaly
                || !policy.allows(occurrence, attestation.disposition)
            {
                return Err(ValidationError::CoverageMismatch);
            }
        }
        if seen.len() != self.occurrences.len() {
            return Err(ValidationError::CoverageIncomplete);
        }
        Ok(())
    }
}

/// Extract requested known field paths before protobuf oneof/map merge.
/// Length-delimited values omit their length prefix; other values contain
/// their exact wire bytes. Packed fields remain packed as one occurrence.
/// Unknown fields stay opaque and mark the result inconclusive. Malformed
/// input or exceeded limits discard the entire result.
pub fn extract_history_occurrences(
    compressed: &[u8],
    max_compressed_bytes: usize,
    limits: Limits,
    wanted: &[&[u32]],
    max_occurrences: usize,
) -> Result<HistoryOccurrences, ValidationError> {
    if wanted.is_empty()
        || wanted
            .iter()
            .any(|path| path.is_empty() || path.len() > limits.max_depth)
    {
        return Err(ValidationError::InvalidWire);
    }
    extract_history_occurrences_impl(
        compressed,
        max_compressed_bytes,
        limits,
        wanted,
        max_occurrences,
        None,
    )
}

/// Like diagnostic extraction, with identities bound to the source session.
/// A bound subset still cannot establish complete semantic coverage.
pub(crate) fn extract_history_occurrences_bound(
    compressed: &[u8],
    max_compressed_bytes: usize,
    limits: Limits,
    wanted: &[&[u32]],
    max_occurrences: usize,
    session: &str,
) -> Result<HistoryOccurrences, ValidationError> {
    if session.trim().is_empty() {
        return Err(ValidationError::CoverageMismatch);
    }
    if wanted.is_empty()
        || wanted
            .iter()
            .any(|path| path.is_empty() || path.len() > limits.max_depth)
    {
        return Err(ValidationError::InvalidWire);
    }
    extract_history_occurrences_impl(
        compressed,
        max_compressed_bytes,
        limits,
        wanted,
        max_occurrences,
        Some(session),
    )
}

/// Complete occurrence inventory for semantic coverage; packed values fail
/// closed at coverage verification until each element has a stable identity.
pub fn extract_all_history_occurrences(
    compressed: &[u8],
    max_compressed_bytes: usize,
    limits: Limits,
    max_occurrences: usize,
    session: &str,
) -> Result<HistoryOccurrences, ValidationError> {
    if session.trim().is_empty() {
        return Err(ValidationError::CoverageMismatch);
    }
    extract_history_occurrences_impl(
        compressed,
        max_compressed_bytes,
        limits,
        &[],
        max_occurrences,
        Some(session),
    )
}

fn extract_history_occurrences_impl(
    compressed: &[u8],
    max_compressed_bytes: usize,
    limits: Limits,
    wanted: &[&[u32]],
    max_occurrences: usize,
    session: Option<&str>,
) -> Result<HistoryOccurrences, ValidationError> {
    use sha2::{Digest, Sha256};
    let data = inflate_limited(compressed, max_compressed_bytes, limits.max_bytes)?;
    let mut output = Vec::new();
    let mut count = 0;
    let mut inconclusive = false;
    let mut nodes = vec![OccurrenceNode {
        parent: None,
        direct_anomaly: false,
    }];
    extract_message(
        cached_schema()?,
        "whatsapp.HistorySync",
        None,
        &data,
        &data,
        limits,
        0,
        &mut count,
        &mut Vec::new(),
        wanted,
        max_occurrences,
        &mut output,
        &mut inconclusive,
        &mut nodes,
        0,
    )?;
    let mut subtree: Vec<bool> = nodes.iter().map(|node| node.direct_anomaly).collect();
    for index in (1..nodes.len()).rev() {
        if let Some(parent) = nodes[index].parent {
            subtree[parent] |= subtree[index];
        }
    }
    for occurrence in &mut output {
        occurrence.local_anomaly = subtree[occurrence.node];
        occurrence.direct_anomaly = nodes[occurrence.node].direct_anomaly;
        let mut current = nodes[occurrence.node].parent;
        while let Some(parent) = current {
            occurrence.ancestor_anomaly |= nodes[parent].direct_anomaly;
            current = nodes[parent].parent;
        }
    }
    let session = session.unwrap_or("");
    let raw_digest: [u8; 32] = Sha256::digest(compressed).into();
    Ok(HistoryOccurrences {
        data,
        occurrences: output,
        inconclusive,
        complete_inventory: !session.is_empty() && wanted.is_empty(),
        session_bound: !session.is_empty(),
        compressed_digest: occurrence_binding(session, &raw_digest),
    })
}

fn occurrence_binding(session: &str, raw_digest: &[u8; 32]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"foundation-history-coverage-v1\0");
    digest.update((session.len() as u64).to_be_bytes());
    digest.update(session.as_bytes());
    digest.update(raw_digest);
    digest.finalize().into()
}

#[allow(clippy::too_many_arguments)]
fn extract_message<S: Schema>(
    schema: &S,
    message: &str,
    map: Option<u32>,
    root: &[u8],
    mut bytes: &[u8],
    limits: Limits,
    depth: usize,
    count: &mut usize,
    path: &mut Vec<OccurrenceSegment>,
    wanted: &[&[u32]],
    max_occurrences: usize,
    output: &mut Vec<RawOccurrence>,
    inconclusive: &mut bool,
    nodes: &mut Vec<OccurrenceNode>,
    node: usize,
) -> Result<(), ValidationError> {
    if depth > limits.max_depth {
        return Err(ValidationError::DepthLimit);
    }
    let mut missing = if map.is_none() {
        schema
            .required_fields(message)
            .ok_or(ValidationError::SchemaUnavailable)?
    } else {
        Vec::new()
    };
    let mut ordinals = std::collections::BTreeMap::<u32, u32>::new();
    let mut oneofs = std::collections::BTreeSet::<u16>::new();
    while !bytes.is_empty() {
        *count = count.checked_add(1).ok_or(ValidationError::FieldLimit)?;
        if *count > limits.max_fields {
            return Err(ValidationError::FieldLimit);
        }
        let tag = varint(&mut bytes)?;
        let number = tag >> 3;
        if number == 0 || number > 0x1fff_ffff {
            return Err(ValidationError::InvalidWire);
        }
        let number = number as u32;
        let ordinal = ordinals.entry(number).or_default();
        *ordinal = ordinal.checked_add(1).ok_or(ValidationError::FieldLimit)?;
        path.push(OccurrenceSegment {
            tag: number,
            ordinal: *ordinal,
        });
        let field = match map {
            Some(parent) => schema.map_field(message, parent, number),
            None => schema.field(message, number),
        };
        if let Some(field) = field {
            // Protobuf map decoding can discard earlier entries sharing a key.
            if matches!(field.kind, WireKind::Map(_, _)) {
                nodes[node].direct_anomaly = true;
                *inconclusive = true;
            }
            if !field.repeated && *ordinal > 1 {
                nodes[node].direct_anomaly = true;
                *inconclusive = true;
            }
            if let Some(oneof) = map
                .is_none()
                .then(|| schema.oneof_index(message, number))
                .flatten()
            {
                if !oneofs.insert(oneof) {
                    nodes[node].direct_anomaly = true;
                    *inconclusive = true;
                }
            }
            missing.retain(|required| *required != number);
            let value_before = bytes;
            let composite = matches!(field.kind, WireKind::Message(_) | WireKind::Map(_, _));
            match (field.kind, tag & 7) {
                (WireKind::Enum(name), 0) => {
                    let v = varint(&mut bytes)?;
                    match enum_value(schema, name, v) {
                        Ok(()) => {}
                        Err(ValidationError::UnknownEnum) => {
                            *inconclusive = true;
                            nodes[node].direct_anomaly = true;
                        }
                        Err(e) => return Err(e),
                    }
                }
                (WireKind::Enum(name), 2) if field.repeated => {
                    let mut p = length_delimited(&mut bytes)?;
                    while !p.is_empty() {
                        *count = count.checked_add(1).ok_or(ValidationError::FieldLimit)?;
                        if *count > limits.max_fields {
                            return Err(ValidationError::FieldLimit);
                        }
                        let v = varint(&mut p)?;
                        match enum_value(schema, name, v) {
                            Ok(()) => {}
                            Err(ValidationError::UnknownEnum) => {
                                *inconclusive = true;
                                nodes[node].direct_anomaly = true;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
                (WireKind::Message(nested), 2) | (WireKind::Map(nested, _), 2) => {
                    let payload = length_delimited(&mut bytes)?;
                    let child = nodes.len();
                    nodes.push(OccurrenceNode {
                        parent: Some(node),
                        direct_anomaly: false,
                    });
                    if wanted.is_empty()
                        || wanted.iter().any(|w| {
                            w.len() == path.len()
                                && w.iter()
                                    .zip(path.iter())
                                    .all(|(tag, segment)| *tag == segment.tag)
                        })
                    {
                        if output.len() >= max_occurrences {
                            return Err(ValidationError::OccurrenceLimit);
                        }
                        let start = (payload.as_ptr() as usize)
                            .checked_sub(root.as_ptr() as usize)
                            .ok_or(ValidationError::InvalidWire)?;
                        let end = start
                            .checked_add(payload.len())
                            .ok_or(ValidationError::InvalidWire)?;
                        if end > root.len() {
                            return Err(ValidationError::InvalidWire);
                        }
                        output.push(RawOccurrence {
                            path: path.clone(),
                            bytes: start..end,
                            wire_type: 2,
                            node: child,
                            local_anomaly: false,
                            direct_anomaly: false,
                            ancestor_anomaly: false,
                            packed: false,
                        });
                    }
                    match field.kind {
                        WireKind::Message(_) => extract_message(
                            schema,
                            nested,
                            None,
                            root,
                            payload,
                            limits,
                            depth + 1,
                            count,
                            path,
                            wanted,
                            max_occurrences,
                            output,
                            inconclusive,
                            nodes,
                            child,
                        )?,
                        WireKind::Map(_, n) => extract_message(
                            schema,
                            nested,
                            Some(n),
                            root,
                            payload,
                            limits,
                            depth + 1,
                            count,
                            path,
                            wanted,
                            max_occurrences,
                            output,
                            inconclusive,
                            nodes,
                            child,
                        )?,
                        _ => unreachable!(),
                    }
                }
                (WireKind::Varint, 0) => {
                    varint(&mut bytes)?;
                }
                (WireKind::Varint, 2) if field.repeated => {
                    let mut p = length_delimited(&mut bytes)?;
                    while !p.is_empty() {
                        add_field_work(count, 1, limits.max_fields)?;
                        varint(&mut p)?;
                    }
                }
                (WireKind::Fixed64, 1) => {
                    consume(&mut bytes, 8)?;
                }
                (WireKind::Fixed32, 5) => {
                    consume(&mut bytes, 4)?;
                }
                (WireKind::Fixed32 | WireKind::Fixed64, 2) if field.repeated => {
                    let p = length_delimited(&mut bytes)?;
                    let w = if field.kind == WireKind::Fixed32 {
                        4
                    } else {
                        8
                    };
                    if p.len() % w != 0 {
                        return Err(ValidationError::InvalidWire);
                    }
                    add_field_work(count, p.len() / w, limits.max_fields)?;
                }
                (WireKind::String, 2) => {
                    std::str::from_utf8(length_delimited(&mut bytes)?)
                        .map_err(|_| ValidationError::InvalidWire)?;
                }
                (WireKind::Bytes, 2) => {
                    length_delimited(&mut bytes)?;
                }
                (WireKind::Group, _) => return Err(ValidationError::UnsupportedGroup),
                _ => return Err(ValidationError::InvalidWire),
            }
            if !composite
                && (wanted.is_empty()
                    || wanted.iter().any(|w| {
                        w.len() == path.len()
                            && w.iter()
                                .zip(path.iter())
                                .all(|(tag, segment)| *tag == segment.tag)
                    }))
            {
                if output.len() >= max_occurrences {
                    return Err(ValidationError::OccurrenceLimit);
                }
                let payload = if tag & 7 == 2 {
                    let mut encoded = value_before;
                    length_delimited(&mut encoded)?
                } else {
                    &value_before[..value_before.len() - bytes.len()]
                };
                let start = (payload.as_ptr() as usize)
                    .checked_sub(root.as_ptr() as usize)
                    .ok_or(ValidationError::InvalidWire)?;
                let end = start
                    .checked_add(payload.len())
                    .ok_or(ValidationError::InvalidWire)?;
                if end > root.len() {
                    return Err(ValidationError::InvalidWire);
                }
                output.push(RawOccurrence {
                    path: path.clone(),
                    bytes: start..end,
                    wire_type: (tag & 7) as u8,
                    node,
                    local_anomaly: false,
                    direct_anomaly: false,
                    ancestor_anomaly: false,
                    packed: field.repeated
                        && tag & 7 == 2
                        && matches!(
                            field.kind,
                            WireKind::Varint
                                | WireKind::Enum(_)
                                | WireKind::Fixed32
                                | WireKind::Fixed64
                        ),
                });
            }
        } else {
            *inconclusive = true;
            nodes[node].direct_anomaly = true;
            match tag & 7 {
                0 => {
                    varint(&mut bytes)?;
                }
                1 => {
                    consume(&mut bytes, 8)?;
                }
                2 => {
                    length_delimited(&mut bytes)?;
                }
                5 => {
                    consume(&mut bytes, 4)?;
                }
                3 | 4 => return Err(ValidationError::UnsupportedGroup),
                _ => return Err(ValidationError::InvalidWire),
            }
        }
        path.pop();
    }
    if !missing.is_empty() {
        *inconclusive = true;
        nodes[node].direct_anomaly = true;
    }
    Ok(())
}

/// Local diagnostic aggregation only. No payload, scalar values or identifiers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct InventoryBucket {
    pub path: Vec<u32>,
    pub enum_value: Option<i32>,
    pub known: bool,
}

#[derive(Default)]
pub struct Inventory {
    buckets: std::collections::BTreeMap<InventoryBucket, u64>,
}

/// Bounded diagnostic summary containing only protobuf field numbers and counts.
pub fn summarize_unknown_history_fields(
    compressed: &[u8],
    max_compressed_bytes: usize,
    limits: Limits,
    max_buckets: usize,
    max_reported: usize,
) -> Result<(Vec<(Vec<u32>, &'static str, u64)>, usize), ValidationError> {
    let mut inventory = Inventory::default();
    inventory.add_history_sync_zlib(compressed, max_compressed_bytes, limits, max_buckets)?;
    let mut report = std::collections::BTreeMap::<(Vec<u32>, &'static str), u64>::new();
    for (bucket, count) in inventory.buckets() {
        if !bucket.known {
            let kind = if bucket.enum_value.is_some() {
                "unknown_enum"
            } else {
                "unknown_field"
            };
            let entry = report.entry((bucket.path.clone(), kind)).or_default();
            *entry = entry
                .checked_add(*count)
                .ok_or(ValidationError::FieldLimit)?;
        }
    }
    let omitted = report.len().saturating_sub(max_reported);
    Ok((
        report
            .into_iter()
            .take(max_reported)
            .map(|((path, kind), count)| (path, kind, count))
            .collect(),
        omitted,
    ))
}

impl Inventory {
    pub fn buckets(&self) -> &std::collections::BTreeMap<InventoryBucket, u64> {
        &self.buckets
    }

    /// Merge only after the entire block is valid and all bucket limits pass.
    pub fn add_history_sync_zlib(
        &mut self,
        compressed: &[u8],
        max_compressed_bytes: usize,
        limits: Limits,
        max_buckets: usize,
    ) -> Result<(), ValidationError> {
        let data = inflate_limited(compressed, max_compressed_bytes, limits.max_bytes)?;
        let mut delta = Inventory::default();
        let mut count = 0;
        inventory_message(
            cached_schema()?,
            "whatsapp.HistorySync",
            None,
            &data,
            limits,
            0,
            &mut count,
            &mut Vec::new(),
            &mut delta,
            max_buckets,
        )?;
        let additional = delta
            .buckets
            .keys()
            .filter(|k| !self.buckets.contains_key(*k))
            .count();
        if self
            .buckets
            .len()
            .checked_add(additional)
            .is_none_or(|v| v > max_buckets)
        {
            return Err(ValidationError::BucketLimit);
        }
        for (key, value) in &delta.buckets {
            if self
                .buckets
                .get(key)
                .copied()
                .unwrap_or(0)
                .checked_add(*value)
                .is_none()
            {
                return Err(ValidationError::FieldLimit);
            }
        }
        for (key, value) in delta.buckets {
            *self.buckets.entry(key).or_default() += value;
        }
        Ok(())
    }

    fn add(
        &mut self,
        path: &[u32],
        enum_value: Option<i32>,
        known: bool,
        max_buckets: usize,
    ) -> Result<(), ValidationError> {
        let key = InventoryBucket {
            path: path.to_vec(),
            enum_value,
            known,
        };
        if !self.buckets.contains_key(&key) && self.buckets.len() >= max_buckets {
            return Err(ValidationError::BucketLimit);
        }
        let count = self.buckets.entry(key).or_default();
        *count = count.checked_add(1).ok_or(ValidationError::FieldLimit)?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn inventory_message<S: Schema>(
    schema: &S,
    message: &str,
    map: Option<u32>,
    mut bytes: &[u8],
    limits: Limits,
    depth: usize,
    count: &mut usize,
    path: &mut Vec<u32>,
    output: &mut Inventory,
    max_buckets: usize,
) -> Result<(), ValidationError> {
    if depth > limits.max_depth {
        return Err(ValidationError::DepthLimit);
    }
    while !bytes.is_empty() {
        *count = count.checked_add(1).ok_or(ValidationError::FieldLimit)?;
        if *count > limits.max_fields {
            return Err(ValidationError::FieldLimit);
        }
        let tag = varint(&mut bytes)?;
        let number = tag >> 3;
        if number == 0 || number > 0x1fff_ffff {
            return Err(ValidationError::InvalidWire);
        }
        let number = number as u32;
        let wire = tag & 7;
        path.push(number);
        let field = match map {
            Some(parent) => schema.map_field(message, parent, number),
            None => schema.field(message, number),
        };
        output.add(path, None, field.is_some(), max_buckets)?;
        if let Some(field) = field {
            match (field.kind, wire) {
                (WireKind::Enum(name), 0) => {
                    inventory_enum(schema, name, varint(&mut bytes)?, path, output, max_buckets)?
                }
                (WireKind::Enum(name), 2) if field.repeated => {
                    let mut values = length_delimited(&mut bytes)?;
                    while !values.is_empty() {
                        *count = count.checked_add(1).ok_or(ValidationError::FieldLimit)?;
                        if *count > limits.max_fields {
                            return Err(ValidationError::FieldLimit);
                        }
                        inventory_enum(
                            schema,
                            name,
                            varint(&mut values)?,
                            path,
                            output,
                            max_buckets,
                        )?;
                    }
                }
                (WireKind::Message(nested), 2) => inventory_message(
                    schema,
                    nested,
                    None,
                    length_delimited(&mut bytes)?,
                    limits,
                    depth + 1,
                    count,
                    path,
                    output,
                    max_buckets,
                )?,
                (WireKind::Map(parent, number), 2) => inventory_message(
                    schema,
                    parent,
                    Some(number),
                    length_delimited(&mut bytes)?,
                    limits,
                    depth + 1,
                    count,
                    path,
                    output,
                    max_buckets,
                )?,
                (WireKind::Varint, 0) => {
                    varint(&mut bytes)?;
                }
                (WireKind::Varint, 2) if field.repeated => {
                    let mut p = length_delimited(&mut bytes)?;
                    while !p.is_empty() {
                        add_field_work(count, 1, limits.max_fields)?;
                        varint(&mut p)?;
                    }
                }
                (WireKind::Fixed64, 1) => {
                    consume(&mut bytes, 8)?;
                }
                (WireKind::Fixed32, 5) => {
                    consume(&mut bytes, 4)?;
                }
                (WireKind::Fixed32 | WireKind::Fixed64, 2) if field.repeated => {
                    let p = length_delimited(&mut bytes)?;
                    let width = if field.kind == WireKind::Fixed32 {
                        4
                    } else {
                        8
                    };
                    if p.len() % width != 0 {
                        return Err(ValidationError::InvalidWire);
                    }
                    add_field_work(count, p.len() / width, limits.max_fields)?;
                }
                (WireKind::String, 2) => {
                    std::str::from_utf8(length_delimited(&mut bytes)?)
                        .map_err(|_| ValidationError::InvalidWire)?;
                }
                (WireKind::Bytes, 2) => {
                    length_delimited(&mut bytes)?;
                }
                (WireKind::Group, _) => return Err(ValidationError::UnsupportedGroup),
                _ => return Err(ValidationError::InvalidWire),
            }
        } else {
            match wire {
                0 => {
                    varint(&mut bytes)?;
                }
                1 => {
                    consume(&mut bytes, 8)?;
                }
                2 => {
                    length_delimited(&mut bytes)?;
                }
                5 => {
                    consume(&mut bytes, 4)?;
                }
                3 | 4 => return Err(ValidationError::UnsupportedGroup),
                _ => return Err(ValidationError::InvalidWire),
            }
        }
        path.pop();
    }
    Ok(())
}

fn inventory_enum<S: Schema>(
    schema: &S,
    name: &str,
    value: u64,
    path: &[u32],
    output: &mut Inventory,
    max_buckets: usize,
) -> Result<(), ValidationError> {
    if value > i32::MAX as u64 && value < (i32::MIN as i64 as u64) {
        return Err(ValidationError::InvalidWire);
    }
    let value = value as u32 as i32;
    output.add(
        path,
        Some(value),
        schema.enum_contains(name, value),
        max_buckets,
    )
}

pub fn validate<S: Schema>(
    schema: &S,
    root: &str,
    bytes: &[u8],
    limits: Limits,
) -> Result<(), ValidationError> {
    if bytes.len() > limits.max_bytes {
        return Err(ValidationError::SizeLimit);
    }
    let mut fields = 0;
    validate_message(schema, root, bytes, limits, 0, &mut fields, false)
}

fn validate_message<S: Schema>(
    schema: &S,
    message: &str,
    bytes: &[u8],
    limits: Limits,
    depth: usize,
    fields: &mut usize,
    reject_secret: bool,
) -> Result<(), ValidationError> {
    validate_fields(
        schema,
        message,
        None,
        bytes,
        limits,
        depth,
        fields,
        reject_secret,
    )
}

fn validate_fields<S: Schema>(
    schema: &S,
    message: &str,
    map: Option<u32>,
    mut bytes: &[u8],
    limits: Limits,
    depth: usize,
    fields: &mut usize,
    reject_secret: bool,
) -> Result<(), ValidationError> {
    if depth > limits.max_depth {
        return Err(ValidationError::DepthLimit);
    }
    let mut missing_required = if map.is_none() {
        schema
            .required_fields(message)
            .ok_or(ValidationError::SchemaUnavailable)?
    } else {
        Vec::new()
    };
    while !bytes.is_empty() {
        *fields = fields.checked_add(1).ok_or(ValidationError::FieldLimit)?;
        if *fields > limits.max_fields {
            return Err(ValidationError::FieldLimit);
        }
        let tag = varint(&mut bytes)?;
        let number = tag >> 3;
        if number == 0 || number > 0x1fff_ffff {
            return Err(ValidationError::InvalidWire);
        }
        let wire = tag & 7;
        if reject_secret
            && map.is_none()
            && schema
                .is_message_secret_field(message, number as u32)
                .ok_or(ValidationError::SchemaUnavailable)?
        {
            return Err(ValidationError::SecretField);
        }
        let field = match map {
            Some(parent) => schema.map_field(message, parent, number as u32),
            None => schema.field(message, number as u32),
        }
        .ok_or(ValidationError::UnknownField)?;
        if reject_secret && field.kind == WireKind::Bytes {
            return Err(ValidationError::SecretField);
        }
        missing_required.retain(|required| *required != number as u32);
        if wire == 2 && field.repeated {
            match field.kind {
                WireKind::Varint => {
                    let mut packed = length_delimited(&mut bytes)?;
                    while !packed.is_empty() {
                        add_field_work(fields, 1, limits.max_fields)?;
                        varint(&mut packed)?;
                    }
                    continue;
                }
                WireKind::Enum(name) => {
                    let mut packed = length_delimited(&mut bytes)?;
                    while !packed.is_empty() {
                        add_field_work(fields, 1, limits.max_fields)?;
                        enum_value(schema, name, varint(&mut packed)?)?;
                    }
                    continue;
                }
                WireKind::Fixed32 | WireKind::Fixed64 => {
                    let packed = length_delimited(&mut bytes)?;
                    let width = if field.kind == WireKind::Fixed32 {
                        4
                    } else {
                        8
                    };
                    if packed.len() % width != 0 {
                        return Err(ValidationError::InvalidWire);
                    }
                    add_field_work(fields, packed.len() / width, limits.max_fields)?;
                    continue;
                }
                _ => {}
            }
        }
        match (field.kind, wire) {
            (WireKind::Varint, 0) => {
                varint(&mut bytes)?;
            }
            (WireKind::Enum(name), 0) => {
                enum_value(schema, name, varint(&mut bytes)?)?;
            }
            (WireKind::Fixed64, 1) => {
                consume(&mut bytes, 8)?;
            }
            (WireKind::Bytes, 2) => {
                length_delimited(&mut bytes)?;
            }
            (WireKind::String, 2) => {
                std::str::from_utf8(length_delimited(&mut bytes)?)
                    .map_err(|_| ValidationError::InvalidWire)?;
            }
            (WireKind::Message(nested), 2) => {
                let payload = length_delimited(&mut bytes)?;
                validate_message(
                    schema,
                    nested,
                    payload,
                    limits,
                    depth + 1,
                    fields,
                    reject_secret,
                )?;
            }
            (WireKind::Map(parent, number), 2) => {
                let payload = length_delimited(&mut bytes)?;
                validate_fields(
                    schema,
                    parent,
                    Some(number),
                    payload,
                    limits,
                    depth + 1,
                    fields,
                    reject_secret,
                )?;
            }
            (WireKind::Fixed32, 5) => {
                consume(&mut bytes, 4)?;
            }
            (WireKind::Group, _) => return Err(ValidationError::UnsupportedGroup),
            _ => return Err(ValidationError::InvalidWire),
        }
    }
    if !missing_required.is_empty() {
        return Err(ValidationError::MissingRequired);
    }
    Ok(())
}

/// Adapter backed by the exact descriptor exported by the linked waproto crate.
pub struct WaprotoSchema(buffa_descriptor::DescriptorPool);

impl WaprotoSchema {
    pub fn new() -> Result<Self, buffa_descriptor::PoolError> {
        buffa_descriptor::DescriptorPool::decode(include_bytes!("../resources/generated/waproto-0.8.0.desc")).map(Self)
    }
}

impl Schema for WaprotoSchema {
    fn is_message_secret_field(&self, message: &str, number: u32) -> Option<bool> {
        let name = self.0.message_by_name(message)?.field(number)?.name();
        Some(name.replace('_', "").eq_ignore_ascii_case("messageSecret"))
    }
    fn oneof_index(&self, message: &str, number: u32) -> Option<u16> {
        self.0
            .message_by_name(message)?
            .field(number)?
            .oneof_index()
    }
    fn required_fields(&self, message: &str) -> Option<Vec<u32>> {
        use buffa::editions::FieldPresence;
        Some(
            self.0
                .message_by_name(message)?
                .fields()
                .iter()
                .filter(|field| field.presence() == FieldPresence::LegacyRequired)
                .map(|field| field.number())
                .collect(),
        )
    }
    fn field<'a>(&'a self, message: &str, number: u32) -> Option<Field<'a>> {
        use buffa_descriptor::FieldKind;
        let field = self.0.message_by_name(message)?.field(number)?;
        if field.is_delimited() {
            return Some(Field {
                kind: WireKind::Group,
                repeated: false,
            });
        }
        let (kind, repeated) = match field.kind() {
            FieldKind::Singular(kind) => (kind, false),
            FieldKind::List(kind) => (kind, true),
            FieldKind::Map { .. } => {
                return Some(Field {
                    kind: WireKind::Map(self.0.message_by_name(message)?.full_name(), number),
                    repeated: true,
                })
            }
        };
        Some(Field {
            kind: self.value_kind(kind),
            repeated,
        })
    }

    fn map_field<'a>(&'a self, message: &str, number: u32, entry_field: u32) -> Option<Field<'a>> {
        use buffa_descriptor::{FieldKind, SingularKind};
        let field = self.0.message_by_name(message)?.field(number)?;
        let FieldKind::Map { key, value } = field.kind() else {
            return None;
        };
        let kind = match entry_field {
            1 => SingularKind::Scalar(key),
            2 => value,
            _ => return None,
        };
        Some(Field {
            kind: self.value_kind(kind),
            repeated: false,
        })
    }

    fn enum_contains(&self, name: &str, value: i32) -> bool {
        self.0
            .enum_by_name(name)
            .is_some_and(|enumeration| enumeration.value(value).is_some())
    }
}

impl WaprotoSchema {
    fn value_kind(&self, kind: buffa_descriptor::SingularKind) -> WireKind<'_> {
        use buffa_descriptor::{ScalarType, SingularKind};
        match kind {
            SingularKind::Message(index) => WireKind::Message(self.0.message(index).full_name()),
            SingularKind::Enum(index) => WireKind::Enum(self.0.enumeration(index).full_name()),
            SingularKind::Scalar(ScalarType::String) => WireKind::String,
            SingularKind::Scalar(ScalarType::Bytes) => WireKind::Bytes,
            SingularKind::Scalar(
                ScalarType::Double | ScalarType::Fixed64 | ScalarType::Sfixed64,
            ) => WireKind::Fixed64,
            SingularKind::Scalar(
                ScalarType::Float | ScalarType::Fixed32 | ScalarType::Sfixed32,
            ) => WireKind::Fixed32,
            SingularKind::Scalar(_) => WireKind::Varint,
        }
    }
}

fn enum_value<S: Schema>(schema: &S, name: &str, value: u64) -> Result<(), ValidationError> {
    if value > i32::MAX as u64 && value < (i32::MIN as i64 as u64) {
        return Err(ValidationError::InvalidWire);
    }
    let value = value as u32 as i32;
    if schema.enum_contains(name, value) {
        Ok(())
    } else {
        Err(ValidationError::UnknownEnum)
    }
}

fn add_field_work(
    count: &mut usize,
    additional: usize,
    limit: usize,
) -> Result<(), ValidationError> {
    *count = count
        .checked_add(additional)
        .ok_or(ValidationError::FieldLimit)?;
    if *count > limit {
        return Err(ValidationError::FieldLimit);
    }
    Ok(())
}

fn varint(bytes: &mut &[u8]) -> Result<u64, ValidationError> {
    let mut value = 0u64;
    for index in 0..10 {
        let (&byte, rest) = bytes.split_first().ok_or(ValidationError::InvalidWire)?;
        *bytes = rest;
        if index == 9 && byte > 1 {
            return Err(ValidationError::InvalidWire);
        }
        value |= u64::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(ValidationError::InvalidWire)
}

fn consume<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], ValidationError> {
    if len > bytes.len() {
        return Err(ValidationError::InvalidWire);
    }
    let (head, tail) = bytes.split_at(len);
    *bytes = tail;
    Ok(head)
}

fn length_delimited<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], ValidationError> {
    let len = usize::try_from(varint(bytes)?).map_err(|_| ValidationError::InvalidWire)?;
    consume(bytes, len)
}

#[cfg(test)]
mod tests {
    #[test]
    fn message_payload_rejects_unknown_field_even_alongside_text() {
        let limits = super::Limits {
            max_bytes: 1024,
            max_depth: 8,
            max_fields: 32,
        };
        assert_eq!(
            super::validate_message_payload(&[0x0a, 0x01, b'a'], limits),
            Ok(())
        );
        assert_eq!(
            super::validate_message_payload(&[0x0a, 0x01, b'a', 0xb8, 0x3e, 0x01], limits),
            Err(super::ValidationError::UnknownField)
        );
    }
    use super::*;
    struct TestSchema;
    impl Schema for TestSchema {
        fn field<'a>(&'a self, message: &str, number: u32) -> Option<Field<'a>> {
            let (kind, repeated) = match (message, number) {
                ("Root", 1) => (WireKind::Message("Nested"), true),
                ("Root", 2) => (WireKind::Enum("E"), true),
                ("Root", 3) => (WireKind::Fixed32, true),
                ("Root", 4) => (WireKind::Map("Root", 4), true),
                ("Nested", 1) => (WireKind::Varint, false),
                ("Nested", 2) => (WireKind::Message("Nested"), false),
                _ => return None,
            };
            Some(Field { kind, repeated })
        }
        fn enum_contains(&self, _: &str, value: i32) -> bool {
            value == 0 || value == 1
        }
        fn map_field<'a>(
            &'a self,
            message: &str,
            number: u32,
            entry_field: u32,
        ) -> Option<Field<'a>> {
            match (message, number, entry_field) {
                ("Root", 4, 1) => Some(Field {
                    kind: WireKind::Varint,
                    repeated: false,
                }),
                ("Root", 4, 2) => Some(Field {
                    kind: WireKind::Message("Nested"),
                    repeated: false,
                }),
                _ => None,
            }
        }
    }
    fn run(bytes: &[u8]) -> Result<(), ValidationError> {
        validate(
            &TestSchema,
            "Root",
            bytes,
            Limits {
                max_bytes: 1024,
                max_depth: 3,
                max_fields: 20,
            },
        )
    }
    #[test]
    fn rejects_unknown_occurrence_even_if_followed_by_known() {
        assert_eq!(
            run(&[10, 2, 24, 1, 10, 2, 8, 1]),
            Err(ValidationError::UnknownField)
        );
    }
    #[test]
    fn checks_packed_and_unpacked_enums() {
        assert!(run(&[16, 1, 18, 2, 0, 1]).is_ok());
        assert_eq!(run(&[18, 2, 0, 2]), Err(ValidationError::UnknownEnum));
        assert_eq!(
            run(&[16, 0x81, 0x80, 0x80, 0x80, 0x10]),
            Err(ValidationError::InvalidWire)
        );
        assert_eq!(
            validate(
                &TestSchema,
                "Root",
                &[18, 2, 0, 1],
                Limits {
                    max_bytes: 1024,
                    max_depth: 3,
                    max_fields: 2
                }
            ),
            Err(ValidationError::FieldLimit)
        );
    }
    #[test]
    fn rejects_malformed_values_and_wrong_wire() {
        assert_eq!(run(&[10, 5, 8]), Err(ValidationError::InvalidWire));
        assert_eq!(run(&[26, 3, 0, 0, 0]), Err(ValidationError::InvalidWire));
        assert_eq!(run(&[13, 0, 0, 0, 0]), Err(ValidationError::InvalidWire));
    }
    #[test]
    fn checks_each_duplicate_map_entry_before_merging() {
        assert_eq!(
            run(&[34, 6, 8, 1, 18, 2, 24, 1, 34, 6, 8, 1, 18, 2, 8, 1]),
            Err(ValidationError::UnknownField)
        );
        assert_eq!(run(&[34, 6, 8, 1, 18, 2, 8, 1]), Ok(()));
    }

    #[test]
    fn occurrence_map_is_inconclusive_even_for_single_entry() {
        let data = [34, 4, 8, 1, 18, 0];
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 4,
            max_fields: 20,
        };
        let mut nodes = vec![OccurrenceNode {
            parent: None,
            direct_anomaly: false,
        }];
        let mut count = 0;
        let mut output = Vec::new();
        let mut inconclusive = false;
        extract_message(
            &TestSchema,
            "Root",
            None,
            &data,
            &data,
            limits,
            0,
            &mut count,
            &mut Vec::new(),
            &[&[4]],
            4,
            &mut output,
            &mut inconclusive,
            &mut nodes,
            0,
        )
        .unwrap();
        assert!(inconclusive);
        assert!(nodes[0].direct_anomaly);
        assert_eq!(output.len(), 1);
    }
    #[test]
    fn enforces_depth_and_size() {
        let data = [10, 8, 18, 6, 18, 4, 18, 2, 8, 1];
        assert_eq!(
            validate(
                &TestSchema,
                "Root",
                &data,
                Limits {
                    max_bytes: 1024,
                    max_depth: 2,
                    max_fields: 20
                }
            ),
            Err(ValidationError::DepthLimit)
        );
        assert_eq!(
            validate(
                &TestSchema,
                "Root",
                &data,
                Limits {
                    max_bytes: 2,
                    max_depth: 3,
                    max_fields: 20
                }
            ),
            Err(ValidationError::SizeLimit)
        );
    }
    #[test]
    fn exact_descriptor_rejects_unknown_root_fields_and_enums() {
        let schema = WaprotoSchema::new().expect("linked descriptor");
        assert!(schema
            .field("whatsapp.SessionStructure.Chain.MessageKey", 100)
            .is_some());
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        assert_eq!(
            validate(&schema, "whatsapp.HistorySync", &[8, 2], limits),
            Ok(())
        );
        assert_eq!(
            validate(&schema, "whatsapp.HistorySync", &[8, 7], limits),
            Err(ValidationError::UnknownEnum)
        );
        assert_eq!(
            validate(
                &schema,
                "whatsapp.HistorySync",
                &[8, 2, 0xa0, 0x06, 1],
                limits
            ),
            Err(ValidationError::UnknownField)
        );
    }

    #[test]
    fn verified_secret_requires_unambiguous_received_context() {
        use std::io::Write;
        fn field(tag: u8, data: &[u8]) -> Vec<u8> {
            let mut out = vec![tag, data.len() as u8];
            out.extend_from_slice(data);
            out
        }
        fn block(
            chat: &str,
            key_sender: Option<&str>,
            info_sender: Option<&str>,
            from_me: u8,
            len: usize,
        ) -> Vec<u8> {
            let mut key = field(10, chat.as_bytes());
            key.extend([16, from_me]);
            key.extend(field(26, b"id"));
            if let Some(sender) = key_sender {
                key.extend(field(34, sender.as_bytes()));
            }
            let secret = field(26, &vec![7; len]);
            let mut msg = field(10, b"hello");
            msg.extend([0x9a, 0x02, secret.len() as u8]);
            msg.extend(secret);
            let mut web = field(10, &key);
            web.extend(field(18, &msg));
            web.extend([24, 1]);
            if let Some(sender) = info_sender {
                web.extend(field(42, sender.as_bytes()));
            }
            let mut chat_payload = field(10, chat.as_bytes());
            chat_payload.extend(field(18, &field(10, &web)));
            let mut history = vec![8, 6];
            history.extend(field(18, &chat_payload));
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(&history).unwrap();
            z.finish().unwrap()
        }
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let extract = |raw: &[u8]| {
            extract_history_occurrences_bound(
                raw,
                1024,
                limits,
                HISTORY_SECRET_WANTED,
                100,
                "session",
            )
            .unwrap()
            .verified_received_secrets()
        };
        let a = extract(&block("123@s.whatsapp.net", None, None, 0, 32));
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].sender(), "123@s.whatsapp.net");
        assert_eq!(a[0].secret().len(), 32);
        assert_eq!(
            extract(&block("group@g.us", None, Some("member@lid"), 0, 32)).len(),
            1
        );
        assert!(extract(&block("group@g.us", Some("a@lid"), Some("b@lid"), 0, 32)).is_empty());
        assert!(extract(&block("group@g.us", None, None, 0, 32)).is_empty());
        assert!(extract(&block("123@s.whatsapp.net", None, None, 1, 32)).is_empty());
        assert!(extract(&block("13135551234@s.whatsapp.net", None, None, 0, 32)).is_empty());
        assert!(extract(&block("123@s.whatsapp.net", None, None, 0, 31)).is_empty());
        assert!(extract(&block(
            "123@s.whatsapp.net",
            Some("456@s.whatsapp.net"),
            None,
            0,
            32
        ))
        .is_empty());
        assert!(extract(&block(
            "123@s.whatsapp.net",
            None,
            Some("456@s.whatsapp.net"),
            0,
            32
        ))
        .is_empty());
        assert_eq!(
            extract(&block(
                "123@s.whatsapp.net",
                Some("123@s.whatsapp.net"),
                None,
                0,
                32
            ))
            .len(),
            1
        );
        let secret = [7u8; 32];
        let mut valid = field(10, b"hello");
        let context = field(26, &secret);
        valid.extend([0x9a, 0x02, context.len() as u8]);
        valid.extend(context);
        assert!(plain_text_secret_only(&valid, &secret));
        for other in [
            field(26, b"media"),
            field(0x52, b"bot"),
            field(10, b"duplicate"),
            field(0xfa, b"unknown"),
        ] {
            let mut mixed = valid.clone();
            mixed.extend(other);
            assert!(!plain_text_secret_only(&mixed, &secret));
        }
    }

    #[test]
    fn extended_text_legacy_tag_four_remains_unknown() {
        let schema = WaprotoSchema::new().expect("linked descriptor");
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        assert!(schema
            .field("whatsapp.Message.ExtendedTextMessage", 4)
            .is_none());
        assert_eq!(
            validate(
                &schema,
                "whatsapp.Message.ExtendedTextMessage",
                &[0x22, 0],
                limits
            ),
            Err(ValidationError::UnknownField)
        );
    }

    #[test]
    fn audio_sticker_schema_validates_audio_and_rejects_unknown_nested_fields() {
        let schema = WaprotoSchema::new().expect("linked descriptor");
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        assert!(schema.field("whatsapp.Message", 134).is_some());
        assert!(schema
            .oneof_index("whatsapp.Message.StickerMessage", 26)
            .is_some());
        // Message.audioStickerMessage.message.stickerMessage.audioMessage.url
        let valid = [
            0xb2, 0x08, 10, 0x0a, 8, 0xd2, 0x01, 5, 0xd2, 0x01, 2, 0x0a, 0,
        ];
        assert_eq!(
            validate(&schema, "whatsapp.Message", &valid, limits),
            Ok(())
        );
        let unknown_audio = [
            0xb2, 0x08, 11, 0x0a, 9, 0xd2, 0x01, 6, 0xd2, 0x01, 3, 0xa0, 0x06, 1,
        ];
        assert_eq!(
            validate(&schema, "whatsapp.Message", &unknown_audio, limits),
            Err(ValidationError::UnknownField)
        );
        let wrong_audio_wire = [0xb2, 0x08, 8, 0x0a, 6, 0xd2, 0x01, 3, 0xd0, 0x01, 0];
        assert!(validate(&schema, "whatsapp.Message", &wrong_audio_wire, limits).is_err());
    }

    #[test]
    fn audio_sticker_schema_does_not_prove_semantic_persistence() {
        use std::io::Write;
        struct Allow;
        impl SemanticPolicy for Allow {
            fn allows(&self, _: &RawOccurrence, _: SemanticDisposition) -> bool {
                true
            }
        }
        fn field(tag: u8, payload: &[u8]) -> Vec<u8> {
            let mut bytes = vec![tag, payload.len() as u8];
            bytes.extend_from_slice(payload);
            bytes
        }
        let audio_sticker = [
            0xb2, 0x08, 10, 0x0a, 8, 0xd2, 0x01, 5, 0xd2, 0x01, 2, 0x0a, 0,
        ];
        let mut web = field(0x0a, &[]);
        web.extend(field(0x12, &audio_sticker));
        let mut chat = field(0x0a, b"test");
        chat.extend(field(0x12, &field(0x0a, &web)));
        let mut history = vec![0x08, 6];
        history.extend(field(0x12, &chat));
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&history).unwrap();
        let block = encoder.finish().unwrap();
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let page = extract_all_history_occurrences(&block, 1024, limits, 100, "session-a").unwrap();
        assert!(!page.inconclusive());
        assert_eq!(
            page.verify_coverage(&[], &Allow),
            Err(ValidationError::CoverageIncomplete)
        );
    }

    #[test]
    fn real_descriptor_validates_every_oneof_and_map_occurrence() {
        let schema = WaprotoSchema::new().expect("linked descriptor");
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let oneof = [10, 3, 0xa0, 0x06, 1, 18, 0];
        assert_eq!(
            validate(
                &schema,
                "whatsapp.ConsumerApplication.Content",
                &oneof,
                limits
            ),
            Err(ValidationError::UnknownField)
        );
        let map = [10, 7, 8, 1, 18, 3, 0xa0, 0x06, 1, 10, 4, 8, 1, 18, 0];
        assert_eq!(
            validate(&schema, "whatsapp.Config", &map, limits),
            Err(ValidationError::UnknownField)
        );
    }

    #[test]
    fn zlib_whole_block_checks_unknown_nested_fields_and_limits() {
        use std::io::Write;
        fn compress(input: &[u8]) -> Vec<u8> {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(input).expect("encode");
            encoder.finish().expect("finish")
        }
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let block = compress(&[8, 2, 18, 3, 0xa0, 0x06, 1]);
        assert_eq!(
            validate_history_sync_zlib(&block, 1024, limits),
            Err(ValidationError::UnknownField)
        );
        let good = compress(&[8, 2]);
        assert_eq!(validate_history_sync_zlib(&good, 1024, limits), Ok(()));
        assert_eq!(
            validate_history_sync_zlib(&good[..good.len() - 1], 1024, limits),
            Err(ValidationError::InvalidCompression)
        );
        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(
            validate_history_sync_zlib(&trailing, 1024, limits),
            Err(ValidationError::InvalidCompression)
        );
        assert_eq!(
            validate_history_sync_zlib(
                &good,
                1024,
                Limits {
                    max_bytes: 1,
                    ..limits
                }
            ),
            Err(ValidationError::SizeLimit)
        );
        assert_eq!(
            validate_history_sync_zlib(&good, 1, limits),
            Err(ValidationError::SizeLimit)
        );
    }

    #[test]
    fn inventory_is_aggregate_only_and_fails_atomically() {
        use std::io::Write;
        fn compress(input: &[u8]) -> Vec<u8> {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(input).expect("encode");
            encoder.finish().expect("finish")
        }
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        // syncType=FULL and an unknown opaque field holding a private canary.
        let block = compress(&[8, 2, 0xa2, 0x06, 6, b's', b'e', b'c', b'r', b'e', b't']);
        let mut inventory = Inventory::default();
        inventory
            .add_history_sync_zlib(&block, 1024, limits, 8)
            .unwrap();
        inventory
            .add_history_sync_zlib(&block, 1024, limits, 8)
            .unwrap();
        assert_eq!(
            inventory.buckets().get(&InventoryBucket {
                path: vec![100],
                enum_value: None,
                known: false
            }),
            Some(&2)
        );
        assert_eq!(
            inventory.buckets().get(&InventoryBucket {
                path: vec![1],
                enum_value: Some(2),
                known: true
            }),
            Some(&2)
        );
        assert!(!format!("{:?}", inventory.buckets()).contains("secret"));
        let before = inventory.buckets().clone();
        assert_eq!(
            inventory.add_history_sync_zlib(&block, 1024, limits, 1),
            Err(ValidationError::BucketLimit)
        );
        assert_eq!(&before, inventory.buckets());
        let malformed = compress(&[8, 2, 18, 3, 8]);
        assert_eq!(
            inventory.add_history_sync_zlib(&malformed, 1024, limits, 8),
            Err(ValidationError::InvalidWire)
        );
        assert_eq!(&before, inventory.buckets());
    }

    #[test]
    fn unknown_history_summary_is_bounded_and_excludes_payload() {
        use std::io::Write;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder
            .write_all(&[
                8, 2, 0xa2, 6, 6, b's', b'e', b'c', b'r', b'e', b't', 0xa8, 6, 1,
            ])
            .unwrap();
        let block = encoder.finish().unwrap();
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let (summary, omitted) =
            summarize_unknown_history_fields(&block, 1024, limits, 16, 1).unwrap();
        assert_eq!(summary, vec![(vec![100], "unknown_field", 1)]);
        assert_eq!(omitted, 1);
        assert!(!format!("{summary:?}").contains("secret"));
        assert_eq!(
            validate_history_sync_zlib(&block, 1024, limits),
            Err(ValidationError::UnknownField)
        );
    }

    #[test]
    fn inventory_tracks_future_and_negative_enums_without_scalar_values() {
        use std::io::Write;
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        // syncType 7 and -1; conversation.name is a canary, not an enum.
        let mut block = vec![8, 7, 8];
        block.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1]);
        block.extend_from_slice(&[18, 8, 106, 6, b's', b'e', b'c', b'r', b'e', b't']);
        encoder.write_all(&block).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut inventory = Inventory::default();
        inventory
            .add_history_sync_zlib(
                &compressed,
                1024,
                Limits {
                    max_bytes: 1024,
                    max_depth: 16,
                    max_fields: 100,
                },
                16,
            )
            .unwrap();
        assert_eq!(
            inventory.buckets().get(&InventoryBucket {
                path: vec![1],
                enum_value: Some(7),
                known: false
            }),
            Some(&1)
        );
        assert_eq!(
            inventory.buckets().get(&InventoryBucket {
                path: vec![1],
                enum_value: Some(-1),
                known: false
            }),
            Some(&1)
        );
        assert!(!format!("{:?}", inventory.buckets()).contains("secret"));
    }

    #[test]
    fn proto2_required_checks_nested_occurrences_and_accepts_empty_string() {
        let schema = WaprotoSchema::new().expect("linked descriptor");
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        assert_eq!(
            validate(&schema, "whatsapp.UserReceipt", &[], limits),
            Err(ValidationError::MissingRequired)
        );
        assert_eq!(
            validate(&schema, "whatsapp.UserReceipt", &[10, 0], limits),
            Ok(())
        );
        let receipts = [10, 0, 0xc2, 0x02, 0, 0xc2, 0x02, 2, 10, 0];
        assert_eq!(
            validate(&schema, "whatsapp.WebMessageInfo", &receipts, limits),
            Err(ValidationError::MissingRequired)
        );
        assert_eq!(
            validate(
                &schema,
                "whatsapp.WebMessageInfo",
                &[10, 0, 0xc2, 0x02, 2, 10, 0],
                limits
            ),
            Ok(())
        );
        assert_eq!(
            validate(&schema, "whatsapp.NoSuchType", &[], limits),
            Err(ValidationError::SchemaUnavailable)
        );
    }

    #[test]
    fn required_checked_before_later_oneof_occurrence_replaces_it() {
        struct Required;
        impl Schema for Required {
            fn field<'a>(&'a self, message: &str, number: u32) -> Option<Field<'a>> {
                match (message, number) {
                    ("Root", 1 | 2) => Some(Field {
                        kind: WireKind::Message("Nested"),
                        repeated: false,
                    }),
                    ("Nested", 1) => Some(Field {
                        kind: WireKind::Varint,
                        repeated: false,
                    }),
                    _ => None,
                }
            }
            fn enum_contains(&self, _: &str, _: i32) -> bool {
                false
            }
            fn required_fields(&self, message: &str) -> Option<Vec<u32>> {
                Some(if message == "Nested" { vec![1] } else { vec![] })
            }
        }
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 4,
            max_fields: 16,
        };
        assert_eq!(
            validate(&Required, "Root", &[10, 0, 18, 2, 8, 0], limits),
            Err(ValidationError::MissingRequired)
        );
        assert_eq!(
            validate(&Required, "Root", &[10, 2, 8, 0, 18, 2, 8, 0], limits),
            Ok(())
        );
    }

    #[test]
    fn extract_occurrences_keeps_duplicate_wire_events_and_unknowns_inconclusive() {
        use std::io::Write;
        fn length_field(tag: u8, data: &[u8]) -> Vec<u8> {
            let mut output = vec![tag, data.len() as u8];
            output.extend_from_slice(data);
            output
        }
        fn compress(data: &[u8]) -> Vec<u8> {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        }
        let mut web = vec![10, 0]; // key
        web.extend_from_slice(&[0xca, 0x02, 2, 18, 0, 0xca, 0x02, 2, 18, 0]); // two reactions
        let hist = length_field(10, &web);
        let mut conversation = vec![10, 0]; // required id
        conversation.extend_from_slice(&length_field(18, &hist));
        let mut block = vec![8, 6]; // ON_DEMAND
        block.extend_from_slice(&length_field(18, &conversation));
        block.extend_from_slice(&[0xa0, 0x06, 1]); // unknown root field
        let compressed = compress(&block);
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let wanted: &[&[u32]] = &[&[2, 2, 1, 41]];
        let result = extract_history_occurrences(&compressed, 1024, limits, wanted, 2).unwrap();
        assert!(result.inconclusive());
        assert_eq!(result.occurrences().len(), 2);
        assert_eq!(result.occurrences()[0].path().last().unwrap().ordinal, 1);
        assert_eq!(result.occurrences()[1].path().last().unwrap().ordinal, 2);
        assert_eq!(result.payload(0), Some(&[18, 0][..]));
        assert!(matches!(
            extract_history_occurrences(&compressed, 1024, limits, wanted, 1),
            Err(ValidationError::OccurrenceLimit)
        ));
        let malformed = compress(&[8, 6, 18, 3, 8]);
        assert!(matches!(
            extract_history_occurrences(&malformed, 1024, limits, wanted, 2),
            Err(ValidationError::InvalidWire)
        ));
    }

    #[test]
    fn extract_scalars_preserves_absent_zero_and_empty_before_merge() {
        use std::io::Write;
        fn field(tag: u8, data: &[u8]) -> Vec<u8> {
            let mut output = vec![tag, data.len() as u8];
            output.extend_from_slice(data);
            output
        }
        let key = [10, 0, 16, 0, 16, 1]; // empty jid, false and true, no message id
        let web = field(10, &key);
        let hist = field(10, &web);
        let mut conversation = vec![10, 0];
        conversation.extend_from_slice(&field(18, &hist));
        let mut block = vec![8, 6];
        block.extend_from_slice(&field(18, &conversation));
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&block).unwrap();
        let compressed = encoder.finish().unwrap();
        let wanted: &[&[u32]] = &[&[2, 2, 1, 1, 1], &[2, 2, 1, 1, 2], &[2, 2, 1, 1, 3]];
        let result = extract_history_occurrences(
            &compressed,
            1024,
            Limits {
                max_bytes: 1024,
                max_depth: 16,
                max_fields: 100,
            },
            wanted,
            3,
        )
        .unwrap();
        assert!(result.inconclusive());
        assert_eq!(result.occurrences().len(), 3);
        assert_eq!(result.occurrences()[0].wire_type(), 2);
        assert_eq!(result.payload(0), Some(&[][..]));
        assert_eq!(result.occurrences()[1].wire_type(), 0);
        assert_eq!(result.payload(1), Some(&[0][..]));
        assert_eq!(result.payload(2), Some(&[1][..]));
        assert_eq!(result.occurrences()[2].path().last().unwrap().ordinal, 2);
    }

    #[test]
    fn occurrence_anomalies_distinguish_sibling_ancestor_and_event() {
        use std::io::Write;
        fn field(tag: u8, data: &[u8]) -> Vec<u8> {
            let mut o = vec![tag, data.len() as u8];
            o.extend_from_slice(data);
            o
        }
        fn block(web: &[u8]) -> Vec<u8> {
            let hist = field(10, web);
            let mut conversation = vec![10, 0];
            conversation.extend(field(18, &hist));
            let mut root = vec![8, 6];
            root.extend(field(18, &conversation));
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(&root).unwrap();
            e.finish().unwrap()
        }
        fn run(web: &[u8]) -> HistoryOccurrences {
            extract_history_occurrences(
                &block(web),
                1024,
                Limits {
                    max_bytes: 1024,
                    max_depth: 16,
                    max_fields: 100,
                },
                &[&[2, 2, 1, 41]],
                4,
            )
            .unwrap()
        }
        // Unknown field belongs to the sibling Message, not the reaction context.
        let sibling = run(&[10, 0, 18, 3, 0xf8, 0x7f, 1, 0xca, 2, 2, 18, 0]);
        assert!(sibling.inconclusive());
        assert!(!sibling.occurrences()[0].local_anomaly());
        assert!(!sibling.occurrences()[0].ancestor_anomaly());
        let ancestor = run(&[10, 0, 0xf8, 0x7f, 1, 0xca, 2, 2, 18, 0]);
        assert!(ancestor.occurrences()[0].ancestor_anomaly());
        assert!(!ancestor.occurrences()[0].local_anomaly());
        let local = run(&[10, 0, 0xca, 2, 3, 0xf8, 0x7f, 1]);
        assert!(local.occurrences()[0].local_anomaly());
        assert!(!local.occurrences()[0].ancestor_anomaly());
        let duplicate_key = run(&[10, 0, 10, 0, 0xca, 2, 2, 18, 0]);
        assert!(duplicate_key.occurrences()[0].ancestor_anomaly());
        let missing_sibling = run(&[10, 0, 0xc2, 2, 0, 0xca, 2, 2, 18, 0]);
        assert!(missing_sibling.inconclusive());
        assert!(!missing_sibling.occurrences()[0].ancestor_anomaly());
        let missing_event = extract_history_occurrences(
            &block(&[10, 0, 0xc2, 2, 0]),
            1024,
            Limits {
                max_bytes: 1024,
                max_depth: 16,
                max_fields: 100,
            },
            &[&[2, 2, 1, 40]],
            4,
        )
        .unwrap();
        assert!(missing_event.occurrences()[0].local_anomaly());
    }

    #[test]
    fn conflicting_oneof_occurrences_are_direct_anomalies() {
        struct Oneof;
        impl Schema for Oneof {
            fn field<'a>(&'a self, message: &str, number: u32) -> Option<Field<'a>> {
                match (message, number) {
                    ("Root", 1 | 2) => Some(Field {
                        kind: WireKind::Varint,
                        repeated: false,
                    }),
                    _ => None,
                }
            }
            fn enum_contains(&self, _: &str, _: i32) -> bool {
                false
            }
            fn oneof_index(&self, message: &str, number: u32) -> Option<u16> {
                if message == "Root" && (number == 1 || number == 2) {
                    Some(0)
                } else {
                    None
                }
            }
        }
        let data = [8, 0, 16, 1];
        let mut nodes = vec![OccurrenceNode {
            parent: None,
            direct_anomaly: false,
        }];
        let mut count = 0;
        let mut output = Vec::new();
        let mut flag = false;
        extract_message(
            &Oneof,
            "Root",
            None,
            &data,
            &data,
            Limits {
                max_bytes: 100,
                max_depth: 4,
                max_fields: 20,
            },
            0,
            &mut count,
            &mut Vec::new(),
            &[&[1]],
            4,
            &mut output,
            &mut flag,
            &mut nodes,
            0,
        )
        .unwrap();
        assert!(flag);
        assert!(nodes[0].direct_anomaly);
    }

    #[test]
    fn coverage_requires_full_page_session_binding_and_explicit_policy() {
        use std::io::Write;
        struct Policy(bool);
        impl SemanticPolicy for Policy {
            fn allows(&self, _: &RawOccurrence, disposition: SemanticDisposition) -> bool {
                self.0 && disposition == SemanticDisposition::Persisted
            }
        }
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(&[8, 6]).unwrap();
        let block = e.finish().unwrap();
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let page = extract_all_history_occurrences(&block, 1024, limits, 20, "session-a").unwrap();
        assert_eq!(page.occurrences().len(), 1);
        assert_eq!(
            page.verify_coverage(&[], &Policy(true)),
            Err(ValidationError::CoverageIncomplete)
        );
        let a = page
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        assert_eq!(
            page.verify_coverage(&[a], &Policy(false)),
            Err(ValidationError::CoverageMismatch)
        );
        let a = page
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        assert_eq!(page.verify_coverage(&[a], &Policy(true)), Ok(()));
        let a = page
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        let other = extract_all_history_occurrences(&block, 1024, limits, 20, "session-b").unwrap();
        assert_eq!(
            other.verify_coverage(&[a], &Policy(true)),
            Err(ValidationError::CoverageMismatch)
        );
        let a = page
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        let b = page
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        assert_eq!(
            page.verify_coverage(&[a, b], &Policy(true)),
            Err(ValidationError::CoverageMismatch)
        );
        let selective = extract_history_occurrences(&block, 1024, limits, &[&[1]], 20).unwrap();
        assert_eq!(
            selective.verify_coverage(&[], &Policy(true)),
            Err(ValidationError::CoverageIncomplete)
        );
        for disposition in [
            SemanticDisposition::ProvenEphemeralControl,
            SemanticDisposition::Structural,
        ] {
            let a = page.claim_after_commit(0, disposition).unwrap();
            assert_eq!(
                page.verify_coverage(&[a], &Policy(true)),
                Err(ValidationError::CoverageMismatch)
            );
        }
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(&[8, 6, 48, 0]).unwrap();
        let with_explicit_zero = e.finish().unwrap();
        let page_zero =
            extract_all_history_occurrences(&with_explicit_zero, 1024, limits, 20, "session-a")
                .unwrap();
        assert_eq!(page_zero.occurrences().len(), 2);
        let a = page_zero
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        assert_eq!(
            page_zero.verify_coverage(&[a], &Policy(true)),
            Err(ValidationError::CoverageIncomplete)
        );
        let a = page
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        assert_eq!(
            page_zero.verify_coverage(&[a], &Policy(true)),
            Err(ValidationError::CoverageMismatch)
        );
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(&[8, 6, 0xa0, 6, 1]).unwrap();
        let with_unknown = e.finish().unwrap();
        let page_unknown =
            extract_all_history_occurrences(&with_unknown, 1024, limits, 20, "session-a").unwrap();
        assert!(page_unknown.inconclusive());
        let claims: Vec<_> = (0..page_unknown.occurrences().len())
            .map(|index| {
                page_unknown
                    .claim_after_commit(index, SemanticDisposition::Persisted)
                    .unwrap()
            })
            .collect();
        assert_eq!(
            page_unknown.verify_coverage(&claims, &Policy(true)),
            Err(ValidationError::CoverageIncomplete)
        );
    }

    #[test]
    fn coverage_rejects_packed_values_without_element_level_identity() {
        struct Allow;
        impl SemanticPolicy for Allow {
            fn allows(&self, _: &RawOccurrence, _: SemanticDisposition) -> bool {
                true
            }
        }
        let page = HistoryOccurrences {
            data: Vec::new(),
            occurrences: vec![RawOccurrence {
                path: vec![OccurrenceSegment { tag: 1, ordinal: 1 }],
                bytes: 0..0,
                wire_type: 2,
                node: 0,
                local_anomaly: false,
                direct_anomaly: false,
                ancestor_anomaly: false,
                packed: true,
            }],
            inconclusive: false,
            complete_inventory: true,
            session_bound: true,
            compressed_digest: [0; 32],
        };
        let attestation = page
            .claim_after_commit(0, SemanticDisposition::Persisted)
            .unwrap();
        assert_eq!(
            page.verify_coverage(&[attestation], &Allow),
            Err(ValidationError::CoverageUnsupportedPacked)
        );
    }

    #[test]
    fn opaque_identity_is_bound_to_session_digest_path_and_unambiguous_occurrence() {
        use sha2::{Digest, Sha256};
        use std::io::Write;
        fn compress(bytes: &[u8]) -> Vec<u8> {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(bytes).unwrap();
            e.finish().unwrap()
        }
        let raw = compress(&[8, 6]);
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let bound = extract_history_occurrences_bound(&raw, 1024, limits, &[&[1]], 20, "session-a")
            .unwrap();
        let identity = bound.occurrence_identity(0).unwrap();
        let digest = format!("sha256:{}", hex::encode(Sha256::digest(&raw)));
        assert!(identity.verify_source("session-a", &digest));
        assert!(!identity.verify_source("session-b", &digest));
        assert!(!identity.verify_source("session-a", "sha256:0000"));
        assert!(!identity.verify_source(
            "session-a",
            &format!("sha256:{}", hex::encode(Sha256::digest(compress(&[8, 2]))))
        ));
        assert_eq!(identity.canonical_path(), "/1:1");
        assert_eq!(identity.version(), "v1");
        assert_eq!(
            bound.verify_coverage(&[], &RejectAll),
            Err(ValidationError::CoverageIncomplete)
        );
        let unbound = extract_history_occurrences(&raw, 1024, limits, &[&[1]], 20).unwrap();
        assert!(unbound.occurrence_identity(0).is_none());
        let duplicate = compress(&[8, 6, 8, 6]);
        let ambiguous =
            extract_history_occurrences_bound(&duplicate, 1024, limits, &[&[1]], 20, "session-a")
                .unwrap();
        assert!(ambiguous.occurrence_identity(0).is_none());
    }

    #[test]
    fn verified_text_is_bound_to_unmerged_wire_and_requires_explicit_context() {
        use sha2::{Digest, Sha256};
        use std::io::Write;
        fn field(tag: u8, data: &[u8]) -> Vec<u8> {
            let mut o = vec![tag, data.len() as u8];
            o.extend_from_slice(data);
            o
        }
        fn block(
            conversation: &str,
            remote: &str,
            from_me: Option<u8>,
            participant: Option<&str>,
            timestamp: bool,
            duplicate_key: bool,
        ) -> Vec<u8> {
            let mut key = field(10, remote.as_bytes());
            if let Some(v) = from_me {
                key.extend_from_slice(&[16, v]);
            }
            key.extend(field(26, b"msg-id"));
            if let Some(v) = participant {
                key.extend(field(34, v.as_bytes()));
            }
            let mut web = field(10, &key);
            if duplicate_key {
                web.extend(field(10, &key));
            }
            web.extend(field(18, &field(10, b"hello")));
            if timestamp {
                web.extend_from_slice(&[24, 0]);
            }
            let mut conversation_payload = field(10, conversation.as_bytes());
            conversation_payload.extend(field(18, &field(10, &web)));
            let mut history = vec![8, 6];
            history.extend(field(18, &conversation_payload));
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(&history).unwrap();
            encoder.finish().unwrap()
        }
        let limits = Limits {
            max_bytes: 1024,
            max_depth: 16,
            max_fields: 100,
        };
        let extract = |bytes: &[u8]| {
            extract_history_occurrences_bound(
                bytes,
                1024,
                limits,
                HISTORY_TEXT_WANTED,
                100,
                "session-a",
            )
            .unwrap()
        };
        let bytes = block(
            "alice@s.whatsapp.net",
            "alice@s.whatsapp.net",
            Some(0),
            None,
            true,
            false,
        );
        let page = extract(&bytes);
        let texts = page.verified_received_texts();
        assert_eq!(texts.len(), 1);
        let text = &texts[0];
        assert_eq!(text.conversation_id(), "alice@s.whatsapp.net");
        assert_eq!(text.remote_jid(), "alice@s.whatsapp.net");
        assert_eq!(text.message_id(), "msg-id");
        assert_eq!(text.participant(), None);
        assert!(!text.from_me());
        assert_eq!(text.timestamp(), 0);
        assert_eq!(text.text(), "hello");
        let digest = format!("sha256:{}", hex::encode(Sha256::digest(&bytes)));
        assert!(text.identity().verify_source("session-a", &digest));
        assert_eq!(text.identity().canonical_path(), "/2:1/2:1/1:1/2:1/1:1");
        for bytes in [
            block(
                "alice@s.whatsapp.net",
                "alice@s.whatsapp.net",
                None,
                None,
                true,
                false,
            ),
            block(
                "alice@s.whatsapp.net",
                "alice@s.whatsapp.net",
                Some(1),
                None,
                true,
                false,
            ),
            block(
                "alice@s.whatsapp.net",
                "other@s.whatsapp.net",
                Some(0),
                None,
                true,
                false,
            ),
            block(
                "alice@s.whatsapp.net",
                "alice@s.whatsapp.net",
                Some(0),
                None,
                false,
                false,
            ),
            block(
                "alice@s.whatsapp.net",
                "alice@s.whatsapp.net",
                Some(0),
                None,
                true,
                true,
            ),
            block("group@g.us", "group@g.us", Some(0), None, true, false),
            block(
                "alice@s.whatsapp.net",
                "alice@s.whatsapp.net",
                Some(0),
                Some("bob@s.whatsapp.net"),
                true,
                false,
            ),
        ] {
            assert!(extract(&bytes).verified_received_texts().is_empty());
        }
        let group = block(
            "group@g.us",
            "group@g.us",
            Some(0),
            Some("member@s.whatsapp.net"),
            true,
            false,
        );
        let page = extract(&group);
        let texts = page.verified_received_texts();
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].participant(), Some("member@s.whatsapp.net"));
    }

    struct RejectAll;
    impl SemanticPolicy for RejectAll {
        fn allows(&self, _: &RawOccurrence, _: SemanticDisposition) -> bool {
            false
        }
    }
}
