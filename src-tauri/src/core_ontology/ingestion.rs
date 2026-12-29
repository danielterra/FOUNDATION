use crate::owl::{Class, ClassType, Connection, Individual, Object, Property, PropertyType};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

const ORIGIN: &str = "core_ontology_sync";
pub(crate) const CONTROL_CLASS: &str = "foundation:IngestionControl";
pub(crate) const CONTROL_IRI: &str = "foundation:IngestionControl_1795964894604";
pub(crate) const CONTROL_PAUSED: &str = "foundation:ingestionGlobalPaused";

fn sync_ingestion_control(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        let class_existed = Class::exists(conn, CONTROL_CLASS);
        let property_existed = Property::get(conn, CONTROL_PAUSED)
            .map_err(|e| e.to_string())?
            .is_some();
        if class_existed != property_existed {
            return Err("Partial ingestion control schema".into());
        }
        if !class_existed {
            Class::new(CONTROL_CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "Ingestion Control",
                    "pause_circle",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        if let Some(property) = Property::get(conn, CONTROL_PAUSED).map_err(|e| e.to_string())? {
            if property.property_type != PropertyType::DatatypeProperty
                || property.domains != [CONTROL_CLASS]
                || property.ranges != ["xsd:boolean"]
            {
                return Err("Incompatible ingestion control schema".into());
            }
        } else {
            Property::new(CONTROL_PAUSED)
                .assert(
                    conn,
                    PropertyType::DatatypeProperty,
                    "Ingestion Globally Paused",
                    None,
                    &[CONTROL_CLASS],
                    Some("xsd:boolean"),
                    None,
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        crate::owl::cardinality::add_class_max_cardinality(
            conn,
            CONTROL_CLASS,
            CONTROL_PAUSED,
            1,
            ORIGIN,
        )
        .map_err(|e| e.to_string())?;
        let controls = Class::get_instances(conn, CONTROL_CLASS).map_err(|e| e.to_string())?;
        if controls.is_empty() && !class_existed && !property_existed {
            if Individual::exists(conn, CONTROL_IRI).map_err(|e| e.to_string())? {
                return Ok(());
            }
            let control = Individual::new(CONTROL_IRI);
            control
                .assert_without_icon(conn, CONTROL_CLASS, "Controle global de ingestão", ORIGIN)
                .map_err(|e| e.to_string())?;
            control
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:Pending".into())],
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
            control
                .add_property(conn, CONTROL_PAUSED, vec![Object::Boolean(false)], ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}

pub fn ingestion_globally_paused(conn: &Connection) -> Result<bool, String> {
    ingestion_control_state(conn).map_err(|e| format!("{e:?}"))
}

#[derive(Debug)]
pub(crate) enum ControlStateError {
    Invalid,
    Storage,
}

pub(crate) fn transient_control_database_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("database is locked") || message.contains("database is busy")
}

fn classify_control_read_error(error: crate::owl::OwlError) -> ControlStateError {
    match error {
        crate::owl::OwlError::DatabaseError(message)
            if transient_control_database_error(&message) =>
        {
            ControlStateError::Storage
        }
        _ => ControlStateError::Invalid,
    }
}

pub(crate) fn ingestion_control_state(conn: &Connection) -> Result<bool, ControlStateError> {
    use ControlStateError::Invalid;
    let types = crate::owl::query_by_entity_predicate(conn, CONTROL_CLASS, "rdf:type")
        .map_err(classify_control_read_error)?
        .triples;
    if !types
        .iter()
        .any(|t| matches!(&t.object, Object::Iri(iri) if iri == "owl:Class" || iri == "rdfs:Class"))
    {
        return Err(Invalid);
    }
    let property = Property::get(conn, CONTROL_PAUSED)
        .map_err(classify_control_read_error)?
        .ok_or(Invalid)?;
    if property.property_type != PropertyType::DatatypeProperty
        || property.domains != [CONTROL_CLASS]
        || property.ranges != ["xsd:boolean"]
    {
        return Err(Invalid);
    }
    let restrictions =
        crate::owl::cardinality::get_class_cardinality_restrictions(conn, CONTROL_CLASS)
            .map_err(classify_control_read_error)?;
    if !restrictions
        .iter()
        .any(|r| r.property_iri == CONTROL_PAUSED && r.max == Some(1))
    {
        return Err(Invalid);
    }
    let controls =
        Class::get_instances(conn, CONTROL_CLASS).map_err(classify_control_read_error)?;
    if controls.len() != 1 {
        return Err(Invalid);
    }
    let values = crate::owl::query_by_entity_predicate(conn, &controls[0], CONTROL_PAUSED)
        .map_err(classify_control_read_error)?
        .triples;
    match values.as_slice() {
        [triple] => match &triple.object {
            Object::Boolean(value) => Ok(*value),
            Object::Literal {
                value,
                datatype: Some(datatype),
                language: None,
            } if datatype == "xsd:boolean" => match value.as_str() {
                "true" | "1" => Ok(true),
                "false" | "0" => Ok(false),
                _ => Err(Invalid),
            },
            _ => Err(Invalid),
        },
        _ => Err(Invalid),
    }
}
static ENQUEUE_TRACE_ID: AtomicU64 = AtomicU64::new(1);
static ENQUEUE_LOG_SENDER: OnceLock<Option<mpsc::SyncSender<(&'static str, String)>>> =
    OnceLock::new();

fn emit_enqueue_timing(level: &'static str, message: String) {
    let sender = ENQUEUE_LOG_SENDER.get_or_init(|| {
        let (sender, receiver) = mpsc::sync_channel::<(&'static str, String)>(256);
        std::thread::Builder::new()
            .name("ingestion-enqueue-timing".into())
            .spawn(move || {
                while let Ok((level, message)) = receiver.recv() {
                    crate::diagnostics::log_backend(level, &message);
                }
            })
            .ok()
            .map(|_| sender)
    });
    if let Some(sender) = sender {
        let _ = sender.try_send((level, message));
    }
}

struct EnqueueTiming {
    id: u64,
    started: Instant,
    last: Instant,
    phases: Vec<(&'static str, Duration)>,
}

impl EnqueueTiming {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            id: ENQUEUE_TRACE_ID.fetch_add(1, Ordering::Relaxed),
            started: now,
            last: now,
            phases: Vec::new(),
        }
    }

    fn mark(&mut self, phase: &'static str) {
        let now = Instant::now();
        self.phases.push((phase, now.duration_since(self.last)));
        self.last = now;
    }
}

impl Drop for EnqueueTiming {
    fn drop(&mut self) {
        let total = self.started.elapsed();
        if total < Duration::from_millis(500) && self.id % 100 != 0 {
            return;
        }
        let phases = self
            .phases
            .iter()
            .map(|(name, duration)| format!("{name}_ms={}", duration.as_millis()))
            .collect::<Vec<_>>()
            .join(" ");
        emit_enqueue_timing(
            if total >= Duration::from_millis(500) {
                "warn"
            } else {
                "info"
            },
            format!(
                "[INGESTION_ENQUEUE] trace={} total_ms={} {} remaining_ms={}",
                self.id,
                total.as_millis(),
                phases,
                self.last.elapsed().as_millis()
            ),
        );
    }
}

/// Installs the ontology vocabulary used by the asynchronous content-ingestion queue.
pub fn sync_schema(conn: &mut Connection) -> Result<(), String> {
    for (iri, label, comment) in [
        (
            "foundation:IngestionSession",
            "Ingestion Session",
            "Durable context and cursor for ingesting one semantic source.",
        ),
        (
            "foundation:IngestionItem",
            "Ingestion Item",
            "A source content item queued for ontology-aware processing.",
        ),
        (
            "foundation:IngestionBatch",
            "Ingestion Batch",
            "An immutable batch of items processed together for one ingestion session.",
        ),
        (
            "foundation:IngestionAction",
            "Ingestion Action",
            "Durable result of one ontology-agent write tool within an ingestion batch.",
        ),
    ] {
        if !Class::exists(conn, iri) {
            Class::new(iri)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    label,
                    "smart_toy",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
            let _ = comment;
        }
    }

    for (iri, label, comment, domain, range, kind) in [
        ("foundation:ingestionSourceKind", "Ingestion Source Kind", "Transport or subsystem that supplied the content.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionConversationKey", "Ingestion Conversation Key", "Stable source conversation identifier used to group context.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionSourceConversation", "Ingestion Source Conversation", "Conversation whose received content is being processed.", "foundation:IngestionSession", "owl:Thing", PropertyType::ObjectProperty),
        ("foundation:ingestionConversationLabel", "Ingestion Conversation Label", "Friendly conversation name shown in progress and history views.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionSourceType", "Ingestion Source Type", "Semantic kind of source content, such as a conversation, email thread, or publication.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionSourceKey", "Ingestion Source Key", "Stable identity used to group content from the same semantic source.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionSourceLabel", "Ingestion Source Label", "Human-readable name of the source used in progress and inspection views.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionSessionSourceEntity", "Ingestion Session Source Entity", "Ontology entity representing the source context, when it is not a conversation.", "foundation:IngestionSession", "owl:Thing", PropertyType::ObjectProperty),
        ("foundation:ingestionProducedEntity", "Facts recorded from this conversation", "Ontology entities created or changed while structuring content from this source conversation.", "owl:Thing", "owl:Thing", PropertyType::ObjectProperty),
        ("foundation:ingestionCursor", "Ingestion Cursor", "Highest per-session sequence confirmed as processed.", "foundation:IngestionSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:ingestionNextSequence", "Ingestion Next Sequence", "Next monotonically increasing item sequence for the session.", "foundation:IngestionSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:ingestionSessionStatus", "Ingestion Session Status", "Current queue state for this session.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionProgressStage", "Ingestion Progress Stage", "Last confirmed processing stage for this session; no estimated progress is stored.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionProgressDetail", "Ingestion Progress Detail", "Short factual description of the current ingestion stage.", "foundation:IngestionSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionProgressUpdatedAt", "Ingestion Progress Updated At", "Time of the last confirmed ingestion state transition.", "foundation:IngestionSession", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:ingestionNextRetryAt", "Ingestion Next Retry At", "Earliest time a failed ingestion attempt may be retried; this is backoff, not a processing deadline.", "foundation:IngestionSession", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:ingestionAgentConversation", "Ingestion Agent Conversation", "Private AI conversation retaining ontology-agent context for this session.", "foundation:IngestionSession", "foundation:AIConversation", PropertyType::ObjectProperty),
        ("foundation:ingestionInternalSession", "Ingestion Internal Session", "Marks an AI conversation used internally by the ingestion worker so its prompts are not recursively queued.", "foundation:AIConversation", "foundation:IngestionSession", PropertyType::ObjectProperty),
        ("foundation:ingestionSession", "Ingestion Session", "Session that owns this content item or processing batch.", "foundation:IngestionItem", "foundation:IngestionSession", PropertyType::ObjectProperty),
        ("foundation:ingestionSourceEntity", "Ingestion Source Entity", "Ontology entity containing the received content.", "foundation:IngestionItem", "owl:Thing", PropertyType::ObjectProperty),
        ("foundation:ingestionStableKey", "Ingestion Stable Key", "Idempotency key for the source content item.", "foundation:IngestionItem", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionSequence", "Ingestion Sequence", "Monotonic sequence within the source conversation.", "foundation:IngestionItem", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:ingestionItemStatus", "Ingestion Item Status", "Queue state for the content item.", "foundation:IngestionItem", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionBatch", "Ingestion Batch", "Batch currently or previously processing this item.", "foundation:IngestionItem", "foundation:IngestionBatch", PropertyType::ObjectProperty),
        ("foundation:ingestionBatchUpperBound", "Ingestion Batch Upper Bound", "Frozen last item sequence included in this batch.", "foundation:IngestionBatch", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:ingestionBatchSession", "Ingestion Batch Session", "Session whose frozen content belongs to this batch.", "foundation:IngestionBatch", "foundation:IngestionSession", PropertyType::ObjectProperty),
        ("foundation:ingestionBatchStatus", "Ingestion Batch Status", "Lifecycle state of the immutable batch.", "foundation:IngestionBatch", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionBatchProgressStage", "Ingestion Batch Progress Stage", "Last confirmed processing stage of this batch.", "foundation:IngestionBatch", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionBatchProgressDetail", "Ingestion Batch Progress Detail", "Short factual description of the current batch stage.", "foundation:IngestionBatch", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionBatchProgressUpdatedAt", "Ingestion Batch Progress Updated At", "Time of the last confirmed batch state transition.", "foundation:IngestionBatch", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:ingestionBatchFrozenPayload", "Ingestion Batch Frozen Payload", "Serialized immutable source snapshot used to recover the same batch after interruption.", "foundation:IngestionBatch", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionRetryCount", "Ingestion Retry Count", "Number of explicitly failed attempts for this batch.", "foundation:IngestionBatch", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:ingestionFailure", "Ingestion Failure", "Sanitized failure detail for a retryable or terminal queue failure.", "foundation:IngestionBatch", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionReceivedAt", "Ingestion Received At", "When the queue received the content item.", "foundation:IngestionItem", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:ingestionContentRevision", "Ingestion Content Revision", "Fingerprint of the latest semantic source content and available attachments.", "foundation:IngestionItem", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionProcessingRevision", "Ingestion Processing Revision", "Fingerprint frozen into the active ingestion batch.", "foundation:IngestionItem", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionProcessedRevision", "Ingestion Processed Revision", "Fingerprint of the latest successfully processed source content.", "foundation:IngestionItem", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionActionBatch", "Ingestion Action Batch", "Batch that owns this idempotent write action.", "foundation:IngestionAction", "foundation:IngestionBatch", PropertyType::ObjectProperty),
        ("foundation:ingestionActionStatus", "Ingestion Action Status", "Processing state of this durable ontology-agent action.", "foundation:IngestionAction", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionActionTool", "Ingestion Action Tool", "Ontology write tool that produced this action.", "foundation:IngestionAction", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionActionInputHash", "Ingestion Action Input Hash", "Hash of canonical tool arguments used as the idempotency key.", "foundation:IngestionAction", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:ingestionActionResult", "Ingestion Action Result", "Serialized successful tool result replayed instead of repeating a committed write.", "foundation:IngestionAction", "xsd:string", PropertyType::DatatypeProperty),
    ] {
        if Property::get(conn, iri).map_err(|error| error.to_string())?.is_none() {
            Property::new(iri)
                .assert(
                    conn,
                    kind,
                    label,
                    Some(comment),
                    &[domain],
                    Some(range),
                    (range == "xsd:integer").then_some("unit:Count"),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    if let Err(error) = sync_ingestion_control(conn) {
        crate::diagnostics::log_backend(
            "warn",
            &format!(
                "[ingestion] control initialization failed; ingestion remains paused: {error}"
            ),
        );
    }
    Ok(())
}

/// Adds a source entity to the durable queue in the same transaction as its persistence.
/// Replaying a source item with the same stable key is a no-op.
pub fn enqueue_source_item(
    conn: &mut Connection,
    source_kind: &str,
    conversation_key: &str,
    source_entity: &str,
    stable_key: &str,
) -> Result<bool, String> {
    enqueue_source_item_with_context(
        conn,
        source_kind,
        conversation_key,
        source_entity,
        stable_key,
        None,
    )
}

/// Adds a source item and records the conversation entity used to inspect its ingestion.
pub fn enqueue_source_item_with_context(
    conn: &mut Connection,
    source_kind: &str,
    conversation_key: &str,
    source_entity: &str,
    stable_key: &str,
    source_conversation: Option<(&str, &str)>,
) -> Result<bool, String> {
    enqueue_source_item_with_descriptor(
        conn,
        &IngestionSourceDescriptor {
            source_kind,
            source_type: if source_conversation.is_some() {
                "conversation"
            } else {
                source_kind
            },
            source_key: conversation_key,
            source_label: source_conversation.map(|(_, label)| label),
            source_entity: source_conversation.map(|(iri, _)| iri),
            source_conversation,
        },
        source_entity,
        stable_key,
    )
}

/// Semantic origin of queued content. Only actual conversations populate the legacy
/// conversation fields; publications and other source records use source_entity.
pub struct IngestionSourceDescriptor<'a> {
    pub source_kind: &'a str,
    pub source_type: &'a str,
    pub source_key: &'a str,
    pub source_label: Option<&'a str>,
    pub source_entity: Option<&'a str>,
    pub source_conversation: Option<(&'a str, &'a str)>,
}

pub fn enqueue_source_item_with_descriptor(
    conn: &mut Connection,
    source: &IngestionSourceDescriptor<'_>,
    source_item_entity: &str,
    stable_key: &str,
) -> Result<bool, String> {
    // @story foundation:UserStory_1794857790492
    // @ac foundation:AcceptanceCriterion_1794857802246
    // @ac foundation:AcceptanceCriterion_1794857802302
    // @ac foundation:AcceptanceCriterion_1794857802353
    // @ac foundation:AcceptanceCriterion_1794886594132
    let mut timing = EnqueueTiming::new();
    let session_iri = stable_iri("IngestionSession", &[source.source_kind, source.source_key]);
    let item_iri = stable_iri("IngestionItem", &[source.source_kind, stable_key]);
    let current_revision = source_content_revision(conn, source_item_entity)?;
    timing.mark("source_revision");
    let existing_item = Individual::get(conn, &item_iri).map_err(|error| error.to_string())?;
    timing.mark("item_lookup");
    if let Some(item) = existing_item {
        let previous_revision = item
            .properties
            .iter()
            .find(|(property, _)| property == "foundation:ingestionContentRevision")
            .and_then(|(_, value)| object_string(value));
        if previous_revision.as_deref() == Some(current_revision.as_str()) {
            return Ok(false);
        }

        let item_status = item
            .properties
            .iter()
            .find(|(property, _)| property == "foundation:ingestionItemStatus")
            .and_then(|(_, value)| object_string(value))
            .unwrap_or_default();
        let batch_iri = item
            .properties
            .iter()
            .find(|(property, _)| property == "foundation:ingestionBatch")
            .and_then(|(_, value)| value.as_iri());
        let frozen_batch = batch_iri
            .map(|iri| Individual::get(conn, iri))
            .transpose()
            .map_err(|error| error.to_string())?
            .flatten();
        let batch_status = frozen_batch.as_ref().and_then(|batch| {
            batch
                .properties
                .iter()
                .find(|(property, _)| property == "foundation:ingestionBatchStatus")
                .and_then(|(_, value)| object_string(value))
        });
        let is_frozen = item_status == "Processing"
            || matches!(
                batch_status.as_deref(),
                Some("Processing" | "RetryPending" | "Failed" | "Pending")
            );

        let item_ref = Individual::new(&item_iri);
        item_ref
            .add_property(
                conn,
                "foundation:ingestionContentRevision",
                vec![literal(&current_revision)],
                "ingestion_source_revision",
            )
            .map_err(|error| error.to_string())?;

        if is_frozen {
            return Ok(true);
        }

        if item_status == "Completed" || batch_status.as_deref() == Some("Completed") {
            enqueue_next_revision(conn, &item_iri, &session_iri)?;
            return Ok(true);
        }

        item_ref
            .add_property(
                conn,
                "foundation:ingestionItemStatus",
                vec![literal("Pending")],
                "ingestion_source_revision",
            )
            .map_err(|error| error.to_string())?;
        item_ref
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri("foundation:Pending".into())],
                "ingestion_source_revision",
            )
            .map_err(|error| error.to_string())?;
        return Ok(true);
    }

    let session_exists =
        Individual::exists(conn, &session_iri).map_err(|error| error.to_string())?;
    timing.mark("session_lookup");
    if !session_exists {
        let session = Individual::new(&session_iri);
        session
            .assert(
                conn,
                "foundation:IngestionSession",
                "Content Ingestion",
                "smart_toy",
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        session
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri("foundation:Pending".into())],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        session
            .add_property(
                conn,
                "foundation:ingestionSourceKind",
                vec![literal(source.source_kind)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        if source.source_type != "publication" {
            session
                .add_property(
                    conn,
                    "foundation:ingestionConversationKey",
                    vec![literal(source.source_key)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
        }
        session
            .add_property(
                conn,
                "foundation:ingestionSourceType",
                vec![literal(source.source_type)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        session
            .add_property(
                conn,
                "foundation:ingestionSourceKey",
                vec![literal(source.source_key)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        session
            .add_property(
                conn,
                "foundation:ingestionCursor",
                vec![integer_value(0)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        session
            .add_property(
                conn,
                "foundation:ingestionNextSequence",
                vec![integer_value(1)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        session
            .add_property(
                conn,
                "foundation:ingestionSessionStatus",
                vec![literal("Pending")],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        session
            .add_property(
                conn,
                "foundation:ingestionProgressStage",
                vec![literal("Waiting for a quiet source window")],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
    }

    timing.mark("session_create");
    if let Some((conversation_iri, conversation_label)) = source.source_conversation {
        let session = Individual::new(&session_iri);
        session
            .add_property(
                conn,
                "foundation:ingestionSourceConversation",
                vec![Object::Iri(conversation_iri.to_string())],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        timing.mark("source_conversation_reference");
        session
            .add_property(
                conn,
                "foundation:ingestionConversationLabel",
                vec![literal(conversation_label)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&session_iri)
            .add_property(
                conn,
                "foundation:ingestionSourceType",
                vec![literal("conversation")],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&session_iri)
            .add_property(
                conn,
                "foundation:ingestionSourceKey",
                vec![literal(source.source_key)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
    } else if let Some(source_entity) = source.source_entity {
        Individual::new(&session_iri)
            .add_property(
                conn,
                "foundation:ingestionSessionSourceEntity",
                vec![Object::Iri(source_entity.to_string())],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
    }
    if let Some(source_label) = source.source_label {
        Individual::new(&session_iri)
            .add_property(
                conn,
                "foundation:ingestionSourceLabel",
                vec![literal(source_label)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        if source.source_type == "conversation" {
            Individual::new(&session_iri)
                .add_property(
                    conn,
                    "foundation:ingestionConversationLabel",
                    vec![literal(source_label)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
        }
    }

    timing.mark("session_metadata");
    let snapshot_tx = crate::owl::current_snapshot_tx(conn)?;
    if !Individual::exists(conn, &session_iri).map_err(|error| error.to_string())? {
        return Err(format!(
            "Ingestion session {session_iri} disappeared during enqueue"
        ));
    }
    let sequence_value = Individual::first_property_value_as_of(
        conn,
        &session_iri,
        "foundation:ingestionNextSequence",
        snapshot_tx,
    )
    .map_err(|error| error.to_string())?;
    timing.mark("session_sequence_lookup");
    let sequence = sequence_value
        .as_ref()
        .and_then(object_string)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1);
    let ingestion_session = Individual::new(&session_iri);
    ingestion_session
        .add_property(
            conn,
            "foundation:ingestionNextSequence",
            vec![integer_value(sequence + 1)],
            "ingestion",
        )
        .map_err(|error| error.to_string())?;

    let item = Individual::new(&item_iri);
    item.assert(
        conn,
        "foundation:IngestionItem",
        "Queued Content",
        "mail",
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri("foundation:Pending".into())],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:ingestionSession",
        vec![Object::Iri(session_iri)],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:ingestionSourceEntity",
        vec![Object::Iri(source_item_entity.to_string())],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:ingestionStableKey",
        vec![literal(stable_key)],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:ingestionContentRevision",
        vec![literal(&current_revision)],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:ingestionSequence",
        vec![integer_value(sequence)],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:ingestionItemStatus",
        vec![literal("Pending")],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    item.add_property(
        conn,
        "foundation:ingestionReceivedAt",
        vec![Object::Literal {
            value: chrono::Utc::now().to_rfc3339(),
            datatype: Some("xsd:dateTime".into()),
            language: None,
        }],
        "ingestion",
    )
    .map_err(|error| error.to_string())?;
    Ok(true)
}

/// Lists current instances of an ontology class, including the empty-filter
/// case that `find_by_class_and_properties` intentionally treats as a no-op.
#[cfg(test)]
pub(crate) fn individuals_of_class(
    conn: &Connection,
    class_iri: &str,
) -> Result<Vec<String>, String> {
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT subject FROM triples_current \
             WHERE predicate = 'rdf:type' AND object = ?1 ORDER BY subject",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([class_iri], |row| row.get::<_, String>(0))
        .map_err(|error| error.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())
}

fn stable_iri(kind: &str, parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let digest = hash.finalize();
    format!(
        "foundation:{kind}_{}",
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

pub(crate) fn enqueue_next_revision(
    conn: &mut Connection,
    item_iri: &str,
    session_iri: &str,
) -> Result<(), String> {
    // @story foundation:UserStory_1794857790492
    // @ac foundation:AcceptanceCriterion_1794886594132
    let session = Individual::get(conn, session_iri)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Ingestion session {session_iri} not found"))?;
    let sequence = session
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:ingestionNextSequence")
        .and_then(|(_, value)| object_string(value))
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1);
    Individual::new(session_iri)
        .add_property(
            conn,
            "foundation:ingestionNextSequence",
            vec![integer_value(sequence + 1)],
            "ingestion_source_revision",
        )
        .map_err(|error| error.to_string())?;
    Individual::new(item_iri)
        .add_property(
            conn,
            "foundation:ingestionSequence",
            vec![integer_value(sequence)],
            "ingestion_source_revision",
        )
        .map_err(|error| error.to_string())?;
    Individual::new(item_iri)
        .add_property(
            conn,
            "foundation:ingestionItemStatus",
            vec![literal("Pending")],
            "ingestion_source_revision",
        )
        .map_err(|error| error.to_string())?;
    Individual::new(item_iri)
        .add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri("foundation:Pending".into())],
            "ingestion_source_revision",
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn source_content_revision(
    conn: &Connection,
    source_entity: &str,
) -> Result<String, String> {
    use sha2::{Digest, Sha256};

    let source = Individual::get(conn, source_entity)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Ingestion source entity {source_entity} not found"))?;
    let mut semantic_properties = source
        .properties
        .iter()
        .filter(|(property, _)| !is_volatile_source_property(property))
        .map(|(property, value)| (property.clone(), fingerprint_object(value)))
        .collect::<Vec<_>>();
    if let Some(label) = source.label {
        semantic_properties.push(("rdfs:label".into(), format!("literal:xsd:string::{label}")));
    }
    if let Some(comment) = source.comment {
        semantic_properties.push((
            "rdfs:comment".into(),
            format!("literal:xsd:string::{comment}"),
        ));
    }
    semantic_properties.sort();
    let canonical =
        serde_json::to_string(&semantic_properties).map_err(|error| error.to_string())?;
    let digest = Sha256::digest(canonical.as_bytes());
    Ok(format!(
        "sha256:{}",
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

fn is_volatile_source_property(property: &str) -> bool {
    let property = property.to_ascii_lowercase();
    property == "foundation:hasstatus"
        || property == "foundation:lastupdatedat"
        // A retrieval snapshot added after send is not a revision of the human input.
        || property == "foundation:subconsciouscontext"
        || property.starts_with("foundation:ingestion")
        || property.contains("rawpayload")
        || property.contains("mediastatus")
        || property.contains("retry")
        || property.contains("download")
        || property.contains("protocol")
}

fn fingerprint_object(value: &Object) -> String {
    match value {
        Object::Iri(value) => format!("iri:{value}"),
        Object::Blank(value) => format!("blank:{value}"),
        Object::Literal {
            value,
            datatype,
            language,
        } => format!(
            "literal:{}:{}:{}",
            datatype.as_deref().unwrap_or_default(),
            language.as_deref().unwrap_or_default(),
            value
        ),
        Object::Integer(value) => format!("integer:{value}"),
        Object::Number(value) => format!("number:{value}"),
        Object::Boolean(value) => format!("boolean:{value}"),
        Object::DateTime(value) => format!("datetime:{value}"),
    }
}

pub(crate) fn source_context(
    conn: &Connection,
    session_iri: &str,
) -> Result<
    (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ),
    String,
> {
    let Some(session) = Individual::get(conn, session_iri).map_err(|error| error.to_string())?
    else {
        return Ok((None, None, None, None));
    };
    let value = |predicate: &str| {
        session
            .properties
            .iter()
            .find(|(property, _)| property == predicate)
            .map(|(_, object)| object)
    };
    let literal_value = |predicate: &str| value(predicate).and_then(Object::as_literal);
    let source_type = literal_value("foundation:ingestionSourceType").or_else(|| {
        if value("foundation:ingestionSourceConversation").is_some() {
            Some("conversation".to_string())
        } else {
            literal_value("foundation:ingestionSourceKind")
        }
    });
    let source_key = literal_value("foundation:ingestionSourceKey")
        .or_else(|| literal_value("foundation:ingestionConversationKey"));
    let mut source_iri = if source_type.as_deref() == Some("conversation") {
        value("foundation:ingestionSourceConversation")
            .and_then(Object::as_iri)
            .map(str::to_string)
    } else {
        value("foundation:ingestionSessionSourceEntity")
            .and_then(Object::as_iri)
            .map(str::to_string)
    };
    if source_iri.is_none()
        && source_type.as_deref() == Some("conversation")
        && literal_value("foundation:ingestionSourceKind") == Some("whatsapp".to_string())
    {
        if let Some(key) = source_key.as_deref() {
            source_iri = Some(crate::whatsapp_store::stable_iri(
                "WhatsAppConversation",
                key,
            ));
        }
    }
    let stored_label = literal_value("foundation:ingestionSourceLabel")
        .or_else(|| literal_value("foundation:ingestionConversationLabel"));
    let entity_label = source_iri.as_deref().and_then(|iri| {
        crate::owl::get_literal_property(conn, iri, "rdfs:label")
            .ok()
            .flatten()
    });
    let label = stored_label
        .clone()
        .filter(|label| !is_whatsapp_placeholder_label(label))
        .or_else(|| {
            entity_label
                .clone()
                .filter(|label| !is_whatsapp_placeholder_label(label))
        })
        .or_else(|| {
            if source_type.as_deref() == Some("conversation")
                && literal_value("foundation:ingestionSourceKind").as_deref() == Some("whatsapp")
            {
                source_key
                    .as_deref()
                    .and_then(|key| whatsapp_conversation_contact_label(conn, key))
            } else {
                None
            }
        })
        .or(stored_label)
        .or(entity_label);
    Ok((source_iri, source_type, source_key, label))
}

fn is_whatsapp_placeholder_label(label: &str) -> bool {
    matches!(
        label,
        "Conversa do WhatsApp" | "Grupo do WhatsApp" | "Contato do WhatsApp"
    ) || label.starts_with("Contato +")
}

fn whatsapp_conversation_contact_label(
    conn: &Connection,
    conversation_key: &str,
) -> Option<String> {
    let people = Individual::find_by_class_and_properties(
        conn,
        "foundation:Person",
        &[("foundation:whatsappParticipantKey", conversation_key)],
    )
    .ok()?;
    let person_iri = people.first()?;
    let person_name = crate::owl::get_literal_property(conn, person_iri, "foundation:name")
        .ok()
        .flatten()
        .or_else(|| {
            crate::owl::get_literal_property(conn, person_iri, "rdfs:label")
                .ok()
                .flatten()
        });
    if let Some(name) = person_name.filter(|name| !is_whatsapp_placeholder_label(name)) {
        return Some(name);
    }

    crate::owl::get_all_literal_properties(conn, person_iri, "foundation:whatsappParticipantKey")
        .ok()?
        .into_iter()
        .find_map(|key| {
            let phone = key.strip_suffix("@s.whatsapp.net")?;
            (!phone.is_empty() && phone.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| format!("Contato +{phone}"))
        })
}

fn literal(value: &str) -> Object {
    Object::Literal {
        value: value.to_string(),
        datatype: Some("xsd:string".into()),
        language: None,
    }
}

fn integer_value(value: i64) -> Object {
    Object::Integer(value)
}

fn object_string(value: &Object) -> Option<String> {
    match value {
        Object::Literal { value, .. } => Some(value.clone()),
        Object::Integer(value) => Some(value.to_string()),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{
        enqueue_source_item, enqueue_source_item_with_descriptor, individuals_of_class,
        source_context, stable_iri, sync_schema, IngestionSourceDescriptor,
    };
    use crate::eavto::test_helpers::setup_test_db;
    use crate::owl::{get_literal_property, Class, ClassType, Individual, Property, PropertyType};

    #[test]
    fn global_control_migration_preserves_pause_and_fails_closed_on_bad_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sqlite");
        let mut conn = crate::owl::initialize_db(&path).unwrap();
        super::sync_schema(&mut conn).unwrap();
        assert_eq!(super::ingestion_globally_paused(&conn).unwrap(), false);
        Individual::new(super::CONTROL_IRI)
            .add_property(
                &mut conn,
                super::CONTROL_PAUSED,
                vec![crate::owl::Object::Boolean(true)],
                "test",
            )
            .unwrap();
        super::sync_schema(&mut conn).unwrap();
        assert_eq!(super::ingestion_globally_paused(&conn).unwrap(), true);
        Individual::new("test:duplicate-control")
            .assert_without_icon(&mut conn, super::CONTROL_CLASS, "Duplicate", "test")
            .unwrap();
        assert!(super::ingestion_globally_paused(&conn).is_err());
        Individual::retract(&mut conn, "test:duplicate-control", "test").unwrap();
        assert_eq!(super::ingestion_globally_paused(&conn).unwrap(), true);
        let invalid = crate::owl::Triple::new(
            super::CONTROL_IRI,
            super::CONTROL_PAUSED,
            crate::owl::Object::Literal {
                value: "bogus".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        );
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[invalid], "test").unwrap();
        assert!(super::ingestion_globally_paused(&conn).is_err());
        drop(conn);
        let reopened = crate::owl::Connection::open(&path).unwrap();
        assert!(super::ingestion_globally_paused(&reopened).is_err());
    }

    #[test]
    fn missing_or_partially_installed_control_does_not_resume_automatically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.sqlite");
        let mut conn = crate::owl::initialize_db(&path).unwrap();
        super::sync_schema(&mut conn).unwrap();
        Individual::retract(&mut conn, super::CONTROL_IRI, "test").unwrap();
        assert!(super::ingestion_globally_paused(&conn).is_err());
        super::sync_schema(&mut conn).unwrap();
        assert!(super::ingestion_globally_paused(&conn).is_err());
        assert!(Class::get_instances(&conn, super::CONTROL_CLASS)
            .unwrap()
            .is_empty());
        let other = dir.path().join("partial.sqlite");
        let mut partial = crate::owl::initialize_db(&other).unwrap();
        Class::new(super::CONTROL_CLASS)
            .assert(
                &mut partial,
                ClassType::OwlClass,
                "Ingestion Control",
                "pause_circle",
                None,
                "test",
            )
            .unwrap();
        super::sync_schema(&mut partial).unwrap();
        assert!(super::ingestion_globally_paused(&partial).is_err());
        assert!(Property::get(&partial, super::CONTROL_PAUSED)
            .unwrap()
            .is_none());
        assert!(Class::get_instances(&partial, super::CONTROL_CLASS)
            .unwrap()
            .is_empty());
    }
    #[test]
    fn bootstrap_failure_rolls_back_control_schema() {
        let mut conn = setup_test_db();
        assert!(super::sync_ingestion_control(&mut conn).is_err());
        assert!(!Class::exists(&conn, super::CONTROL_CLASS));
        assert!(Property::get(&conn, super::CONTROL_PAUSED)
            .unwrap()
            .is_none());
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_control_initialization_creates_only_one_instance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("concurrent.sqlite");
        let conn = crate::owl::initialize_db(&path).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, path);
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..2 {
            let executor = executor.clone();
            tasks.spawn(async move {
                executor
                    .write(|conn| {
                        super::sync_ingestion_control(conn)?;
                        Ok(String::new())
                    })
                    .await
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap().unwrap();
        }
        executor
            .read(|conn| {
                assert_eq!(
                    Class::get_instances(conn, super::CONTROL_CLASS)
                        .unwrap()
                        .len(),
                    1
                );
                assert!(!super::ingestion_globally_paused(conn)?);
                Ok(String::new())
            })
            .await
            .unwrap();
    }

    fn test_connection() -> crate::owl::Connection {
        let mut conn = setup_test_db();
        crate::owl::seed_icon_library(&mut conn);
        Class::new("foundation:Status")
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "Status",
                "task_alt",
                None,
                "test",
            )
            .unwrap();
        Class::new("foundation:Message")
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "Message",
                "mail",
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:hasStatus")
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Has Status",
                None,
                &[
                    "foundation:IngestionSession",
                    "foundation:IngestionItem",
                    "foundation:IngestionControl",
                    "foundation:WidgetType",
                ],
                Some("foundation:Status"),
                None,
                "test",
            )
            .unwrap();
        Individual::new("foundation:Pending")
            .assert(
                &mut conn,
                "foundation:Status",
                "Pending",
                "hourglass_empty",
                "test",
            )
            .unwrap();
        sync_schema(&mut conn).unwrap();
        Individual::new("foundation:Message_fixture")
            .assert(&mut conn, "foundation:Message", "Test email", "mail", "test")
            .unwrap();
        conn
    }

    #[test]
    fn enqueue_late_validation_failure_rolls_back_item_and_sequence() {
        let mut conn = test_connection();
        crate::owl::with_transaction(&mut conn, |conn| {
            enqueue_source_item(
                conn,
                "imap_email",
                "rollback-thread",
                "foundation:Message_fixture",
                "first",
            )?;
            Ok(())
        })
        .unwrap();
        let session = stable_iri("IngestionSession", &["imap_email", "rollback-thread"]);
        let failed_item = stable_iri("IngestionItem", &["imap_email", "second"]);
        let derived_property = crate::owl::Triple::new(
            "foundation:ingestionReceivedAt",
            "foundation:formula",
            crate::owl::Object::Literal {
                value: "fixture".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        );
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[derived_property], "test").unwrap();
        let failed = crate::owl::with_transaction(&mut conn, |conn| {
            enqueue_source_item(
                conn,
                "imap_email",
                "rollback-thread",
                "foundation:Message_fixture",
                "second",
            )?;
            Ok(())
        });
        assert!(failed.is_err());
        assert!(!Individual::exists(&conn, &failed_item).unwrap());
        assert_eq!(
            get_literal_property(&conn, &session, "foundation:ingestionNextSequence")
                .unwrap()
                .as_deref(),
            Some("2")
        );
    }

    #[test]
    fn enqueue_is_idempotent_and_assigns_monotonic_sequences_per_conversation() {
        let mut conn = test_connection();
        let source = "foundation:Message_fixture";
        let session = stable_iri("IngestionSession", &["imap_email", "account:thread-42"]);
        let first_item = stable_iri("IngestionItem", &["imap_email", "account:message-1"]);
        let second_item = stable_iri("IngestionItem", &["imap_email", "account:message-2"]);

        assert!(enqueue_source_item(
            &mut conn,
            "imap_email",
            "account:thread-42",
            source,
            "account:message-1",
        )
        .unwrap());
        assert!(!enqueue_source_item(
            &mut conn,
            "imap_email",
            "account:thread-42",
            source,
            "account:message-1",
        )
        .unwrap());
        assert!(enqueue_source_item(
            &mut conn,
            "imap_email",
            "account:thread-42",
            source,
            "account:message-2",
        )
        .unwrap());

        let session_record = Individual::get(&conn, &session).unwrap().unwrap();
        assert_eq!(
            get_literal_property(&conn, &session, "foundation:ingestionNextSequence")
                .unwrap()
                .as_deref(),
            Some("3")
        );
        assert_eq!(
            get_literal_property(&conn, &session, "foundation:ingestionCursor")
                .unwrap()
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            get_literal_property(&conn, &first_item, "foundation:ingestionSequence")
                .unwrap()
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            get_literal_property(&conn, &second_item, "foundation:ingestionSequence")
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert!(session_record
            .properties
            .iter()
            .any(|(property, _)| property == "foundation:ingestionConversationKey"));
        assert_eq!(
            individuals_of_class(&conn, "foundation:IngestionSession").unwrap(),
            vec![session]
        );
        let mut expected_items = vec![first_item, second_item];
        expected_items.sort();
        assert_eq!(
            individuals_of_class(&conn, "foundation:IngestionItem").unwrap(),
            expected_items
        );
    }

    #[test]
    fn enqueue_sequence_matches_individual_projection_for_missing_invalid_and_multiple_values() {
        let mut conn = test_connection();
        let thread = "account:sequence-cases";
        let source = "foundation:Message_fixture";
        enqueue_source_item(&mut conn, "imap_email", thread, source, "case-initial").unwrap();
        let session = stable_iri("IngestionSession", &["imap_email", thread]);
        let property = "foundation:ingestionNextSequence";

        let cases = vec![
            vec![],
            vec![super::literal("invalid")],
            vec![super::integer_value(7)],
            vec![super::literal("2"), super::literal("12")],
            vec![crate::owl::Object::Number(4.0)],
        ];
        for (index, values) in cases.into_iter().enumerate() {
            if values.is_empty() {
                Individual::clear_property(&mut conn, &session, property, "test").unwrap();
            } else {
                Individual::new(&session)
                    .add_property(&mut conn, property, values, "test")
                    .unwrap();
            }
            let previous = Individual::get(&conn, &session).unwrap().unwrap();
            let expected = previous
                .properties
                .iter()
                .find(|(predicate, _)| predicate == property)
                .and_then(|(_, value)| super::object_string(value))
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(1);
            let key = format!("case-{index}");
            let item = stable_iri("IngestionItem", &["imap_email", &key]);
            assert!(enqueue_source_item(&mut conn, "imap_email", thread, source, &key).unwrap());
            assert_eq!(
                get_literal_property(&conn, &item, "foundation:ingestionSequence")
                    .unwrap()
                    .as_deref(),
                Some(expected.to_string().as_str())
            );
        }
    }

    #[test]
    fn enqueue_rollback_preserves_sequence_and_retry_assigns_it_once() {
        let mut conn = test_connection();
        let thread = "account:rollback-case";
        let source = "foundation:Message_fixture";
        enqueue_source_item(&mut conn, "imap_email", thread, source, "rollback-first").unwrap();
        let session = stable_iri("IngestionSession", &["imap_email", thread]);
        let item = stable_iri("IngestionItem", &["imap_email", "rollback-second"]);
        let result = crate::owl::with_transaction(&mut conn, |conn| {
            enqueue_source_item(conn, "imap_email", thread, source, "rollback-second")?;
            Err::<(), _>("forced rollback".to_string())
        });
        assert_eq!(result.unwrap_err(), "forced rollback");
        assert!(!Individual::exists(&conn, &item).unwrap());
        assert_eq!(
            get_literal_property(&conn, &session, "foundation:ingestionNextSequence")
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert!(
            enqueue_source_item(&mut conn, "imap_email", thread, source, "rollback-second")
                .unwrap()
        );
        assert!(
            !enqueue_source_item(&mut conn, "imap_email", thread, source, "rollback-second")
                .unwrap()
        );
        assert_eq!(
            get_literal_property(&conn, &item, "foundation:ingestionSequence")
                .unwrap()
                .as_deref(),
            Some("2")
        );
    }

    #[test]
    fn completed_source_revision_reopens_the_same_item_once_when_media_is_added() {
        use crate::owl::Object;

        let mut conn = test_connection();
        Property::new("foundation:content")
            .assert(
                &mut conn,
                PropertyType::DatatypeProperty,
                "Message Content",
                None,
                &["foundation:Message"],
                Some("xsd:string"),
                None,
                "test",
            )
            .unwrap();
        Class::new("foundation:AbstractContinuant")
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "Abstract Continuant",
                "category",
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:attachments")
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Attachments",
                None,
                &["foundation:Message"],
                Some("foundation:AbstractContinuant"),
                None,
                "test",
            )
            .unwrap();
        Individual::new("foundation:File_media_fixture")
            .assert(
                &mut conn,
                "foundation:AbstractContinuant",
                "Status media fixture",
                "attach_file",
                "test",
            )
            .unwrap();
        Individual::new("foundation:Message_fixture")
            .add_property(
                &mut conn,
                "foundation:content",
                vec![Object::Literal {
                    value: "Published update".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "test",
            )
            .unwrap();

        assert!(enqueue_source_item(
            &mut conn,
            "whatsapp_status",
            "status-key",
            "foundation:Message_fixture",
            "status-key",
        )
        .unwrap());
        let item_iri = stable_iri("IngestionItem", &["whatsapp_status", "status-key"]);
        let session_iri = stable_iri("IngestionSession", &["whatsapp_status", "status-key"]);
        let initial_revision =
            get_literal_property(&conn, &item_iri, "foundation:ingestionContentRevision")
                .unwrap()
                .unwrap();
        Individual::new(&item_iri)
            .add_property(
                &mut conn,
                "foundation:ingestionItemStatus",
                vec![Object::Literal {
                    value: "Completed".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "test",
            )
            .unwrap();
        Individual::new(&item_iri)
            .add_property(
                &mut conn,
                "foundation:ingestionSequence",
                vec![Object::Integer(1)],
                "test",
            )
            .unwrap();
        Individual::new(&session_iri)
            .add_property(
                &mut conn,
                "foundation:ingestionNextSequence",
                vec![Object::Integer(2)],
                "test",
            )
            .unwrap();
        Individual::new("foundation:Message_fixture")
            .add_property(
                &mut conn,
                "foundation:attachments",
                vec![Object::Iri("foundation:File_media_fixture".into())],
                "test",
            )
            .unwrap();

        assert!(enqueue_source_item(
            &mut conn,
            "whatsapp_status",
            "status-key",
            "foundation:Message_fixture",
            "status-key",
        )
        .unwrap());
        let items = individuals_of_class(&conn, "foundation:IngestionItem").unwrap();
        assert_eq!(items, vec![item_iri.clone()]);
        assert_eq!(
            get_literal_property(&conn, &item_iri, "foundation:ingestionItemStatus")
                .unwrap()
                .as_deref(),
            Some("Pending")
        );
        assert_eq!(
            get_literal_property(&conn, &item_iri, "foundation:ingestionSequence")
                .unwrap()
                .as_deref(),
            Some("2")
        );
        assert_ne!(
            get_literal_property(&conn, &item_iri, "foundation:ingestionContentRevision")
                .unwrap()
                .as_deref(),
            Some(initial_revision.as_str())
        );
        assert!(!enqueue_source_item(
            &mut conn,
            "whatsapp_status",
            "status-key",
            "foundation:Message_fixture",
            "status-key",
        )
        .unwrap());
        assert_eq!(
            get_literal_property(&conn, &session_iri, "foundation:ingestionNextSequence")
                .unwrap()
                .as_deref(),
            Some("3")
        );
    }

    pub(crate) fn whatsapp_test_connection() -> crate::owl::Connection {
        let mut conn = test_connection();
        Class::new("foundation:WidgetType").assert(
            &mut conn, ClassType::OwlClass, "Widget Type", "widgets", None, "test",
        ).unwrap();
        for (iri, kind, range) in [
            ("foundation:widgetTypeId", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:widgetSupportedClass", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:widgetDefaultWidth", PropertyType::DatatypeProperty, "xsd:decimal"),
            ("foundation:widgetDefaultHeight", PropertyType::DatatypeProperty, "xsd:decimal"),
            ("foundation:widgetUsageNote", PropertyType::DatatypeProperty, "xsd:string"),
        ] {
            Property::new(iri).assert(&mut conn, kind, iri, None, &["foundation:WidgetType"], Some(range),
                (range == "xsd:decimal").then_some("unit:Pixel"), "test").unwrap();
        }
        Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        for status in [
            "foundation:Status_1781300928585",
            "foundation:Status_1781300928559",
            "foundation:Status_1781300928612",
        ] {
            Individual::new(status)
                .assert_without_icon(&mut conn, "foundation:Status", status, "test")
                .unwrap();
        }
        Property::new("foundation:transformedInto").assert(
            &mut conn, PropertyType::ObjectProperty, "Transformed Into", None,
            &["owl:Thing"], Some("owl:Thing"), None, "test",
        ).unwrap();
        crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
        conn
    }

    #[test]
    fn publication_source_has_generic_context_without_fabricated_conversation() {
        let mut conn = whatsapp_test_connection();
        Individual::new("foundation:WhatsAppStatus_fixture")
            .assert_without_icon(
                &mut conn,
                "foundation:WhatsAppStatus",
                "Status de Ana",
                "test",
            )
            .unwrap();
        let descriptor = IngestionSourceDescriptor {
            source_kind: "whatsapp_status",
            source_type: "publication",
            source_key: "status-key-1",
            source_label: Some("Status de Ana"),
            source_entity: Some("foundation:WhatsAppStatus_fixture"),
            source_conversation: None,
        };
        assert!(enqueue_source_item_with_descriptor(
            &mut conn,
            &descriptor,
            "foundation:WhatsAppStatus_fixture",
            "status-key-1",
        )
        .unwrap());
        let session = stable_iri("IngestionSession", &["whatsapp_status", "status-key-1"]);
        let (source_iri, source_type, source_key, source_label) =
            source_context(&conn, &session).unwrap();
        assert_eq!(
            source_iri.as_deref(),
            Some("foundation:WhatsAppStatus_fixture")
        );
        assert_eq!(source_type.as_deref(), Some("publication"));
        assert_eq!(source_key.as_deref(), Some("status-key-1"));
        assert_eq!(source_label.as_deref(), Some("Status de Ana"));
        assert_eq!(
            get_literal_property(&conn, &session, "foundation:ingestionConversationKey").unwrap(),
            None
        );
        assert_eq!(
            get_literal_property(&conn, &session, "foundation:ingestionSourceType")
                .unwrap()
                .as_deref(),
            Some("publication")
        );
    }

    #[test]
    fn repeated_schema_sync_is_safe_for_existing_ontology() {
        let mut conn = test_connection();

        sync_schema(&mut conn).unwrap();
        sync_schema(&mut conn).unwrap();

        assert!(crate::owl::Class::exists(
            &conn,
            "foundation:IngestionSession"
        ));
        assert!(
            crate::owl::Property::get(&conn, "foundation:ingestionCursor")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn different_source_conversations_get_independent_ingestion_sessions() {
        let mut conn = test_connection();
        let first_session = stable_iri("IngestionSession", &["imap_email", "account:thread-100"]);
        let second_session = stable_iri("IngestionSession", &["imap_email", "account:thread-200"]);

        enqueue_source_item(
            &mut conn,
            "imap_email",
            "account:thread-100",
            "foundation:Message_fixture",
            "account:message-100",
        )
        .unwrap();
        enqueue_source_item(
            &mut conn,
            "imap_email",
            "account:thread-200",
            "foundation:Message_fixture",
            "account:message-200",
        )
        .unwrap();

        assert_ne!(first_session, second_session);
        assert!(Individual::get(&conn, &first_session).unwrap().is_some());
        assert!(Individual::get(&conn, &second_session).unwrap().is_some());
    }
}
