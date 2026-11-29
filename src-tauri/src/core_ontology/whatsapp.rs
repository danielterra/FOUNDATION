use crate::owl::{self, Class, ClassType, Connection, Object, Property, PropertyType, Triple};

pub const SESSION_IRI: &str = "foundation:WhatsAppSession_local";

const ORIGIN: &str = "core_ontology_sync";

fn sync_recovery_checkpoint_schema(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        for (iri, label, range, unit) in [
            ("foundation:whatsappRecoveryAnchorMessageId", "WhatsApp Recovery Anchor Message ID", "xsd:string", None),
            ("foundation:whatsappRecoveryAnchorTimestampMs", "WhatsApp Recovery Anchor Timestamp", "xsd:integer", Some("unit:MilliSEC")),
            ("foundation:whatsappRecoveryAnchorFromMe", "WhatsApp Recovery Anchor From Me", "xsd:boolean", None),
            ("foundation:whatsappRecoveryCheckpointState", "WhatsApp Recovery Checkpoint State", "xsd:string", None),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != PropertyType::DatatypeProperty || existing.domains != ["foundation:WhatsAppConversation"] || existing.ranges != [range] || unit.is_some_and(|unit| existing.unit.as_deref() != Some(unit)) {
                    return Err(format!("Incompatible recovery checkpoint property: {iri}"));
                }
            } else {
                Property::new(iri).assert(conn, PropertyType::DatatypeProperty, label, None,
                    &["foundation:WhatsAppConversation"], Some(range), unit, ORIGIN).map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, "foundation:WhatsAppConversation", iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}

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
            "foundation:WhatsAppStatus",
            "WhatsApp Status",
            "auto_awesome_motion",
            "Ephemeral publication shared through the WhatsApp status feed, with its author and original media.",
        ),
        (
            "foundation:WhatsAppGroupMembership",
            "WhatsApp Group Membership",
            "group",
            "A person membership in a WhatsApp group, including its group-specific display label.",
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

    sync_recovery_checkpoint_schema(conn)?;
    let mut migrate_message_relationships = false;
    for (iri, label, comment, domain, range, kind) in [
        ("foundation:whatsappSessionState", "WhatsApp Session State", "Current lifecycle state of the local WhatsApp connection.", "foundation:WhatsAppSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappSessionIngestionPaused", "WhatsApp Ingestion Paused", "Whether new WhatsApp messages and statuses are temporarily excluded from AI ingestion; source import continues.", "foundation:WhatsAppSession", "xsd:boolean", PropertyType::DatatypeProperty),
        ("foundation:whatsappSessionUpdatedAt", "WhatsApp Session Updated At", "Time of the latest session state transition.", "foundation:WhatsAppSession", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistorySyncState", "WhatsApp History Sync State", "Latest lifecycle state of WhatsApp history import.", "foundation:WhatsAppSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistorySyncPhase", "WhatsApp History Sync Phase", "Current phase of WhatsApp history synchronization or recovery.", "foundation:WhatsAppSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistorySyncProgress", "WhatsApp History Sync Progress", "Latest progress percentage reported by WhatsApp for history import.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryImportedCount", "WhatsApp History Imported Count", "Number of history messages persisted locally.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappOldestImportedMessageAt", "Mensagem importada mais antiga", "Oldest persisted WhatsApp message timestamp, maintained as a monotonic session projection for the hub.", "foundation:WhatsAppSession", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappSessionImportedMessageCount", "Mensagens importadas", "Count of unique locally persisted WhatsApp message entities, maintained incrementally for the hub.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryTotalCount", "WhatsApp History Total Count", "Number of history messages available for import.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryPendingCount", "WhatsApp History Pending Count", "Number of discovered history messages not yet confirmed as persisted.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryActiveConversationLabel", "WhatsApp History Active Conversation Label", "Friendly conversation label for the current history page.", "foundation:WhatsAppSession", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryActiveConversationDiscoveredCount", "WhatsApp History Active Conversation Discovered Count", "Unique messages discovered in the active conversation page.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappHistoryMediaFailures", "WhatsApp History Media Failures", "Number of media items that failed to download during history import.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappDataSchemaVersion", "WhatsApp Data Schema Version", "Version of the local WhatsApp ontology migration applied to imported records.", "foundation:WhatsAppSession", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappConversationKey", "WhatsApp Conversation Key", "Stable opaque conversation identifier received from WhatsApp.", "foundation:WhatsAppConversation", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappConversationLastActivity", "Última atividade", "Timestamp of the newest locally stored message in this conversation; used to order bounded hub pages.", "foundation:WhatsAppConversation", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappConversationSession", "WhatsApp Session Conversation", "Conversation included in the session hub index; supports bounded date-ordered hub pages.", "foundation:WhatsAppConversation", "foundation:WhatsAppSession", PropertyType::ObjectProperty),
        ("foundation:whatsappStatusMigrationCheckpoint", "WhatsApp Status Migration Checkpoint", "Durable snapshot and cursor used to migrate legacy Status feed wrappers in bounded pages.", "foundation:WhatsAppConversation", "xsd:string", PropertyType::DatatypeProperty),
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
        ("foundation:whatsappMessageEditedAt", "WhatsApp Message Edited At", "Latest accepted source edit timestamp for this message; used to ignore stale edit replays.", "foundation:WhatsAppMessage", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusKey", "WhatsApp Status Key", "Stable identifier for a publication in the WhatsApp status feed.", "foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusAuthor", "Autor do status", "Person who published this WhatsApp status.", "foundation:WhatsAppStatus", "foundation:Person", PropertyType::ObjectProperty),
        ("foundation:whatsappStatusContent", "Conteúdo do status", "Text accompanying the WhatsApp status publication.", "foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusPublishedAt", "Publicado em", "Timestamp at which the WhatsApp status was published.", "foundation:WhatsAppStatus", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusSession", "WhatsApp Session Status", "Status publication included in the session hub index; supports bounded date-ordered hub pages.", "foundation:WhatsAppStatus", "foundation:WhatsAppSession", PropertyType::ObjectProperty),
        ("foundation:whatsappStatusPayloadType", "WhatsApp Status Payload Type", "Top-level WhatsApp protobuf payload variant of this status.", "foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusMediaType", "WhatsApp Status Media Type", "Kind of media referenced by this status publication.", "foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusMediaStatus", "WhatsApp Status Media Status", "Download lifecycle for original media attached to this status.", "foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusMediaRetryAttempts", "WhatsApp Status Media Retry Attempts", "Number of durable media download attempts made for this status.", "foundation:WhatsAppStatus", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusMediaRetryAfter", "WhatsApp Status Media Retry After", "Earliest time at which a retryable status media download may be attempted again.", "foundation:WhatsAppStatus", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusRawPayload", "WhatsApp Status Raw Payload", "Locally preserved serialized protobuf payload for future inspection and reprocessing.", "foundation:WhatsAppStatus", "foundation:File", PropertyType::ObjectProperty),
        ("foundation:whatsappStatusAttachment", "WhatsApp Status Attachment", "Original media file received with this WhatsApp status.", "foundation:WhatsAppStatus", "foundation:File", PropertyType::ObjectProperty),
        ("foundation:whatsappGroupMembershipGroup", "Grupo WhatsApp", "Group that scopes this member identity and display label.", "foundation:WhatsAppGroupMembership", "foundation:WhatsAppConversation", PropertyType::ObjectProperty),
        ("foundation:whatsappGroupMembershipPerson", "Pessoa", "Person who participates in the group.", "foundation:WhatsAppGroupMembership", "foundation:Person", PropertyType::ObjectProperty),
        ("foundation:whatsappGroupMembershipDisplayName", "Nome exibido no grupo", "WhatsApp member label scoped to this group; it does not replace the person's global name.", "foundation:WhatsAppGroupMembership", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappGroupMembershipLabelUpdatedAt", "Nome do membro atualizado em", "Source timestamp used to ignore stale replays of WhatsApp group member label changes.", "foundation:WhatsAppGroupMembership", "xsd:dateTime", PropertyType::DatatypeProperty),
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
    if schema_version < 11 {
        set_schema_version(conn, 11)?;
    }
    if schema_version < 12 {
        set_schema_version(conn, 12)?;
    }
    if schema_version < 13 {
        let session_exists = crate::owl::Individual::get(conn, SESSION_IRI)
            .map_err(|error| error.to_string())?
            .is_some();
        if session_exists
            && owl::get_literal_property(
                conn,
                SESSION_IRI,
                "foundation:whatsappSessionIngestionPaused",
            )
            .map_err(|error| error.to_string())?
            .is_none()
        {
            crate::owl::Individual::new(SESSION_IRI)
                .add_property(
                    conn,
                    "foundation:whatsappSessionIngestionPaused",
                    vec![Object::Boolean(true)],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        set_schema_version(conn, 13)?;
    }
    if schema_version < 14
        && crate::owl::Individual::get(conn, SESSION_IRI)
            .map_err(|error| error.to_string())?
            .is_some()
    {
        backfill_whatsapp_hub_index(conn)?;
        set_schema_version(conn, 14)?;
    }
    if schema_version < 15
        && crate::owl::Individual::get(conn, SESSION_IRI)
            .map_err(|error| error.to_string())?
            .is_some()
    {
        backfill_oldest_imported_message_at(conn)?;
        set_schema_version(conn, 15)?;
    }
    if schema_version < 16
        && crate::owl::Individual::get(conn, SESSION_IRI)
            .map_err(|error| error.to_string())?
            .is_some()
    {
        backfill_imported_message_count(conn)?;
        set_schema_version(conn, 16)?;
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

pub fn backfill_whatsapp_hub_index(conn: &mut Connection) -> Result<(), String> {
    let snapshot_tx = owl::current_snapshot_tx(conn)?;
    let conversations = Class::get_instances(conn, "foundation:WhatsAppConversation")
        .map_err(|error| error.to_string())?;
    for conversation_iri in conversations {
        let current_session = owl::get_iri_property(
            conn,
            &conversation_iri,
            "foundation:whatsappConversationSession",
        )
        .map_err(|error| error.to_string())?;
        if current_session.as_deref() != Some(SESSION_IRI) {
            crate::owl::Individual::new(&conversation_iri)
                .add_property(
                    conn,
                    "foundation:whatsappConversationSession",
                    vec![Object::Iri(SESSION_IRI.into())],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        let latest = crate::owl::get_incoming_relation_page(
            conn,
            &conversation_iri,
            "foundation:whatsappMessageConversation",
            "foundation:WhatsAppMessage",
            "foundation:whatsappMessageTimestamp",
            "desc",
            None,
            Some(0),
            1,
            snapshot_tx,
        )
        .map_err(|error| error.to_string())?;
        if let Some((_, timestamp)) = latest.items.first() {
            let current = owl::get_literal_property(
                conn,
                &conversation_iri,
                "foundation:whatsappConversationLastActivity",
            )
            .map_err(|error| error.to_string())?;
            let candidate_time = chrono::DateTime::parse_from_rfc3339(timestamp)
                .map_err(|error| format!("Invalid message timestamp in hub index: {error}"))?;
            let is_newer = current
                .as_deref()
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .is_none_or(|current_time| candidate_time > current_time);
            if is_newer {
                crate::owl::Individual::new(&conversation_iri)
                    .add_property(
                        conn,
                        "foundation:whatsappConversationLastActivity",
                        vec![Object::DateTime(timestamp.clone())],
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
            }
        } else if owl::get_literal_property(
            conn,
            &conversation_iri,
            "foundation:whatsappConversationLastActivity",
        )
        .map_err(|error| error.to_string())?
        .is_none()
        {
            crate::owl::Individual::new(&conversation_iri)
                .add_property(
                    conn,
                    "foundation:whatsappConversationLastActivity",
                    vec![Object::DateTime("0001-01-01T00:00:00Z".into())],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    let statuses = Class::get_instances(conn, "foundation:WhatsAppStatus")
        .map_err(|error| error.to_string())?;
    for status_iri in statuses {
        let current_session =
            owl::get_iri_property(conn, &status_iri, "foundation:whatsappStatusSession")
                .map_err(|error| error.to_string())?;
        if current_session.as_deref() != Some(SESSION_IRI) {
            crate::owl::Individual::new(&status_iri)
                .add_property(
                    conn,
                    "foundation:whatsappStatusSession",
                    vec![Object::Iri(SESSION_IRI.into())],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn backfill_oldest_imported_message_at(conn: &mut Connection) -> Result<(), String> {
    let timestamps = owl::query_by_predicate(conn, "foundation:whatsappMessageTimestamp")
        .map_err(|error| error.to_string())?
        .triples;
    let oldest = timestamps
        .into_iter()
        .filter_map(|triple| triple.object.as_literal())
        .filter_map(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
        .min()
        .map(|value| value.to_rfc3339());
    if let Some(oldest) = oldest {
        update_oldest_imported_message_at(conn, &oldest)?;
    }
    Ok(())
}

fn backfill_imported_message_count(conn: &mut Connection) -> Result<(), String> {
    let count = Class::get_instances(conn, "foundation:WhatsAppMessage")
        .map_err(|error| error.to_string())?
        .len();
    crate::owl::Individual::new(SESSION_IRI)
        .add_property(
            conn,
            "foundation:whatsappSessionImportedMessageCount",
            vec![Object::Integer(count as i64)],
            ORIGIN,
        )
        .map_err(|error| error.to_string())
}

pub fn whatsapp_ingestion_paused(conn: &Connection) -> Result<bool, String> {
    Ok(owl::get_literal_property(
        conn,
        SESSION_IRI,
        "foundation:whatsappSessionIngestionPaused",
    )
    .map_err(|error| error.to_string())?
    .is_some_and(|value| value == "true" || value == "1"))
}

pub fn set_whatsapp_ingestion_paused(conn: &mut Connection, paused: bool) -> Result<(), String> {
    ensure_session(conn)?;
    crate::owl::Individual::new(SESSION_IRI)
        .add_property(
            conn,
            "foundation:whatsappSessionIngestionPaused",
            vec![Object::Boolean(paused)],
            ORIGIN,
        )
        .map_err(|error| error.to_string())
}

pub fn ensure_oldest_imported_message_at(
    conn: &mut Connection,
    candidate: &str,
) -> Result<(), String> {
    ensure_session(conn)?;
    update_oldest_imported_message_at(conn, candidate)
}

fn update_oldest_imported_message_at(conn: &mut Connection, candidate: &str) -> Result<(), String> {
    let candidate_time = chrono::DateTime::parse_from_rfc3339(candidate)
        .map_err(|error| format!("Invalid WhatsApp message timestamp: {error}"))?;
    let current = owl::get_literal_property(
        conn,
        SESSION_IRI,
        "foundation:whatsappOldestImportedMessageAt",
    )
    .map_err(|error| error.to_string())?;
    let is_older = current
        .as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .is_none_or(|current_time| candidate_time < current_time);
    if is_older {
        crate::owl::Individual::new(SESSION_IRI)
            .add_property(
                conn,
                "foundation:whatsappOldestImportedMessageAt",
                vec![Object::DateTime(candidate.to_string())],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn increment_imported_message_count(
    conn: &mut Connection,
    increment: usize,
) -> Result<(), String> {
    if increment == 0 {
        return Ok(());
    }
    ensure_session(conn)?;
    let current = owl::get_literal_property(
        conn,
        SESSION_IRI,
        "foundation:whatsappSessionImportedMessageCount",
    )
    .map_err(|error| error.to_string())?
    .and_then(|value| value.parse::<i64>().ok())
    .unwrap_or_default();
    crate::owl::Individual::new(SESSION_IRI)
        .add_property(
            conn,
            "foundation:whatsappSessionImportedMessageCount",
            vec![Object::Integer(current.saturating_add(increment as i64))],
            ORIGIN,
        )
        .map_err(|error| error.to_string())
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
) -> Result<
    (
        String,
        String,
        Option<u32>,
        usize,
        usize,
        usize,
        usize,
        Option<String>,
        usize,
    ),
    String,
> {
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
    let pending = read_history_count(conn, "foundation:whatsappHistoryPendingCount")?;
    let active_conversation_label = owl::get_literal_property(
        conn,
        SESSION_IRI,
        "foundation:whatsappHistoryActiveConversationLabel",
    )
    .map_err(|error| error.to_string())?
    .filter(|label| !label.trim().is_empty());
    let active_conversation_discovered_count = read_history_count(
        conn,
        "foundation:whatsappHistoryActiveConversationDiscoveredCount",
    )?;
    Ok((
        state,
        phase,
        progress,
        imported,
        total,
        failures,
        pending,
        active_conversation_label,
        active_conversation_discovered_count,
    ))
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
    pending_count: usize,
    active_conversation_label: Option<String>,
    active_conversation_discovered_count: usize,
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
            "foundation:whatsappHistoryPendingCount",
            pending_count.to_string(),
            "xsd:integer",
        ),
        (
            "foundation:whatsappHistoryActiveConversationLabel",
            active_conversation_label.unwrap_or_default(),
            "xsd:string",
        ),
        (
            "foundation:whatsappHistoryActiveConversationDiscoveredCount",
            active_conversation_discovered_count.to_string(),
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

pub fn ensure_session(conn: &mut Connection) -> Result<(), String> {
    let exists = crate::owl::Individual::exists(conn, SESSION_IRI)
        .map_err(|error| error.to_string())?;
    if !exists {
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
        session
            .add_property(
                conn,
                "foundation:whatsappSessionIngestionPaused",
                vec![Object::Boolean(true)],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    if owl::get_literal_property(
        conn,
        SESSION_IRI,
        "foundation:whatsappSessionIngestionPaused",
    )
    .map_err(|error| error.to_string())?
    .is_none()
    {
        crate::owl::Individual::new(SESSION_IRI)
            .add_property(
                conn,
                "foundation:whatsappSessionIngestionPaused",
                vec![Object::Boolean(true)],
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
    }
    let schema_version =
        owl::get_literal_property(conn, SESSION_IRI, "foundation:whatsappDataSchemaVersion")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or_default();
    if schema_version < 14 {
        backfill_whatsapp_hub_index(conn)?;
        set_schema_version(conn, 14)?;
    }
    if schema_version < 15 {
        backfill_oldest_imported_message_at(conn)?;
        set_schema_version(conn, 15)?;
    }
    if schema_version < 16 {
        backfill_imported_message_count(conn)?;
        set_schema_version(conn, 16)?;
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
    fn checkpoint_schema_sync_preserves_other_restrictions_and_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(&directory.path().join("schema.sqlite")).unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus").assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test").unwrap();
        sync_schema(&mut conn).unwrap();
        owl::cardinality::add_class_max_cardinality(&mut conn, "foundation:WhatsAppConversation", "foundation:whatsappConversationKey", 1, ORIGIN).unwrap();
        fn facts(conn: &Connection) -> Vec<String> {
            let mut result = Vec::new();
            let links = owl::query_by_entity_predicate(conn, "foundation:WhatsAppConversation", "rdfs:subClassOf").unwrap();
            for link in links.triples {
                result.push(format!("link:{:?}", link.object));
                if let Some(node) = link.object.as_iri().filter(|iri| iri.starts_with("_:")) {
                    for fact in owl::query_by_entity(conn, node).unwrap().triples {
                        result.push(format!("{node}:{}:{:?}", fact.predicate, fact.object));
                    }
                }
            }
            result.sort(); result
        }
        let before = facts(&conn);
        sync_recovery_checkpoint_schema(&mut conn).unwrap();
        assert_eq!(facts(&conn), before);
        sync_recovery_checkpoint_schema(&mut conn).unwrap();
        assert_eq!(facts(&conn), before);
        let restrictions = owl::cardinality::get_class_cardinality_restrictions(&conn, "foundation:WhatsAppConversation").unwrap();
        for iri in ["foundation:whatsappRecoveryAnchorMessageId", "foundation:whatsappRecoveryAnchorTimestampMs", "foundation:whatsappRecoveryAnchorFromMe", "foundation:whatsappRecoveryCheckpointState"] {
            assert!(restrictions.iter().any(|r| r.property_iri == iri && r.max == Some(1)));
        }
    }

    #[test]
    fn ensure_session_matches_legacy_existence_for_partial_and_retracted_subject() {
        const CHILD_ENV: &str = "FOUNDATION_SESSION_EXISTS_TEST_DIR";
        let data_dir = dirs::data_local_dir().expect("fixture requires an isolated app-data directory");
        if let Ok(dir) = std::env::var(CHILD_ENV) {
            let namespace = format!("foundation-test-session-exists-{}", std::process::id());
            foundation_core::paths::configure("Foundation Test", "fixture.db", &namespace);
            assert_eq!(foundation_core::paths::app_namespace(), namespace);
            foundation_core::paths::set_foundation_dir(std::path::PathBuf::from(dir));
        } else {
            let directory = tempfile::tempdir().expect("isolated child paths");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("core_ontology::whatsapp::tests::ensure_session_matches_legacy_existence_for_partial_and_retracted_subject")
                .arg("--nocapture")
                .env(CHILD_ENV, directory.path())
                .spawn()
                .expect("start isolated fixture process");
            let namespace = format!("foundation-test-session-exists-{}", child.id());
            let status = child.wait().expect("wait for isolated fixture process");
            let index_dir = data_dir.join(namespace);
            if index_dir.exists() {
                std::fs::remove_dir_all(index_dir).expect("remove isolated search index");
            }
            assert!(status.success(), "isolated fixture process failed");
            return;
        }
        let directory = tempfile::tempdir().expect("temporary ontology directory");
        let database = directory.path().join("session-existence.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&database).expect("initialize fixture");
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .expect("seed active status");
        sync_schema(&mut conn).expect("install WhatsApp schema");
        if crate::owl::Individual::get(&conn, SESSION_IRI).unwrap().is_some() {
            crate::owl::Individual::retract(&mut conn, SESSION_IRI, ORIGIN).unwrap();
        }
        let partial = crate::owl::Triple::new(
            SESSION_IRI,
            "rdfs:label",
            Object::Literal { value: "Partial session".into(), datatype: Some("xsd:string".into()), language: None },
        );
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[partial.clone()], ORIGIN).unwrap();
        assert!(crate::owl::Individual::get(&conn, SESSION_IRI).unwrap().is_some());
        assert!(crate::owl::Individual::exists(&conn, SESSION_IRI).unwrap());
        assert!(ensure_session(&mut conn).is_err());
        assert!(crate::owl::query_by_entity_predicate(&conn, SESSION_IRI, "rdf:type").unwrap().triples.is_empty(), "partial subject must not be recreated");
        crate::owl::retract_raw_triples(&mut conn, &[partial], ORIGIN).unwrap();
        assert!(!crate::owl::Individual::exists(&conn, SESSION_IRI).unwrap());
        ensure_session(&mut conn).expect("recreate fully retracted session");
        assert!(crate::owl::Individual::get(&conn, SESSION_IRI).unwrap().is_some());
    }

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
    fn session_migration_backfills_oldest_message_without_recursing() {
        let directory = tempfile::tempdir().expect("temporary ontology directory");
        let database = directory.path().join("whatsapp-session-migration.sqlite");
        let mut conn =
            foundation_core::eavto::initialize_db(&database).expect("initialize ontology fixture");
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .expect("seed active status");
        sync_schema(&mut conn).expect("install WhatsApp schema");
        crate::owl::Individual::new(SESSION_IRI)
            .assert_without_icon(
                &mut conn,
                "foundation:WhatsAppSession",
                "WhatsApp Web",
                ORIGIN,
            )
            .expect("seed legacy session");
        crate::owl::Individual::new(SESSION_IRI)
            .add_property(
                &mut conn,
                "foundation:hasStatus",
                vec![Object::Iri("foundation:TestActiveStatus".into())],
                ORIGIN,
            )
            .expect("add session status");
        crate::owl::Individual::new(SESSION_IRI)
            .add_property(
                &mut conn,
                "foundation:whatsappDataSchemaVersion",
                vec![Object::Integer(14)],
                ORIGIN,
            )
            .expect("set legacy schema version");
        crate::owl::Individual::new("foundation:TestWhatsAppMessage")
            .assert_without_icon(
                &mut conn,
                "foundation:WhatsAppMessage",
                "Test message",
                ORIGIN,
            )
            .expect("seed existing WhatsApp message");
        crate::owl::Individual::new("foundation:TestWhatsAppMessage")
            .add_property(
                &mut conn,
                "foundation:whatsappMessageTimestamp",
                vec![Object::DateTime("2024-04-15T10:00:00Z".into())],
                ORIGIN,
            )
            .expect("set message timestamp");

        ensure_session(&mut conn).expect("upgrade legacy session without recursion");
        ensure_session(&mut conn).expect("rerun the upgraded session migration idempotently");

        assert_eq!(
            owl::get_literal_property(
                &conn,
                SESSION_IRI,
                "foundation:whatsappOldestImportedMessageAt"
            )
            .expect("read oldest imported timestamp")
            .as_deref(),
            Some("2024-04-15T10:00:00+00:00")
        );
        assert_eq!(
            owl::get_literal_property(&conn, SESSION_IRI, "foundation:whatsappDataSchemaVersion")
                .expect("read upgraded schema version")
                .as_deref(),
            Some("16")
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

        set_history_sync_snapshot(
            &mut conn,
            "processing",
            "initial_sync",
            Some(42),
            210,
            500,
            2,
            7,
            Some("Família".into()),
            12,
        )
        .expect("persist progress snapshot");

        assert_eq!(
            history_sync_snapshot(&conn).expect("read progress snapshot"),
            (
                "processing".to_string(),
                "initial_sync".to_string(),
                Some(42),
                210,
                500,
                2,
                7,
                Some("Família".into()),
                12,
            )
        );
    }

    #[test]
    fn history_sync_snapshot_defaults_new_fields_for_existing_sessions() {
        let directory = tempfile::tempdir().expect("temporary ontology directory");
        let database = directory.path().join("whatsapp-legacy-progress.sqlite");
        let mut conn =
            foundation_core::eavto::initialize_db(&database).expect("initialize ontology fixture");
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .expect("seed active status");
        sync_schema(&mut conn).expect("install WhatsApp schema");

        assert_eq!(
            history_sync_snapshot(&conn).expect("read legacy progress snapshot"),
            (
                "idle".to_string(),
                "idle".to_string(),
                None,
                0,
                0,
                0,
                0,
                None,
                0,
            )
        );
    }
}
