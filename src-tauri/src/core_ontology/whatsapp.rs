use crate::owl::{self, Class, ClassType, Connection, Object, Property, PropertyType, Triple};

pub const SESSION_IRI: &str = "foundation:WhatsAppSession_local";

const ORIGIN: &str = "core_ontology_sync";

pub fn sync_schema(conn: &mut Connection) -> Result<(), String> {
    for (iri, label, icon, comment) in [
        (
            "foundation:WhatsAppSession",
            "WhatsApp Session",
            "chat",
            "Local WhatsApp Web pairing and synchronization session.",
        ),
        (
            "foundation:WhatsAppConversation",
            "WhatsApp Conversation",
            "forum",
            "Conversation received through the paired WhatsApp Web account.",
        ),
        (
            "foundation:WhatsAppMessage",
            "WhatsApp Message",
            "chat_bubble",
            "Received WhatsApp message stored as content with conversation provenance.",
        ),
        (
            "foundation:WhatsAppStorageRecord",
            "WhatsApp Protocol Store Record",
            "lock",
            "Opaque local protocol state required to restore the WhatsApp Web session.",
        ),
    ] {
        if !Class::exists(conn, iri) {
            Class::new(iri)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    label,
                    icon,
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
            let _ = comment;
        }
    }

    let mut migrate_message_relationships = false;
    for (iri, label, comment, domain, range, kind) in [
        ("foundation:whatsappSessionState", "WhatsApp Session State", "Current lifecycle state of the local WhatsApp connection.", "foundation:WhatsAppSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappSessionUpdatedAt", "WhatsApp Session Updated At", "Time of the latest session state transition.", "foundation:WhatsAppSession", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistorySyncState", "WhatsApp History Sync State", "Latest lifecycle state of WhatsApp history import.", "foundation:WhatsAppSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistorySyncPhase", "WhatsApp History Sync Phase", "Current phase of WhatsApp history synchronization or recovery.", "foundation:WhatsAppSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistorySyncProgress", "WhatsApp History Sync Progress", "Latest progress percentage reported by WhatsApp for history import.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryImportedCount", "WhatsApp History Imported Count", "Number of history messages persisted locally.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryTotalCount", "WhatsApp History Total Count", "Number of history messages available for import.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryMediaFailures", "WhatsApp History Media Failures", "Number of media items that failed to download during history import.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappDataSchemaVersion", "WhatsApp Data Schema Version", "Version of the local WhatsApp ontology migration applied to imported records.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappConversationKey", "WhatsApp Conversation Key", "Stable opaque conversation identifier received from WhatsApp.", "foundation:WhatsAppConversation", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryCoverageState", "WhatsApp History Coverage State", "Durable local coverage state for the history available in this conversation.", "foundation:WhatsAppConversation", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryEndType", "WhatsApp History End Type", "Latest end-of-history signal reported by the linked WhatsApp primary device.", "foundation:WhatsAppConversation", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:profileImage", "Imagem de perfil", "Locally stored WhatsApp profile image for a person or conversation, when available.", "foundation:Person|foundation:WhatsAppConversation", "foundation:File", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageKey", "WhatsApp Message Key", "Stable message identifier scoped by conversation and participant.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageContent", "WhatsApp Message Content", "Text content received in the WhatsApp message.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageSender", "Remetente", "Person who authored the WhatsApp message.", "foundation:WhatsAppMessage", "foundation:Person", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageRecipient", "Destinatário", "Person or group conversation that received the WhatsApp message.", "foundation:WhatsAppMessage", "owl:Thing", PropertyType::ObjectProperty),
        ("foundation:whatsappParticipantKey", "WhatsApp Participant Key", "Stable source identifier used to match this person to the WhatsApp participant; never use as the displayed name.", "foundation:Person", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageTimestamp", "WhatsApp Message Timestamp", "Message event time reported by WhatsApp.", "foundation:WhatsAppMessage", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaType", "WhatsApp Message Media Type", "Kind of media referenced by the received message, without persisting transport credentials.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaStatus", "WhatsApp Message Media Status", "Download lifecycle for the original media attached to a WhatsApp message.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaRetryAttempts", "WhatsApp Message Media Retry Attempts", "Number of durable media download attempts made for this message.", "foundation:WhatsAppMessage", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaRetryAfter", "WhatsApp Message Media Retry After", "Earliest time at which a retryable media download may be attempted again.", "foundation:WhatsAppMessage", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessagePayloadType", "WhatsApp Message Payload Type", "Top-level WhatsApp protobuf payload variant as received; distinct from media type.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageExtractionStatus", "WhatsApp Message Extraction Status", "Whether message content is available, pending extraction, unsupported, unavailable, or a protocol control event.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageRawPayload", "WhatsApp Message Raw Payload", "Locally preserved serialized protobuf payload for future inspection and reprocessing.", "foundation:WhatsAppMessage", "foundation:File", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageAttachment", "WhatsApp Message Attachment", "Original media file received with this WhatsApp message.", "foundation:WhatsAppMessage", "foundation:File", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageConversation", "WhatsApp Message Conversation", "Conversation that contains the received message.", "foundation:WhatsAppMessage", "foundation:WhatsAppConversation", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageOrigin", "WhatsApp Message Origin", "Whether the message arrived from history synchronization or the live stream.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStoragePayload", "WhatsApp Protocol Payload", "Serialized protocol state stored locally for session restoration.", "foundation:WhatsAppStorageRecord", "xsd:string", PropertyType::DatatypeProperty),
    ] {
        let existing = Property::get(conn, iri).map_err(|error| error.to_string())?;
        if iri == "foundation:whatsappMessageSender"
            && existing
                .as_ref()
                .is_none_or(|property| property.property_type != PropertyType::ObjectProperty)
        {
            migrate_message_relationships = true;
        }
        if iri == "foundation:whatsappMessageRecipient"
            && existing
                .as_ref()
                .is_none_or(|property| property.property_type != PropertyType::ObjectProperty)
        {
            migrate_message_relationships = true;
        }
        if let Some(existing) = existing.as_ref() {
            if iri == "foundation:whatsappMessageSender"
                && existing.property_type != PropertyType::ObjectProperty
            {
                let old_schema = owl::query_by_entity(conn, iri)
                    .map_err(|error| error.to_string())?
                    .triples;
                owl::retract_raw_triples(conn, &old_schema, ORIGIN)
                    .map_err(|error| error.to_string())?;
            }
        }
        let needs_assert = Property::get(conn, iri)
            .map_err(|error| error.to_string())?
            .is_none();
        if needs_assert {
            let domains = domain.split('|').collect::<Vec<_>>();
            Property::new(iri).assert(
                conn,
                kind,
                label,
                Some(comment),
                &domains,
                Some(range),
                (range == "xsd:integer").then_some("unit:Count"),
                ORIGIN,
            )
                .map_err(|error| error.to_string())?;
        } else if range == "xsd:integer"
            && owl::get_iri_property(conn, iri, "qudt:unit")
                .map_err(|error| error.to_string())?
                .is_none()
        {
            owl::assert_raw_triples_with_tx(
                conn,
                &[Triple::new(iri, "qudt:unit", Object::Iri("unit:Count".into()))],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        }
    }

    let schema_version =
        owl::get_literal_property(conn, SESSION_IRI, "foundation:whatsappDataSchemaVersion")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or_default();
    if migrate_message_relationships || schema_version < 3 {
        crate::whatsapp_store::migrate_legacy_message_senders(conn)?;
        if Class::exists(conn, "foundation:WhatsAppSession")
            && crate::owl::Individual::get(conn, SESSION_IRI)
                .map_err(|error| error.to_string())?
                .is_some()
        {
            crate::owl::Individual::new(SESSION_IRI)
                .add_property(
                    conn,
                    "foundation:whatsappDataSchemaVersion",
                    vec![Object::Literal {
                        value: "3".to_string(),
                        datatype: Some("xsd:integer".into()),
                        language: None,
                    }],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    if schema_version < 4 {
        set_schema_version(conn, 4)?;
    }
    if schema_version < 5 {
        set_schema_version(conn, 5)?;
    }
    if schema_version < 6 {
        set_schema_version(conn, 6)?;
    }
    if schema_version < 7 {
        crate::whatsapp_store::migrate_legacy_message_payload_states(conn)?;
        set_schema_version(conn, 7)?;
    }
    if schema_version < 8 {
        crate::whatsapp_store::remove_redundant_conversation_message_links(conn)?;
        let redundant_property_schema =
            owl::query_by_entity(conn, "foundation:whatsappConversationMessages")
                .map_err(|error| error.to_string())?
                .triples;
        if !redundant_property_schema.is_empty() {
            owl::retract_raw_triples(conn, &redundant_property_schema, ORIGIN)
                .map_err(|error| error.to_string())?;
        }
        set_schema_version(conn, 8)?;
    }
    if schema_version < 9 {
        crate::whatsapp_store::migrate_legacy_message_payload_states(conn)?;
        set_schema_version(conn, 9)?;
    }
    if schema_version < 10 {
        set_schema_version(conn, 10)?;
    }

    // Protocol credentials are opaque session secrets. Mark the ontology
    // property so Inspector and AI-facing entity reads mask its value.
    let secret_marker_exists =
        owl::get_all_current_triples(conn, "foundation:whatsappStoragePayload")
            .map_err(|error| error.to_string())?
            .iter()
            .any(|triple| {
                triple.predicate == "foundation:isSecret"
                    && matches!(triple.object, Object::Boolean(true))
            });
    if !secret_marker_exists {
        owl::assert_raw_triples_with_tx(
            conn,
            &[Triple::new(
                "foundation:whatsappStoragePayload",
                "foundation:isSecret",
                Object::Boolean(true),
            )],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    }
    crate::whatsapp_store::migrate_interrupted_media_attempts(conn)?;
    Ok(())
}

fn set_schema_version(conn: &mut Connection, version: u32) -> Result<(), String> {
    if crate::owl::Individual::get(conn, SESSION_IRI)
        .map_err(|error| error.to_string())?
        .is_some()
    {
        crate::owl::Individual::new(SESSION_IRI)
            .add_property(
                conn,
                "foundation:whatsappDataSchemaVersion",
                vec![Object::Literal {
                    value: version.to_string(),
                    datatype: Some("xsd:integer".into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn history_sync_snapshot(
    conn: &Connection,
) -> Result<(String, String, Option<u32>, usize, usize, usize), String> {
    let state = owl::get_literal_property(conn, SESSION_IRI, "foundation:whatsappHistorySyncState")
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| "idle".to_string());
    let progress =
        owl::get_literal_property(conn, SESSION_IRI, "foundation:whatsappHistorySyncProgress")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.parse::<u32>().ok());
    let phase = owl::get_literal_property(conn, SESSION_IRI, "foundation:whatsappHistorySyncPhase")
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| "idle".to_string());
    let imported = read_history_count(conn, "foundation:whatsappHistoryImportedCount")?;
    let total = read_history_count(conn, "foundation:whatsappHistoryTotalCount")?;
    let failures = read_history_count(conn, "foundation:whatsappHistoryMediaFailures")?;
    Ok((state, phase, progress, imported, total, failures))
}

fn read_history_count(conn: &Connection, property: &str) -> Result<usize, String> {
    Ok(owl::get_literal_property(conn, SESSION_IRI, property)
        .map_err(|error| error.to_string())?
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or_default())
}

pub fn set_history_sync_snapshot(
    conn: &mut Connection,
    state: &str,
    phase: &str,
    progress: Option<u32>,
    imported_count: usize,
    total_count: usize,
    media_failures: usize,
) -> Result<(), String> {
    ensure_session(conn)?;
    for (property, value, datatype) in [
        (
            "foundation:whatsappHistorySyncState",
            state.to_string(),
            "xsd:string",
        ),
        (
            "foundation:whatsappHistorySyncPhase",
            phase.to_string(),
            "xsd:string",
        ),
        (
            "foundation:whatsappHistorySyncProgress",
            progress.map(|value| value.to_string()).unwrap_or_default(),
            "xsd:integer",
        ),
        (
            "foundation:whatsappHistoryImportedCount",
            imported_count.to_string(),
            "xsd:integer",
        ),
        (
            "foundation:whatsappHistoryTotalCount",
            total_count.to_string(),
            "xsd:integer",
        ),
        (
            "foundation:whatsappHistoryMediaFailures",
            media_failures.to_string(),
            "xsd:integer",
        ),
    ] {
        if property.ends_with("Progress") && progress.is_none() {
            continue;
        }
        crate::owl::Individual::new(SESSION_IRI)
            .add_property(
                conn,
                property,
                vec![Object::Literal {
                    value,
                    datatype: Some(datatype.into()),
                    language: None,
                }],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn ensure_session(conn: &mut Connection) -> Result<(), String> {
    if crate::owl::Individual::get(conn, SESSION_IRI)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        let session = crate::owl::Individual::new(SESSION_IRI);
        session
            .assert_without_icon(conn, "foundation:WhatsAppSession", "WhatsApp Web", ORIGIN)
            .map_err(|error| error.to_string())?;
        let active = crate::core_ontology::status::resolve_active_status(conn)?;
        session
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri(active)],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn set_session_state(conn: &mut Connection, state: &str) -> Result<(), String> {
    let session = crate::owl::Individual::new(SESSION_IRI);
    if crate::owl::Individual::get(conn, SESSION_IRI)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        session
            .assert_without_icon(conn, "foundation:WhatsAppSession", "WhatsApp Web", ORIGIN)
            .map_err(|error| error.to_string())?;
        let active = crate::core_ontology::status::resolve_active_status(conn)?;
        session
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![crate::owl::Object::Iri(active)],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    let now = chrono::Utc::now().to_rfc3339();
    session
        .add_property(
            conn,
            "foundation:whatsappSessionState",
            vec![crate::owl::Object::Literal {
                value: state.to_string(),
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    session
        .add_property(
            conn,
            "foundation:whatsappSessionUpdatedAt",
            vec![crate::owl::Object::Literal {
                value: now,
                datatype: Some("xsd:dateTime".into()),
                language: None,
            }],
            ORIGIN,
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn session_state(conn: &Connection) -> Result<Option<String>, String> {
    let state = owl::get_all_current_triples(conn, SESSION_IRI)
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|triple| triple.predicate == "foundation:whatsappSessionState")
        .and_then(|triple| triple.object.as_literal());
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_payload_is_registered_as_secret_and_sync_is_idempotent() {
        let directory = tempfile::tempdir().expect("temporary ontology directory");
        let database = directory.path().join("whatsapp-schema.sqlite");
        let mut conn =
            foundation_core::eavto::initialize_db(&database).expect("initialize ontology fixture");
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .expect("seed active status for isolated ontology fixture");

        sync_schema(&mut conn).expect("install WhatsApp schema");
        sync_schema(&mut conn).expect("repeat WhatsApp schema sync");

        let secret_properties =
            crate::core_ontology::property_configuration::secret_property_iris(&conn)
                .expect("read secret property configuration");
        assert!(secret_properties.contains("foundation:whatsappStoragePayload"));

        let markers = owl::get_all_current_triples(&conn, "foundation:whatsappStoragePayload")
            .expect("read WhatsApp payload metadata")
            .into_iter()
            .filter(|triple| triple.predicate == "foundation:isSecret")
            .count();
        assert_eq!(
            markers, 1,
            "schema sync must not duplicate the secret marker"
        );
    }

    #[test]
    fn history_sync_progress_round_trips_through_the_ontology() {
        let directory = tempfile::tempdir().expect("temporary ontology directory");
        let database = directory.path().join("whatsapp-progress.sqlite");
        let mut conn =
            foundation_core::eavto::initialize_db(&database).expect("initialize ontology fixture");
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .expect("seed active status");
        sync_schema(&mut conn).expect("install WhatsApp schema");

        set_history_sync_snapshot(&mut conn, "processing", "initial_sync", Some(42), 210, 500, 2)
            .expect("persist progress snapshot");

        assert_eq!(
            history_sync_snapshot(&conn).expect("read progress snapshot"),
            ("processing".to_string(), "initial_sync".to_string(), Some(42), 210, 500, 2)
        );
    }
}
