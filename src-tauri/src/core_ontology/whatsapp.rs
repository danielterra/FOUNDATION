use crate::owl::{self, Class, ClassType, Connection, Object, Property, PropertyType, Triple};

pub const SESSION_IRI: &str = "foundation:WhatsAppSession_local";
pub(crate) const PROTOCOL_RECORD_CLASS: &str = "foundation:WhatsAppStorageRecord";
pub(crate) const PROTOCOL_PAYLOAD_PROPERTY: &str = "foundation:whatsappStoragePayload";

pub(crate) fn is_internal_payload_property(iri: &str) -> bool {
    iri == PROTOCOL_PAYLOAD_PROPERTY
}

const ORIGIN: &str = "core_ontology_sync";
const IMPORTED_COUNT: &str = "foundation:whatsappImportScopeImportedMessageCount";
const PENDING_COUNT: &str = "foundation:whatsappImportScopePendingMessageCount";
const IMPORTED_COUNT_AGGREGATION: &str = "CONTAR({{foundation:whatsappRawEventScope}}) FILTER {\"filters\":[{\"propertyIri\":\"foundation:whatsappRawEventKind\",\"operator\":\"eq\",\"value\":\"message\"},{\"propertyIri\":\"foundation:transformedInto\",\"operator\":\"exists\"}]}";
const PENDING_COUNT_AGGREGATION: &str = "CONTAR({{foundation:whatsappRawEventScope}}) FILTER {\"filters\":[{\"propertyIri\":\"foundation:whatsappRawEventKind\",\"operator\":\"eq\",\"value\":\"message\"},{\"propertyIri\":\"foundation:transformedInto\",\"operator\":\"not_exists\"},{\"propertyIri\":\"foundation:hasStatus\",\"operator\":\"neq\",\"value\":\"foundation:Status_1781300928612\"}]}";
pub const CONVERSATION_RECOVERING_MESSAGES_STATUS: &str =
    "foundation:WhatsAppConversationRecoveringMessages";

// @ac foundation:AcceptanceCriterion_1798422123972
fn has_direct_schema_parent(conn: &Connection, class: &str, parent: &str) -> Result<bool, String> {
    // Startup runs on the writer. Read only the structural fact needed for
    // validation, even when the class has many RAW or protocol instances.
    let parents = owl::get_all_iri_properties(conn, class, "rdfs:subClassOf")
        .map_err(|error| error.to_string())?;
    Ok(parents.iter().any(|current| current == parent))
}

fn sync_import_scope_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppImportScope";
    const PARENT: &str = "foundation:AbstractContinuant";
    const KIND: &str = "foundation:whatsappImportScopeKind";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible import scope class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Import Scope",
                    "lock",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        if let Some(existing) = Property::get(conn, KIND).map_err(|e| e.to_string())? {
            if existing.property_type != PropertyType::DatatypeProperty
                || existing.domains != [CLASS]
                || existing.ranges != ["xsd:string"]
                || existing.unit.is_some()
            {
                return Err("Incompatible import scope kind".into());
            }
        } else {
            Property::new(KIND)
                .assert(
                    conn,
                    PropertyType::DatatypeProperty,
                    KIND,
                    None,
                    &[CLASS],
                    Some("xsd:string"),
                    None,
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for property in [KIND] {
            owl::cardinality::add_class_min_cardinality(conn, CLASS, property, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            owl::cardinality::add_class_max_cardinality(conn, CLASS, property, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        let mut statuses = owl::get_all_iri_properties(conn, CLASS, "foundation:allowedStatus")
            .map_err(|e| e.to_string())?;
        if !statuses.iter().any(|status| status == "foundation:Pending") {
            statuses.push("foundation:Pending".into());
            let refs: Vec<&str> = statuses.iter().map(String::as_str).collect();
            owl::replace_all_property_iris(conn, CLASS, "foundation:allowedStatus", &refs, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}

fn sync_import_scope_calculated_properties(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppImportScope";
    for (iri, label, formula) in [
        (
            IMPORTED_COUNT,
            "Imported WhatsApp Message Count",
            IMPORTED_COUNT_AGGREGATION,
        ),
        (
            PENDING_COUNT,
            "Pending WhatsApp Message Count",
            PENDING_COUNT_AGGREGATION,
        ),
    ] {
        if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
            if existing.property_type != PropertyType::DatatypeProperty
                || existing.domains != [CLASS]
                || existing.ranges != ["xsd:integer"]
                || existing.unit.as_deref() != Some("unit:Count")
            {
                return Err(format!(
                    "Incompatible WhatsApp calculated count property: {iri}"
                ));
            }
        } else {
            Property::new(iri)
                .assert(
                    conn,
                    PropertyType::DatatypeProperty,
                    label,
                    None,
                    &[CLASS],
                    Some("xsd:integer"),
                    Some("unit:Count"),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        crate::owl::aggregation::validate_aggregation(formula)
            .map_err(|error| error.to_string())?;
        crate::owl::aggregation::validate_aggregation_references(conn, formula)
            .map_err(|error| error.to_string())?;
        // @story foundation:UserStory_1798821765772
        // @ac foundation:AcceptanceCriterion_1798821765888
        // @ac foundation:AcceptanceCriterion_1798821765897
        if super::defer_calculated_count_seeds() {
            continue;
        }
        if Property::get(conn, iri)
            .map_err(|e| e.to_string())?
            .and_then(|property| property.aggregation)
            .as_deref()
            != Some(formula)
        {
            crate::owl::assert_raw_triples_with_tx(
                conn,
                &[Triple::new(
                    iri,
                    "foundation:aggregation",
                    Object::Literal {
                        value: formula.to_string(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                )],
                ORIGIN,
            )
            .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn sync_raw_event_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppRawEvent";
    const PARENT: &str = "foundation:RawDataRecord";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible RAW event class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Raw Event",
                    "data_object",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        let mut statuses = owl::get_all_iri_properties(conn, CLASS, "foundation:allowedStatus")
            .map_err(|e| e.to_string())?;
        let mut changed = false;
        for status in [
            "foundation:Pending",
            "foundation:Status_1781300928585",
            "foundation:Status_1781300928559",
            "foundation:Status_1781300928612",
        ] {
            if !statuses.iter().any(|value| value == status) {
                statuses.push(status.to_string());
                changed = true;
            }
        }
        if changed {
            let refs: Vec<&str> = statuses.iter().map(String::as_str).collect();
            owl::replace_all_property_iris(conn, CLASS, "foundation:allowedStatus", &refs, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        for (iri, range, kind, required) in [
            (
                "foundation:whatsappRawEventSourceRecord",
                PARENT,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawEventPath",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawEventLocatorVersion",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawEventKind",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventHeader",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventSession",
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawEventScope",
                "foundation:WhatsAppImportScope",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawEventInboundJob",
                "foundation:WhatsAppInboundEnvelopeJob",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventInboundOutput",
                "foundation:WhatsAppInboundStanzaOutput",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventAuthenticatedStanza",
                "foundation:WhatsAppInboundStanzaRecord",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventChatKey",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventMessageId",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventFromMe",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventTimestampMs",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventParticipant",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawEventSecretValidUntil",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
        ] {
            let unit = (iri == "foundation:whatsappRawEventTimestampMs").then_some("unit:MilliSEC");
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                    || existing.unit.as_deref() != unit
                {
                    return Err(format!("Incompatible RAW event property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[CLASS], Some(range), unit, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, CLASS, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_raw_recovery_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppRawHistoryRecovery";
    const PARENT: &str = "foundation:AbstractContinuant";
    const REQUEST: &str = "foundation:WhatsAppRawHistoryRecoveryRequest";
    const ATTEMPT: &str = "foundation:WhatsAppRawHistoryRecoveryAttempt";
    const DELIVERY: &str = "foundation:WhatsAppRawRecoveryDelivery";
    const SLOT: &str = "foundation:WhatsAppRawTransportSlot";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible RAW recovery class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Raw History Recovery",
                    "history",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for class in [REQUEST, ATTEMPT, DELIVERY, SLOT] {
            if Class::exists(conn, class) {
                if !has_direct_schema_parent(conn, class, PARENT)? {
                    return Err("Incompatible RAW recovery transport class".into());
                }
            } else {
                Class::new(class)
                    .assert(
                        conn,
                        ClassType::OwlClass,
                        class,
                        "history",
                        Some(PARENT),
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
            let mut statuses = owl::get_all_iri_properties(conn, class, "foundation:allowedStatus")
                .map_err(|e| e.to_string())?;
            if !statuses.iter().any(|status| status == "foundation:Pending") {
                statuses.push("foundation:Pending".into());
                let refs: Vec<&str> = statuses.iter().map(String::as_str).collect();
                owl::replace_all_property_iris(
                    conn,
                    class,
                    "foundation:allowedStatus",
                    &refs,
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
            }
        }
        let mut statuses = owl::get_all_iri_properties(conn, CLASS, "foundation:allowedStatus")
            .map_err(|e| e.to_string())?;
        if !statuses.iter().any(|status| status == "foundation:Pending") {
            statuses.push("foundation:Pending".into());
            let refs: Vec<&str> = statuses.iter().map(String::as_str).collect();
            owl::replace_all_property_iris(conn, CLASS, "foundation:allowedStatus", &refs, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        for (iri, domain, range, kind, required) in [
            (
                "foundation:whatsappRawRecoverySession",
                CLASS,
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawRecoveryScope",
                CLASS,
                "foundation:WhatsAppImportScope",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawRecoveryChatKey",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawRecoveryAnchor",
                CLASS,
                "foundation:WhatsAppRawEvent",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawRecoveryState",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawRecoveryCurrentRequest",
                CLASS,
                REQUEST,
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawRequestTarget",
                REQUEST,
                CLASS,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawRequestId",
                REQUEST,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawRequestState",
                REQUEST,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawRequestAnchor",
                REQUEST,
                "foundation:WhatsAppRawEvent",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawRequestLastAttempt",
                REQUEST,
                ATTEMPT,
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawAttemptRequest",
                ATTEMPT,
                REQUEST,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawAttemptId",
                ATTEMPT,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawAttemptState",
                ATTEMPT,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawAttemptOrdinal",
                ATTEMPT,
                "xsd:integer",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawAttemptNotBefore",
                ATTEMPT,
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawAttemptResponseWaitUntil",
                ATTEMPT,
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawDeliveryAttempt",
                DELIVERY,
                ATTEMPT,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawDeliveryRecord",
                DELIVERY,
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawDeliveryNotification",
                DELIVERY,
                "foundation:WhatsAppInboundEnvelopeJob",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawTransportSlotSession",
                SLOT,
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawTransportSlotOrdinal",
                SLOT,
                "xsd:integer",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRawTransportSlotAttempt",
                SLOT,
                ATTEMPT,
                PropertyType::ObjectProperty,
                false,
            ),
        ] {
            let unit = matches!(
                iri,
                "foundation:whatsappRawAttemptOrdinal"
                    | "foundation:whatsappRawTransportSlotOrdinal"
            )
            .then_some("unit:UNITLESS");
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [domain]
                    || existing.ranges != [range]
                    || existing.unit.as_deref() != unit
                {
                    return Err(format!("Incompatible RAW recovery property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[domain], Some(range), unit, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        for (iri, range) in [
            (
                "foundation:whatsappRawPageInboundJob",
                "foundation:WhatsAppInboundEnvelopeJob",
            ),
            (
                "foundation:whatsappRawPageNotification",
                "foundation:WhatsAppHistoryNotificationJob",
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != PropertyType::ObjectProperty
                    || existing.domains != ["foundation:RawDataRecord"]
                    || existing.ranges != [range]
                    || existing.unit.is_some()
                {
                    return Err(format!("Incompatible RAW page provenance property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(
                        conn,
                        PropertyType::ObjectProperty,
                        iri,
                        None,
                        &["foundation:RawDataRecord"],
                        Some(range),
                        None,
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_message_context_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppMessage";
    crate::owl::with_transaction(conn, |conn| {
        for (iri, range, unit, multiple) in [
            (
                "foundation:whatsappQuotedMessage",
                "foundation:WhatsAppMessage",
                None,
                false,
            ),
            (
                "foundation:whatsappQuotedMessageKey",
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappQuotedParticipantKey",
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappQuotedConversationKey",
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappQuotedParticipant",
                "foundation:Person",
                None,
                false,
            ),
            (
                "foundation:whatsappQuotedSnapshot",
                "foundation:RawDataRecord",
                None,
                false,
            ),
            (
                "foundation:whatsappMentionedPerson",
                "foundation:Person",
                None,
                true,
            ),
            (
                "foundation:whatsappMentionedParticipantKey",
                "xsd:string",
                None,
                true,
            ),
            ("foundation:whatsappForwarded", "xsd:boolean", None, false),
            (
                "foundation:whatsappForwardingScore",
                "xsd:nonNegativeInteger",
                None,
                false,
            ),
            (
                "foundation:whatsappExpirationSeconds",
                "xsd:nonNegativeInteger",
                None,
                false,
            ),
            (
                "foundation:whatsappEphemeralSettingTimestamp",
                "xsd:integer",
                Some("unit:SEC"),
                false,
            ),
            ("foundation:whatsappEphemeral", "xsd:boolean", None, false),
            ("foundation:whatsappViewOnce", "xsd:boolean", None, false),
            (
                "foundation:whatsappDeviceDestinationKey",
                "xsd:string",
                None,
                false,
            ),
            ("foundation:whatsappDevicePhash", "xsd:string", None, false),
        ] {
            let kind = if range.starts_with("xsd:") {
                PropertyType::DatatypeProperty
            } else {
                PropertyType::ObjectProperty
            };
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                    || existing.unit.as_deref() != unit
                {
                    return Err(format!("Incompatible WhatsApp context property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[CLASS], Some(range), unit, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            if !multiple {
                owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_extended_message_schema(conn: &mut Connection) -> Result<(), String> {
    const MESSAGE: &str = "foundation:WhatsAppMessage";
    crate::owl::with_transaction(conn, |conn| {
        for (iri, label, range, unit) in [
            (
                "foundation:whatsappInteractionSelectionId",
                "Opção selecionada",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInteractionDisplayText",
                "Resposta selecionada",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInteractionDescription",
                "Descrição da resposta",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInteractionFlowName",
                "Tipo de resposta",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInviteGroupKey",
                "Identificador do grupo convidado",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInviteGroupName",
                "Grupo convidado",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInviteCaption",
                "Mensagem do convite",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInviteGroupType",
                "Tipo de grupo convidado",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappEventName",
                "Nome do evento",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappEventDescription",
                "Descrição do evento",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappEventLocationName",
                "Local do evento",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappEventLocationAddress",
                "Endereço do evento",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceItemId",
                "Identificador do item",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceRetailerId",
                "Identificador no catálogo",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceTitle",
                "Título",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceDescription",
                "Descrição",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceMerchantKey",
                "Identificador do comerciante",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceCurrency",
                "Moeda",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceState",
                "Estado do pedido informado pelo WhatsApp",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceSurface",
                "Origem do pedido",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceCatalogName",
                "Nome do catálogo",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceCatalogDescription",
                "Descrição do catálogo",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceCatalogType",
                "Tipo de catálogo",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappCommerceRequestKey",
                "Identificador do pedido relacionado",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappPaymentCurrency",
                "Moeda",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappPaymentRequestKey",
                "Identificador da solicitação relacionada",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappPaymentRequestFrom",
                "Identificador de quem deve pagar",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappPaymentNote",
                "Nota de pagamento",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappPaymentService",
                "Serviço de pagamento",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappPaymentInviteType",
                "Tipo de convite para pagamento",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappAlbumParentKey",
                "Identificador do álbum",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappAlbumParentParticipant",
                "Identificador do autor do álbum",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappInteractionIndex",
                "Posição da opção",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappInteractionCardIndex",
                "Posição do cartão",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappInteractionVersion",
                "Versão da resposta",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappCommercePriceMilliunits",
                "Preço em milésimos da moeda",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappCommerceSalePriceMilliunits",
                "Preço promocional em milésimos da moeda",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappCommerceItemCount",
                "Itens informados",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappCommerceImageCount",
                "Imagens informadas",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappPaymentAmountMilliunits",
                "Valor em milésimos da moeda",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappPaymentMoneyValue",
                "Valor bruto informado",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappPaymentMoneyOffset",
                "Escala bruta informada",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappAlbumImageCount",
                "Imagens esperadas",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappAlbumVideoCount",
                "Vídeos esperados",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappAlbumChildIndex",
                "Posição da mídia",
                "xsd:integer",
                Some("unit:ONE"),
            ),
            (
                "foundation:whatsappEventReminderOffset",
                "Antecedência do lembrete",
                "xsd:integer",
                Some("unit:SEC"),
            ),
            (
                "foundation:whatsappEventCanceled",
                "Evento cancelado",
                "xsd:boolean",
                None,
            ),
            (
                "foundation:whatsappEventExtraGuestsAllowed",
                "Convidados adicionais permitidos",
                "xsd:boolean",
                None,
            ),
            (
                "foundation:whatsappEventScheduledCall",
                "Chamada agendada",
                "xsd:boolean",
                None,
            ),
            (
                "foundation:whatsappEventHasReminder",
                "Tem lembrete",
                "xsd:boolean",
                None,
            ),
            (
                "foundation:whatsappPaymentIncentiveEligible",
                "Incentivo disponível",
                "xsd:boolean",
                None,
            ),
            (
                "foundation:whatsappAlbumParentFromMe",
                "Álbum enviado por mim",
                "xsd:boolean",
                None,
            ),
            (
                "foundation:whatsappInviteExpiresAt",
                "Validade do convite",
                "xsd:dateTime",
                None,
            ),
            (
                "foundation:whatsappEventStartsAt",
                "Início do evento",
                "xsd:dateTime",
                None,
            ),
            (
                "foundation:whatsappEventEndsAt",
                "Fim do evento",
                "xsd:dateTime",
                None,
            ),
            (
                "foundation:whatsappPaymentExpiresAt",
                "Validade do pagamento",
                "xsd:dateTime",
                None,
            ),
            (
                "foundation:whatsappAlbumParent",
                "Álbum",
                "foundation:WhatsAppMessage",
                None,
            ),
            (
                "foundation:whatsappInvitedGroup",
                "Grupo convidado",
                "foundation:WhatsAppConversation",
                None,
            ),
        ] {
            let kind = if range.starts_with("xsd:") {
                PropertyType::DatatypeProperty
            } else {
                PropertyType::ObjectProperty
            };
            if let Some(existing) = Property::get(conn, iri).map_err(|error| error.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [MESSAGE]
                    || existing.ranges != [range]
                    || existing.unit.as_deref() != unit
                {
                    return Err(format!("Incompatible WhatsApp message property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(
                        conn,
                        kind,
                        label,
                        None,
                        &[MESSAGE],
                        Some(range),
                        unit,
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, MESSAGE, iri, 1, ORIGIN)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    })
}

fn sync_structured_message_schema(conn: &mut Connection) -> Result<(), String> {
    const PARENT: &str = "foundation:AbstractContinuant";
    crate::owl::with_transaction(conn, |conn| {
        for (class, label) in [
            (
                "foundation:WhatsAppLocationObservation",
                "WhatsApp Location Observation",
            ),
            (
                "foundation:WhatsAppContactObservation",
                "Cartão de contato do WhatsApp",
            ),
            ("foundation:WhatsAppPoll", "WhatsApp Poll"),
            ("foundation:WhatsAppPollOption", "WhatsApp Poll Option"),
            (
                "foundation:WhatsAppPollVote",
                "Resposta de enquete do WhatsApp",
            ),
            (
                "foundation:WhatsAppEventResponseObservation",
                "Resposta a evento do WhatsApp",
            ),
        ] {
            if Class::exists(conn, class) {
                if !has_direct_schema_parent(conn, class, PARENT)? {
                    return Err(format!("Incompatible structured WhatsApp class: {class}"));
                }
            } else {
                Class::new(class)
                    .assert(
                        conn,
                        ClassType::OwlClass,
                        label,
                        "article",
                        Some(PARENT),
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        let location = "foundation:WhatsAppLocationObservation";
        let poll = "foundation:WhatsAppPoll";
        let option = "foundation:WhatsAppPollOption";
        let contact = "foundation:WhatsAppContactObservation";
        let vote = "foundation:WhatsAppPollVote";
        let response = "foundation:WhatsAppEventResponseObservation";
        for (iri, domain, range, unit, required) in [
            (
                "foundation:whatsappLocationMessage",
                location,
                "foundation:WhatsAppMessage",
                None,
                true,
            ),
            (
                "foundation:whatsappLocationPoint",
                location,
                "foundation:GeographicLocation",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationAddress",
                location,
                "foundation:Address",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationThumbnail",
                location,
                "foundation:File",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationName",
                location,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationUrl",
                location,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationComment",
                location,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationCaption",
                location,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationTimeOffsetRaw",
                location,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationIsLive",
                location,
                "xsd:boolean",
                None,
                false,
            ),
            (
                "foundation:whatsappLocationAccuracy",
                location,
                "xsd:decimal",
                Some("unit:M"),
                false,
            ),
            (
                "foundation:whatsappLocationSpeed",
                location,
                "xsd:decimal",
                Some("unit:M-PER-SEC"),
                false,
            ),
            (
                "foundation:whatsappLocationBearing",
                location,
                "xsd:decimal",
                Some("unit:DEG"),
                false,
            ),
            (
                "foundation:whatsappLocationSequence",
                location,
                "xsd:integer",
                Some("unit:UNITLESS"),
                false,
            ),
            (
                "foundation:whatsappPollMessage",
                poll,
                "foundation:WhatsAppMessage",
                None,
                true,
            ),
            (
                "foundation:whatsappPollCorrectOption",
                poll,
                "foundation:WhatsAppPollOption",
                None,
                false,
            ),
            (
                "foundation:whatsappPollName",
                poll,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappPollContentType",
                poll,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappPollType",
                poll,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappPollEndTimeRaw",
                poll,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappPollSelectableCount",
                poll,
                "xsd:integer",
                Some("unit:UNITLESS"),
                false,
            ),
            (
                "foundation:whatsappPollHideParticipantName",
                poll,
                "xsd:boolean",
                None,
                false,
            ),
            (
                "foundation:whatsappPollAllowAddOption",
                poll,
                "xsd:boolean",
                None,
                false,
            ),
            (
                "foundation:whatsappPollOptionPoll",
                option,
                "foundation:WhatsAppPoll",
                None,
                true,
            ),
            (
                "foundation:whatsappPollOptionOrdinal",
                option,
                "xsd:integer",
                Some("unit:UNITLESS"),
                true,
            ),
            (
                "foundation:whatsappPollOptionName",
                option,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappPollOptionHash",
                option,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappContactMessage",
                contact,
                "foundation:WhatsAppMessage",
                None,
                true,
            ),
            (
                "foundation:whatsappContactOrdinal",
                contact,
                "xsd:integer",
                Some("unit:UNITLESS"),
                true,
            ),
            (
                "foundation:whatsappContactDisplayName",
                contact,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappContactFormattedName",
                contact,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappContactVCard",
                contact,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappContactIsSelf",
                contact,
                "xsd:boolean",
                None,
                false,
            ),
            (
                "foundation:whatsappContactSharedTitle",
                contact,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappEventResponseEvent",
                response,
                "foundation:WhatsAppMessage",
                None,
                true,
            ),
            (
                "foundation:whatsappEventResponseAuthor",
                response,
                "foundation:Person",
                None,
                true,
            ),
            (
                "foundation:whatsappEventResponseAnswer",
                response,
                "xsd:string",
                None,
                false,
            ),
            (
                "foundation:whatsappEventResponseSentAt",
                response,
                "xsd:dateTime",
                None,
                false,
            ),
            (
                "foundation:whatsappEventResponseGuests",
                response,
                "xsd:integer",
                Some("unit:ONE"),
                false,
            ),
            ("foundation:whatsappPollVotePoll", vote, poll, None, true),
            (
                "foundation:whatsappPollVoteAuthor",
                vote,
                "foundation:Person",
                None,
                true,
            ),
            (
                "foundation:whatsappPollVoteSentAt",
                vote,
                "xsd:dateTime",
                None,
                false,
            ),
        ] {
            let kind = if range.starts_with("xsd:") {
                PropertyType::DatatypeProperty
            } else {
                PropertyType::ObjectProperty
            };
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [domain]
                    || existing.ranges != [range]
                    || existing.unit.as_deref() != unit
                {
                    return Err(format!("Incompatible structured WhatsApp property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[domain], Some(range), unit, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        for (iri, class, range, kind) in [
            (
                "foundation:whatsappContactTelephone",
                contact,
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:whatsappContactEmail",
                contact,
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:whatsappContactOrganization",
                contact,
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:whatsappContactUrl",
                contact,
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:whatsappPollVoteOption",
                vote,
                option,
                PropertyType::ObjectProperty,
            ),
        ] {
            if Property::get(conn, iri)
                .map_err(|error| error.to_string())?
                .is_none()
            {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[class], Some(range), None, ORIGIN)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_media_part_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppMediaPart";
    const PARENT: &str = "foundation:AbstractContinuant";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible WhatsApp media part class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Media Part",
                    "attach_file",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        for (iri, label, range, kind, required) in [
            (
                "foundation:whatsappMediaPartMessage",
                "WhatsApp media part message",
                "foundation:WhatsAppMessage",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappMediaPartRole",
                "WhatsApp media part role",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappMediaPartStatus",
                "WhatsApp media part status",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappMediaPartRetryAttempts",
                "WhatsApp media part retry attempts",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappMediaPartRetryAfter",
                "WhatsApp media part retry after",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappMediaPartFile",
                "WhatsApp media part file",
                "foundation:File",
                PropertyType::ObjectProperty,
                false,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|error| error.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                    || (range == "xsd:integer" && existing.unit.as_deref() != Some("unit:UNITLESS"))
                {
                    return Err(format!("Incompatible WhatsApp media part property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(
                        conn,
                        kind,
                        label,
                        None,
                        &[CLASS],
                        Some(range),
                        (range == "xsd:integer").then_some("unit:UNITLESS"),
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|error| error.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, CLASS, iri, 1, ORIGIN)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_history_notification_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppHistoryNotificationJob";
    const PARENT: &str = "foundation:AbstractContinuant";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible history notification class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp History Notification Job",
                    "history",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for (iri, label, range, kind, required) in [
            (
                "foundation:whatsappHistoryNotificationSession",
                "History notification session",
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappHistoryNotificationMessageKey",
                "History notification message key",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappHistoryNotificationRawRecord",
                "History notification raw record",
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappHistoryNotificationVersion",
                "History notification version",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappHistoryNotificationState",
                "History notification state",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappHistoryNotificationBlock",
                "History notification block",
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappHistoryNotificationReplayCount",
                "History notification replay count",
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappHistoryNotificationReplayNotBefore",
                "History notification replay not before",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                    || existing.unit.is_some()
                {
                    return Err(format!("Incompatible history notification property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, label, None, &[CLASS], Some(range), None, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, CLASS, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_inbound_envelope_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppInboundEnvelopeJob";
    const PARENT: &str = "foundation:AbstractContinuant";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible inbound envelope class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Inbound Envelope Job",
                    "mail",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        for (iri, label, range, kind) in [
            (
                "foundation:inboundJobSession",
                "Inbound job session",
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
            ),
            (
                "foundation:inboundJobStanzaKey",
                "Inbound job stanza key",
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:inboundJobOrdinal",
                "Inbound job ordinal",
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:inboundJobKind",
                "Inbound job kind",
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:inboundJobPlaintextRecord",
                "Inbound job plaintext record",
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
            ),
            (
                "foundation:inboundJobEnvelopeRecord",
                "Inbound job envelope record",
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
            ),
            (
                "foundation:inboundJobPaddingVersion",
                "Inbound job padding version",
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:inboundJobState",
                "Inbound job state",
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:inboundJobVersion",
                "Inbound job version",
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|error| error.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                    || existing.unit.is_some()
                {
                    return Err(format!("Incompatible inbound envelope property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, label, None, &[CLASS], Some(range), None, ORIGIN)
                    .map_err(|error| error.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|error| error.to_string())?;
            owl::cardinality::add_class_min_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|error| error.to_string())?;
        }
        let scope = "foundation:whatsappInboundJobScope";
        if let Some(existing) = Property::get(conn, scope).map_err(|e| e.to_string())? {
            if existing.property_type != PropertyType::ObjectProperty
                || existing.domains != [CLASS]
                || existing.ranges != ["foundation:WhatsAppImportScope"]
                || existing.unit.is_some()
            {
                return Err("Incompatible inbound job scope".into());
            }
        } else {
            Property::new(scope)
                .assert(
                    conn,
                    PropertyType::ObjectProperty,
                    "WhatsApp Inbound Job Scope",
                    None,
                    &[CLASS],
                    Some("foundation:WhatsAppImportScope"),
                    None,
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        owl::cardinality::add_class_max_cardinality(conn, CLASS, scope, 1, ORIGIN)
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

fn sync_local_sensitive_window_schema(conn: &mut Connection) -> Result<(), String> {
    let raw = "foundation:RawDataRecord";
    let job = "foundation:WhatsAppInboundEnvelopeJob";
    crate::owl::with_transaction(conn, |conn| {
        for (iri, label, domains) in [
            (
                "foundation:whatsappScopedReceivedAt",
                "First authenticated scoped RAW receipt",
                vec![job],
            ),
            (
                "foundation:whatsappLocalSensitiveProcessingUntil",
                "Local 24-hour processing deadline for sensitive material, if present",
                vec![raw, job],
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                let mut actual = existing.domains.clone();
                let mut expected = domains
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>();
                actual.sort();
                expected.sort();
                if existing.property_type != PropertyType::DatatypeProperty
                    || actual != expected
                    || existing.ranges != ["xsd:dateTime"]
                    || existing.unit.is_some()
                {
                    return Err(format!(
                        "Incompatible local RAW processing window property: {iri}"
                    ));
                }
                if iri == "foundation:whatsappLocalSensitiveProcessingUntil"
                    && existing.label.as_deref()
                        == Some(
                            "Local 24-hour processing deadline for sensitive material, if present",
                        )
                {
                    owl::Individual::new(iri)
                        .replace_property_literals(
                            conn,
                            "rdfs:label",
                            vec![Object::Literal {
                                value: "Historical initial local processing deadline".into(),
                                datatype: Some("xsd:string".into()),
                                language: None,
                            }],
                            ORIGIN,
                        )
                        .map_err(|e| e.to_string())?;
                }
            } else {
                let label = if iri == "foundation:whatsappLocalSensitiveProcessingUntil" {
                    "Historical initial local processing deadline"
                } else {
                    label
                };
                Property::new(iri)
                    .assert(
                        conn,
                        PropertyType::DatatypeProperty,
                        label,
                        None,
                        &domains,
                        Some("xsd:dateTime"),
                        None,
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
            for class in domains {
                owl::cardinality::add_class_max_cardinality(conn, class, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_inbound_stanza_output_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppInboundStanzaOutput";
    const STANZA: &str = "foundation:WhatsAppInboundStanzaRecord";
    const PARENT: &str = "foundation:AbstractContinuant";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible inbound output class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Inbound Stanza Output",
                    "mail",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for (iri, domain, range, kind, required) in [
            (
                "foundation:inboundOutputStanza",
                CLASS,
                STANZA,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:inboundOutputPath",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:inboundOutputOrdinal",
                CLASS,
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:inboundOutputSignalJob",
                CLASS,
                "foundation:WhatsAppInboundEnvelopeJob",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:inboundOutputKind",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:inboundOutputState",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:inboundOutputProof",
                CLASS,
                "owl:Thing",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:inboundOutputProofTx",
                CLASS,
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundOutputReplicaOf",
                CLASS,
                CLASS,
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:inboundOutputRuleVersion",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaManifestVersion",
                STANZA,
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaManifestDigest",
                STANZA,
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaManifestState",
                STANZA,
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaManifestCount",
                STANZA,
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaManifestGeneration",
                STANZA,
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaCompletedCount",
                STANZA,
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                false,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [domain]
                    || existing.ranges != [range]
                    || existing.unit.is_some()
                {
                    return Err(format!("Incompatible inbound output property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[domain], Some(range), None, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_history_occurrence_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppHistoryMessageOccurrence";
    const PARENT: &str = "foundation:AbstractContinuant";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible history occurrence class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp History Message Occurrence",
                    "history",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for (iri, domain, range, kind, required) in [
            (
                "foundation:whatsappOccurrenceSource",
                CLASS,
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappOccurrenceSession",
                CLASS,
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappOccurrencePath",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappOccurrenceParserVersion",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappOccurrenceProofPolicyVersion",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappOccurrenceState",
                CLASS,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappOccurrenceMessage",
                CLASS,
                "foundation:WhatsAppMessage",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappOccurrenceStatus",
                CLASS,
                "foundation:WhatsAppStatus",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappMessageProvenanceBaseline",
                "foundation:WhatsAppMessage",
                CLASS,
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappStatusProvenanceBaseline",
                "foundation:WhatsAppStatus",
                CLASS,
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappMessageInboundBaseline",
                "foundation:WhatsAppMessage",
                "foundation:WhatsAppInboundEnvelopeJob",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappStatusInboundBaseline",
                "foundation:WhatsAppStatus",
                "foundation:WhatsAppInboundEnvelopeJob",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappMessageBotInboundBaseline",
                "foundation:WhatsAppMessage",
                "foundation:WhatsAppInboundStanzaRecord",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappStatusBotInboundBaseline",
                "foundation:WhatsAppStatus",
                "foundation:WhatsAppInboundStanzaRecord",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappProvenanceCheckpointVersion",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappProvenanceCheckpointCursor",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappProvenanceCheckpointState",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawPageExtractionState",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawPageScope",
                "foundation:RawDataRecord",
                "foundation:WhatsAppImportScope",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawPageExtractionVersion",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawPageManifest",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawPageManifestDigest",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawPageOccurrenceCount",
                "foundation:RawDataRecord",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawCallExtractionVersion",
                "foundation:RawDataRecord",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
        ] {
            let unit =
                (iri == "foundation:whatsappRawPageOccurrenceCount").then_some("unit:UNITLESS");
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [domain]
                    || existing.ranges != [range]
                    || existing.unit.as_deref() != unit
                {
                    return Err(format!("Incompatible history occurrence property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[domain], Some(range), unit, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

// @story foundation:UserStory_1796129943147
// @ac foundation:AcceptanceCriterion_1796129963314
fn sync_inbound_stanza_schema(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppInboundStanzaRecord";
    const PARENT: &str = "foundation:AbstractContinuant";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, CLASS) {
            if !has_direct_schema_parent(conn, CLASS, PARENT)? {
                return Err("Incompatible inbound stanza class".into());
            }
        } else {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Inbound Stanza Record",
                    "mail",
                    Some(PARENT),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        for (iri, label, range, kind) in [
            (
                "foundation:inboundStanzaSession",
                "Inbound stanza session",
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
            ),
            (
                "foundation:inboundStanzaKey",
                "Inbound stanza key",
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:inboundStanzaRawRecord",
                "Inbound stanza raw record",
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
            ),
            (
                "foundation:inboundStanzaState",
                "Inbound stanza state",
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
            (
                "foundation:inboundStanzaVersion",
                "Inbound stanza version",
                "xsd:string",
                PropertyType::DatatypeProperty,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|error| error.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                    || existing.unit.is_some()
                {
                    return Err(format!("Incompatible inbound stanza property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, label, None, &[CLASS], Some(range), None, ORIGIN)
                    .map_err(|error| error.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|error| error.to_string())?;
            owl::cardinality::add_class_min_cardinality(conn, CLASS, iri, 1, ORIGIN)
                .map_err(|error| error.to_string())?;
        }
        for (iri, range, kind, multiple) in [
            (
                "foundation:inboundStanzaCipherFingerprint",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaLogicalKey",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaDeferralReason",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaDeferredAt",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:inboundStanzaJob",
                "foundation:WhatsAppInboundEnvelopeJob",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRawStanzaScope",
                "foundation:WhatsAppImportScope",
                PropertyType::ObjectProperty,
                false,
            ),
            (
                "foundation:whatsappRawStanzaManifest",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRawStanzaManifestDigest",
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappLastAuthenticatedNetworkReceiptAt",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappEffectiveLocalSensitiveProcessingUntil",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [CLASS]
                    || existing.ranges != [range]
                    || existing.unit.is_some()
                {
                    return Err(format!(
                        "Incompatible inbound stanza attempt property: {iri}"
                    ));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, iri, None, &[CLASS], Some(range), None, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            if !multiple {
                owl::cardinality::add_class_max_cardinality(conn, CLASS, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_history_event_schema(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        for (iri, label, parent) in [
            (
                "foundation:WhatsAppHistoryEventObservation",
                "WhatsApp History Event Observation",
                "foundation:AbstractContinuant",
            ),
            (
                "foundation:WhatsAppReactionObservation",
                "WhatsApp Reaction Observation",
                "foundation:WhatsAppHistoryEventObservation",
            ),
            (
                "foundation:WhatsAppReceiptObservation",
                "WhatsApp Receipt Observation",
                "foundation:WhatsAppHistoryEventObservation",
            ),
            (
                "foundation:WhatsAppCallLogObservation",
                "WhatsApp Call Log Observation",
                "foundation:WhatsAppHistoryEventObservation",
            ),
            (
                "foundation:WhatsAppCallParticipantObservation",
                "WhatsApp Call Participant Observation",
                "foundation:AbstractContinuant",
            ),
            (
                "foundation:WhatsAppReceiptDeviceObservation",
                "WhatsApp Receipt Device Observation",
                "foundation:AbstractContinuant",
            ),
        ] {
            if Class::exists(conn, iri) {
                if !has_direct_schema_parent(conn, iri, parent)? {
                    return Err(format!("Incompatible history event class: {iri}"));
                }
            } else {
                Class::new(iri)
                    .assert(
                        conn,
                        ClassType::OwlClass,
                        label,
                        "history",
                        Some(parent),
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        for (iri, label, domain, range, kind, unit, required) in [
            (
                "foundation:whatsappHistorySyncType",
                "WhatsApp History Sync Type",
                "foundation:RawDataRecord",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                Some("unit:ONE"),
                false,
            ),
            (
                "foundation:whatsappHistoryChunkOrder",
                "WhatsApp History Chunk Order",
                "foundation:RawDataRecord",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                Some("unit:ONE"),
                false,
            ),
            (
                "foundation:whatsappHistoryProgress",
                "WhatsApp History Progress",
                "foundation:RawDataRecord",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                Some("unit:ONE"),
                false,
            ),
            (
                "foundation:whatsappHistoryEventEnvelopeFromMe",
                "whatsapp History Event Envelope From Me",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappHistoryEventEnvelopeParticipant",
                "whatsapp History Event Envelope Participant",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappHistoryEventEnvelopeMessageId",
                "whatsapp History Event Envelope Message Id",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappHistoryEventEnvelopeRemoteJid",
                "whatsapp History Event Envelope Remote Jid",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappHistoryEventEnvelopeKeyPresent",
                "whatsapp History Event Envelope Key Present",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappHistoryEventSchemaVersion",
                "whatsapp History Event Schema Version",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappHistoryEventOccurrencePath",
                "whatsapp History Event Occurrence Path",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappHistoryEventKind",
                "whatsapp History Event Kind",
                "foundation:WhatsAppHistoryEventObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappHistoryEventRawRecord",
                "whatsapp History Event Raw Record",
                "foundation:WhatsAppHistoryEventObservation",
                "foundation:RawDataRecord",
                PropertyType::ObjectProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappHistoryEventSession",
                "whatsapp History Event Session",
                "foundation:WhatsAppHistoryEventObservation",
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappReactionTargetMessage",
                "Mensagem da reação",
                "foundation:WhatsAppReactionObservation",
                "foundation:WhatsAppMessage",
                PropertyType::ObjectProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionUnread",
                "whatsapp Reaction Unread",
                "foundation:WhatsAppReactionObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionSenderTimestampMs",
                "whatsapp Reaction Sender Timestamp Ms",
                "foundation:WhatsAppReactionObservation",
                "xsd:long",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionGroupingKey",
                "whatsapp Reaction Grouping Key",
                "foundation:WhatsAppReactionObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionText",
                "whatsapp Reaction Text",
                "foundation:WhatsAppReactionObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionKeyParticipant",
                "whatsapp Reaction Key Participant",
                "foundation:WhatsAppReactionObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionKeyId",
                "whatsapp Reaction Key Id",
                "foundation:WhatsAppReactionObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionKeyFromMe",
                "whatsapp Reaction Key From Me",
                "foundation:WhatsAppReactionObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionKeyRemoteJid",
                "whatsapp Reaction Key Remote Jid",
                "foundation:WhatsAppReactionObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReactionKeyPresent",
                "whatsapp Reaction Key Present",
                "foundation:WhatsAppReactionObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappReceiptPlayedTimestamp",
                "whatsapp Receipt Played Timestamp",
                "foundation:WhatsAppReceiptObservation",
                "xsd:long",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReceiptReadTimestamp",
                "whatsapp Receipt Read Timestamp",
                "foundation:WhatsAppReceiptObservation",
                "xsd:long",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReceiptTimestamp",
                "whatsapp Receipt Timestamp",
                "foundation:WhatsAppReceiptObservation",
                "xsd:long",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappReceiptUserJid",
                "whatsapp Receipt User Jid",
                "foundation:WhatsAppReceiptObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappCallDurationSeconds",
                "whatsapp Call Duration Seconds",
                "foundation:WhatsAppCallLogObservation",
                "xsd:long",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallType",
                "whatsapp Call Type",
                "foundation:WhatsAppCallLogObservation",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                Some("unit:ONE"),
                false,
            ),
            (
                "foundation:whatsappCallOutcome",
                "whatsapp Call Outcome",
                "foundation:WhatsAppCallLogObservation",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                Some("unit:ONE"),
                false,
            ),
            (
                "foundation:whatsappCallIsVideo",
                "whatsapp Call Is Video",
                "foundation:WhatsAppCallLogObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordId",
                "Identificador da chamada",
                "foundation:WhatsAppCallLogObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordCreator",
                "Identificador do autor da chamada",
                "foundation:WhatsAppCallLogObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordGroup",
                "Identificador do grupo da chamada",
                "foundation:WhatsAppCallLogObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordResult",
                "Resultado informado da chamada",
                "foundation:WhatsAppCallLogObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordStartedTimestamp",
                "Horário bruto da chamada",
                "foundation:WhatsAppCallLogObservation",
                "xsd:long",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordIncoming",
                "Chamada recebida",
                "foundation:WhatsAppCallLogObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordUsesLink",
                "Chamada por convite",
                "foundation:WhatsAppCallLogObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordDndMode",
                "Modo não perturbe",
                "foundation:WhatsAppCallLogObservation",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordSilenceReason",
                "Motivo informado para silenciar",
                "foundation:WhatsAppCallLogObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallRecordParticipantResult",
                "Resultado informado do participante",
                "foundation:WhatsAppCallParticipantObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallParticipantOutcome",
                "whatsapp Call Participant Outcome",
                "foundation:WhatsAppCallParticipantObservation",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                Some("unit:ONE"),
                false,
            ),
            (
                "foundation:whatsappCallParticipantJid",
                "whatsapp Call Participant Jid",
                "foundation:WhatsAppCallParticipantObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                false,
            ),
            (
                "foundation:whatsappCallParticipantPosition",
                "whatsapp Call Participant Position",
                "foundation:WhatsAppCallParticipantObservation",
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappCallParticipantCall",
                "whatsapp Call Participant Call",
                "foundation:WhatsAppCallParticipantObservation",
                "foundation:WhatsAppCallLogObservation",
                PropertyType::ObjectProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappReceiptDeviceValue",
                "whatsapp Receipt Device Value",
                "foundation:WhatsAppReceiptDeviceObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappReceiptDevicePosition",
                "whatsapp Receipt Device Position",
                "foundation:WhatsAppReceiptDeviceObservation",
                "xsd:nonNegativeInteger",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappReceiptDeviceListKind",
                "whatsapp Receipt Device List Kind",
                "foundation:WhatsAppReceiptDeviceObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
                true,
            ),
            (
                "foundation:whatsappReceiptDeviceReceipt",
                "whatsapp Receipt Device Receipt",
                "foundation:WhatsAppReceiptDeviceObservation",
                "foundation:WhatsAppReceiptObservation",
                PropertyType::ObjectProperty,
                None,
                true,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [domain]
                    || existing.ranges != [range]
                    || existing.unit.as_deref() != unit
                {
                    return Err(format!("Incompatible history event property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(
                        conn,
                        kind,
                        label,
                        None,
                        &[domain],
                        Some(range),
                        unit,
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_contact_identity_schema(conn: &mut Connection) -> Result<(), String> {
    const IDENTITY: &str = "foundation:WhatsAppContactIdentity";
    const CONVERSATION: &str = "foundation:WhatsAppConversation";
    crate::owl::with_transaction(conn, |conn| {
        let member_observation = "foundation:WhatsAppGroupMemberLabelObservation";
        if !Class::exists(conn, member_observation) {
            Class::new(member_observation)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp Group Member Label Observation",
                    "badge",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for (iri, label, domain, range, kind, max_one) in [
            (
                "foundation:whatsappMessageDirectionState",
                "WhatsApp Message Direction State",
                "foundation:WhatsAppMessage",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappConversationContactIdentity",
                "Conversation contact identity",
                CONVERSATION,
                IDENTITY,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappConversationDisplayName",
                "Conversation display name",
                CONVERSATION,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappConversationDisplayNameObservedAt",
                "Conversation display name observed at",
                CONVERSATION,
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappIdentitySession",
                "Identity session",
                IDENTITY,
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappIdentityKey",
                "Identity key",
                IDENTITY,
                "xsd:string",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappIdentityPerson",
                "Identity person",
                IDENTITY,
                "foundation:Person",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappContactFullName",
                "Contact full name",
                IDENTITY,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappContactFirstName",
                "Contact first name",
                IDENTITY,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappProfilePushName",
                "Profile push name",
                IDENTITY,
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappContactFullNameObservedAt",
                "Contact full name observed at",
                IDENTITY,
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappContactFirstNameObservedAt",
                "Contact first name observed at",
                IDENTITY,
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappProfilePushNameObservedAt",
                "Profile push name observed at",
                IDENTITY,
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappNameObservationIdentity",
                "Name observation identity",
                "foundation:WhatsAppIdentityNameObservation",
                IDENTITY,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappNameObservationConversation",
                "Name observation conversation",
                "foundation:WhatsAppIdentityNameObservation",
                CONVERSATION,
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappNameObservationSession",
                "Name observation session",
                "foundation:WhatsAppIdentityNameObservation",
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappNameObservationSourceKey",
                "Name observation source key",
                "foundation:WhatsAppIdentityNameObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappNameObservationSource",
                "Name observation source",
                "foundation:WhatsAppIdentityNameObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappNameObservationValue",
                "Name observation value",
                "foundation:WhatsAppIdentityNameObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappNameObservationTimestamp",
                "Name observation timestamp",
                "foundation:WhatsAppIdentityNameObservation",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappAliasObservationSession",
                "Alias observation session",
                "foundation:WhatsAppIdentityAliasObservation",
                "foundation:WhatsAppSession",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappAliasObservationEventKey",
                "Alias observation event key",
                "foundation:WhatsAppIdentityAliasObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappAliasObservationSource",
                "Alias observation source",
                "foundation:WhatsAppIdentityAliasObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappAliasObservationPnKey",
                "Alias observation PN key",
                "foundation:WhatsAppIdentityAliasObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappAliasObservationLidKey",
                "Alias observation LID key",
                "foundation:WhatsAppIdentityAliasObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappMemberLabelObservationMembership",
                "Member label observation membership",
                "foundation:WhatsAppGroupMemberLabelObservation",
                "foundation:WhatsAppGroupMembership",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappMemberLabelObservationSource",
                "Member label observation source",
                "foundation:WhatsAppGroupMemberLabelObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappMemberLabelObservationAction",
                "Member label observation action",
                "foundation:WhatsAppGroupMemberLabelObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappMemberLabelObservationValue",
                "Member label observation value",
                "foundation:WhatsAppGroupMemberLabelObservation",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappMemberLabelObservationTimestamp",
                "Member label observation timestamp",
                "foundation:WhatsAppGroupMemberLabelObservation",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                true,
            ),
        ] {
            let unit = matches!(
                iri,
                "foundation:whatsappNameObservationTimestamp"
                    | "foundation:whatsappMemberLabelObservationTimestamp"
            )
            .then_some("unit:MilliSEC");
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [domain]
                    || existing.ranges != [range]
                    || unit.is_some_and(|unit| existing.unit.as_deref() != Some(unit))
                {
                    return Err(format!("Incompatible WhatsApp identity property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(
                        conn,
                        kind,
                        label,
                        None,
                        &[domain],
                        Some(range),
                        unit,
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
            if max_one {
                owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            if matches!(
                iri,
                "foundation:whatsappMemberLabelObservationMembership"
                    | "foundation:whatsappMemberLabelObservationSource"
                    | "foundation:whatsappMemberLabelObservationAction"
            ) {
                owl::cardinality::add_class_min_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn sync_recovery_checkpoint_schema(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        for (iri, label, range, unit) in [
            (
                "foundation:whatsappRecoveryAnchorMessageId",
                "WhatsApp Recovery Anchor Message ID",
                "xsd:string",
                None,
            ),
            (
                "foundation:whatsappRecoveryAnchorTimestampMs",
                "WhatsApp Recovery Anchor Timestamp",
                "xsd:integer",
                Some("unit:MilliSEC"),
            ),
            (
                "foundation:whatsappRecoveryAnchorFromMe",
                "WhatsApp Recovery Anchor From Me",
                "xsd:boolean",
                None,
            ),
            (
                "foundation:whatsappRecoveryCheckpointState",
                "WhatsApp Recovery Checkpoint State",
                "xsd:string",
                None,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != PropertyType::DatatypeProperty
                    || existing.domains != ["foundation:WhatsAppConversation"]
                    || existing.ranges != [range]
                    || unit.is_some_and(|unit| existing.unit.as_deref() != Some(unit))
                {
                    return Err(format!("Incompatible recovery checkpoint property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(
                        conn,
                        PropertyType::DatatypeProperty,
                        label,
                        None,
                        &["foundation:WhatsAppConversation"],
                        Some(range),
                        unit,
                        ORIGIN,
                    )
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(
                conn,
                "foundation:WhatsAppConversation",
                iri,
                1,
                ORIGIN,
            )
            .map_err(|e| e.to_string())?;
        }
        let cursor = "foundation:whatsappRecoveryFairnessCursor";
        if let Some(existing) = Property::get(conn, cursor).map_err(|e| e.to_string())? {
            if existing.property_type != PropertyType::DatatypeProperty
                || existing.domains != ["foundation:WhatsAppSession"]
                || existing.ranges != ["xsd:string"]
            {
                return Err("Incompatible recovery fairness cursor property".into());
            }
        } else {
            Property::new(cursor)
                .assert(
                    conn,
                    PropertyType::DatatypeProperty,
                    "WhatsApp Recovery Fairness Cursor",
                    None,
                    &["foundation:WhatsAppSession"],
                    Some("xsd:string"),
                    None,
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        owl::cardinality::add_class_max_cardinality(
            conn,
            "foundation:WhatsAppSession",
            cursor,
            1,
            ORIGIN,
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
}

fn sync_recovery_request_schema(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        let class = "foundation:WhatsAppHistoryRecoveryRequest";
        if !Class::exists(conn, class) {
            Class::new(class)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp History Recovery Request",
                    "history",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for (iri, label, range, kind, unit) in [
            (
                "foundation:whatsappRecoveryRequestConversation",
                "Recovery request conversation",
                "foundation:WhatsAppConversation",
                PropertyType::ObjectProperty,
                None,
            ),
            (
                "foundation:whatsappRecoveryRequestState",
                "Recovery request state",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
            ),
            (
                "foundation:whatsappRecoveryRequestAnchorId",
                "Recovery request anchor ID",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
            ),
            (
                "foundation:whatsappRecoveryRequestAnchorTimestamp",
                "Recovery request anchor timestamp",
                "xsd:integer",
                PropertyType::DatatypeProperty,
                Some("unit:MilliSEC"),
            ),
            (
                "foundation:whatsappRecoveryRequestAnchorFromMe",
                "Recovery request anchor from me",
                "xsd:boolean",
                PropertyType::DatatypeProperty,
                None,
            ),
            (
                "foundation:whatsappRecoveryRequestId",
                "Recovery request ID",
                "xsd:string",
                PropertyType::DatatypeProperty,
                None,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [class]
                    || existing.ranges != [range]
                    || unit.is_some_and(|unit| existing.unit.as_deref() != Some(unit))
                {
                    return Err(format!("Incompatible recovery request property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, label, None, &[class], Some(range), unit, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, class, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            owl::cardinality::add_class_min_cardinality(conn, class, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
        let wait_until = "foundation:whatsappRecoveryRequestResponseWaitUntil";
        if let Some(existing) = Property::get(conn, wait_until).map_err(|e| e.to_string())? {
            if existing.property_type != PropertyType::DatatypeProperty
                || existing.domains != [class]
                || existing.ranges != ["xsd:dateTime"]
            {
                return Err("Incompatible history request response deadline".into());
            }
        } else {
            Property::new(wait_until)
                .assert(
                    conn,
                    PropertyType::DatatypeProperty,
                    "Recovery Request Response Wait Until",
                    None,
                    &[class],
                    Some("xsd:dateTime"),
                    None,
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        owl::cardinality::add_class_max_cardinality(conn, class, wait_until, 1, ORIGIN)
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

fn sync_recovery_attempt_schema(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        let class = "foundation:WhatsAppHistoryRecoveryAttempt";
        if !Class::exists(conn, class) {
            Class::new(class)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "WhatsApp History Recovery Attempt",
                    "history",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }
        for (iri, label, range, kind, required) in [
            (
                "foundation:whatsappRecoveryAttemptRequest",
                "Recovery Attempt Request",
                "foundation:WhatsAppHistoryRecoveryRequest",
                PropertyType::ObjectProperty,
                true,
            ),
            (
                "foundation:whatsappRecoveryAttemptId",
                "Recovery Attempt ID",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRecoveryAttemptState",
                "Recovery Attempt State",
                "xsd:string",
                PropertyType::DatatypeProperty,
                true,
            ),
            (
                "foundation:whatsappRecoveryAttemptSentAt",
                "Recovery Attempt Sent At",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRecoveryAttemptNotBefore",
                "Recovery Attempt Not Before",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
            (
                "foundation:whatsappRecoveryAttemptResponseWaitUntil",
                "Recovery Attempt Response Wait Until",
                "xsd:dateTime",
                PropertyType::DatatypeProperty,
                false,
            ),
        ] {
            if let Some(existing) = Property::get(conn, iri).map_err(|e| e.to_string())? {
                if existing.property_type != kind
                    || existing.domains != [class]
                    || existing.ranges != [range]
                {
                    return Err(format!("Incompatible recovery attempt property: {iri}"));
                }
            } else {
                Property::new(iri)
                    .assert(conn, kind, label, None, &[class], Some(range), None, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
            owl::cardinality::add_class_max_cardinality(conn, class, iri, 1, ORIGIN)
                .map_err(|e| e.to_string())?;
            if required {
                owl::cardinality::add_class_min_cardinality(conn, class, iri, 1, ORIGIN)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    })
}

fn set_whatsapp_widget_literal_if_changed(
    conn: &mut Connection,
    entity_iri: &str,
    property_iri: &str,
    value: &str,
) -> Result<(), String> {
    let current = owl::get_literal_property(conn, entity_iri, property_iri)
        .map_err(|error| error.to_string())?;
    if current.as_deref() == Some(value) {
        return Ok(());
    }
    owl::replace_all_property_literals(conn, entity_iri, property_iri, &[value], ORIGIN)
        .map_err(|error| error.to_string())
}

fn set_whatsapp_widget_dimension_if_changed(
    conn: &mut Connection,
    property_iri: &str,
    value: &str,
) -> Result<(), String> {
    const TYPE_IRI: &str = "foundation:WidgetType_WhatsAppConversation";
    let current = owl::get_literal_property(conn, TYPE_IRI, property_iri)
        .map_err(|error| error.to_string())?;
    if current.as_deref() == Some(value) {
        return Ok(());
    }
    owl::Individual::new(TYPE_IRI)
        .replace_property_literals(
            conn,
            property_iri,
            vec![Object::Literal {
                value: value.to_string(),
                datatype: Some("xsd:decimal".into()),
                language: None,
            }],
            ORIGIN,
        )
        .map_err(|error| error.to_string())
}

fn ensure_whatsapp_conversation_widget_type(conn: &mut Connection) -> Result<(), String> {
    const TYPE_IRI: &str = "foundation:WidgetType_WhatsAppConversation";
    const TYPE_ID: &str = "whatsapp_conversation";
    if owl::Individual::get(conn, TYPE_IRI)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        let status = crate::core_ontology::status::resolve_active_status(conn)?;
        let widget_type = owl::Individual::new(TYPE_IRI);
        widget_type
            .assert(
                conn,
                "foundation:WidgetType",
                "Conversa do WhatsApp",
                "forum",
                ORIGIN,
            )
            .map_err(|error| error.to_string())?;
        for (predicate, object) in [
            (
                "foundation:widgetTypeId",
                Object::Literal {
                    value: TYPE_ID.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            (
                "foundation:widgetSupportedClass",
                Object::Literal {
                    value: "foundation:WhatsAppConversation".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            (
                "foundation:widgetDefaultWidth",
                Object::Literal {
                    value: "500".into(),
                    datatype: Some("xsd:decimal".into()),
                    language: None,
                },
            ),
            (
                "foundation:widgetDefaultHeight",
                Object::Literal {
                    value: "500".into(),
                    datatype: Some("xsd:decimal".into()),
                    language: None,
                },
            ),
            ("foundation:hasStatus", Object::Iri(status)),
        ] {
            widget_type
                .add_property(conn, predicate, vec![object], ORIGIN)
                .map_err(|error| error.to_string())?;
        }
    } else {
        for (predicate, value) in [
            ("foundation:widgetTypeId", TYPE_ID),
            (
                "foundation:widgetSupportedClass",
                "foundation:WhatsAppConversation",
            ),
        ] {
            set_whatsapp_widget_literal_if_changed(conn, TYPE_IRI, predicate, value)?;
        }
        set_whatsapp_widget_dimension_if_changed(conn, "foundation:widgetDefaultWidth", "500")?;
        set_whatsapp_widget_dimension_if_changed(conn, "foundation:widgetDefaultHeight", "500")?;
    }
    set_whatsapp_widget_literal_if_changed(
        conn,
        "foundation:WhatsAppConversation",
        "foundation:defaultWidgetType",
        TYPE_ID,
    )?;
    Ok(())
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
        ("foundation:WhatsAppContactIdentity", "WhatsApp Contact Identity", "contacts", "Contact identity scoped to a WhatsApp session."),
        ("foundation:WhatsAppIdentityNameObservation", "WhatsApp Identity Name Observation", "badge", "Name observation from WhatsApp."),
        ("foundation:WhatsAppIdentityAliasObservation", "WhatsApp Identity Alias Observation", "badge", "Alias association observation from WhatsApp."),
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

    ensure_whatsapp_conversation_widget_type(conn)?;

    // Outgoing message lifecycle uses the shared hasStatus property. These
    // stable application-owned Status individuals are seeded idempotently.
    for (iri, label) in [
        ("foundation:WhatsAppMessageSending", "Sending"),
        ("foundation:WhatsAppMessageSent", "Sent"),
        ("foundation:WhatsAppMessageDelivered", "Delivered"),
        ("foundation:WhatsAppMessageRead", "Read"),
        ("foundation:WhatsAppMessageFailed", "Failed"),
        ("foundation:WhatsAppMessageUnconfirmed", "Unconfirmed"),
    ] {
        if !crate::owl::Individual::exists(conn, iri).map_err(|e| e.to_string())? {
            crate::owl::Individual::new(iri)
                .assert_without_icon(conn, "foundation:Status", label, ORIGIN)
                .map_err(|e| e.to_string())?;
        }
    }
    sync_conversation_recovery_status(conn)?;
    let active_status = crate::core_ontology::status::resolve_active_status(conn)?;
    let mut allowed_statuses = owl::get_all_iri_properties(
        conn,
        "foundation:WhatsAppMessage",
        "foundation:allowedStatus",
    )
    .map_err(|e| e.to_string())?;
    for status in [
        active_status.as_str(),
        "foundation:WhatsAppMessageSending",
        "foundation:WhatsAppMessageSent",
        "foundation:WhatsAppMessageDelivered",
        "foundation:WhatsAppMessageRead",
        "foundation:WhatsAppMessageFailed",
        "foundation:WhatsAppMessageUnconfirmed",
    ] {
        if !allowed_statuses.iter().any(|existing| existing == status) {
            allowed_statuses.push(status.to_string());
        }
    }
    let allowed_refs = allowed_statuses
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    owl::replace_all_property_iris(
        conn,
        "foundation:WhatsAppMessage",
        "foundation:allowedStatus",
        &allowed_refs,
        ORIGIN,
    )
    .map_err(|e| e.to_string())?;

    sync_import_scope_schema(conn)?;
    sync_raw_event_schema(conn)?;
    sync_import_scope_calculated_properties(conn)?;
    sync_recovery_checkpoint_schema(conn)?;
    sync_recovery_request_schema(conn)?;
    sync_recovery_attempt_schema(conn)?;
    sync_contact_identity_schema(conn)?;
    sync_history_notification_schema(conn)?;
    sync_inbound_envelope_schema(conn)?;
    sync_local_sensitive_window_schema(conn)?;
    sync_raw_recovery_schema(conn)?;
    sync_inbound_stanza_schema(conn)?;
    sync_inbound_stanza_output_schema(conn)?;
    sync_history_occurrence_schema(conn)?;
    sync_structured_message_schema(conn)?;
    sync_extended_message_schema(conn)?;
    sync_message_context_schema(conn)?;
    sync_history_event_schema(conn)?;
    sync_media_part_schema(conn)?;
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
        ("foundation:whatsappMessageClientRequestId", "WhatsApp Message Client Request ID", "Stable idempotency key supplied by the local composer for one outgoing message intent.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageContent", "WhatsApp Message Content", "Text content received in the WhatsApp message.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageSender", "Remetente", "Person who authored the WhatsApp message.", "foundation:WhatsAppMessage", "foundation:Person", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageRecipient", "Destinatário", "Person or group conversation that received the WhatsApp message.", "foundation:WhatsAppMessage", "owl:Thing", PropertyType::ObjectProperty),
        ("foundation:whatsappParticipantKey", "WhatsApp Participant Key", "Stable source identifier used to match this person to the WhatsApp participant; never use as the displayed name.", "foundation:Person", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageTimestamp", "WhatsApp Message Timestamp", "Message event time reported by WhatsApp.", "foundation:WhatsAppMessage", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaType", "WhatsApp Message Media Type", "Kind of media referenced by the received message, without persisting transport credentials.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaStatus", "WhatsApp Message Media Status", "Download lifecycle for the original media attached to a WhatsApp message.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMediaDeclaredMimeType", "Tipo do arquivo", "MIME type declared by the source when present.", "foundation:WhatsAppMessage|foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMediaDeclaredName", "Nome do arquivo", "Original filename declared by the source when present.", "foundation:WhatsAppMessage|foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMediaDeclaredSize", "Tamanho", "Length in bytes declared by the source.", "foundation:WhatsAppMessage|foundation:WhatsAppStatus", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappMediaDuration", "Duração", "Playback duration declared by the source.", "foundation:WhatsAppMessage|foundation:WhatsAppStatus", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappMediaPixelWidth", "Largura", "Width in pixels declared by the source.", "foundation:WhatsAppMessage|foundation:WhatsAppStatus", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappMediaPixelHeight", "Altura", "Height in pixels declared by the source.", "foundation:WhatsAppMessage|foundation:WhatsAppStatus", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappMediaIsVoiceNote", "Mensagem de voz", "Indicates whether audio was sent as a voice note when specified.", "foundation:WhatsAppMessage|foundation:WhatsAppStatus", "xsd:boolean", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaRetryAttempts", "WhatsApp Message Media Retry Attempts", "Number of durable media download attempts made for this message.", "foundation:WhatsAppMessage", "xsd:integer", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageMediaRetryAfter", "WhatsApp Message Media Retry After", "Earliest time at which a retryable media download may be attempted again.", "foundation:WhatsAppMessage", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessagePayloadType", "WhatsApp Message Payload Type", "Top-level WhatsApp protobuf payload variant as received; distinct from media type.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageExtractionStatus", "WhatsApp Message Extraction Status", "Whether message content is available, pending extraction, unsupported, unavailable, or a protocol control event.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageRawPayload", "WhatsApp Message Raw Payload", "Locally preserved serialized protobuf payload for future inspection and reprocessing.", "foundation:WhatsAppMessage", "foundation:File", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageAttachment", "WhatsApp Message Attachment", "Original media file received with this WhatsApp message.", "foundation:WhatsAppMessage", "foundation:File", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageConversation", "WhatsApp Message Conversation", "Conversation that contains the received message.", "foundation:WhatsAppMessage", "foundation:WhatsAppConversation", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageImportScope", "WhatsApp Message Import Scope", "Authenticated WhatsApp account scope that supplied this message.", "foundation:WhatsAppMessage", "foundation:WhatsAppImportScope", PropertyType::ObjectProperty),
        ("foundation:whatsappMessageOrigin", "WhatsApp Message Origin", "Whether the message arrived from history synchronization or the live stream.", "foundation:WhatsAppMessage", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappMessageEditedAt", "WhatsApp Message Edited At", "Latest accepted source edit timestamp for this message; used to ignore stale edit replays.", "foundation:WhatsAppMessage", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusKey", "WhatsApp Status Key", "Stable identifier for a publication in the WhatsApp status feed.", "foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusAuthor", "Autor do status", "Person who published this WhatsApp status.", "foundation:WhatsAppStatus", "foundation:Person", PropertyType::ObjectProperty),
        ("foundation:whatsappStatusContent", "Conteúdo do status", "Text accompanying the WhatsApp status publication.", "foundation:WhatsAppStatus", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusPublishedAt", "Publicado em", "Timestamp at which the WhatsApp status was published.", "foundation:WhatsAppStatus", "xsd:dateTime", PropertyType::DatatypeProperty),
        ("foundation:whatsappStatusSession", "WhatsApp Session Status", "Status publication included in the session hub index; supports bounded date-ordered hub pages.", "foundation:WhatsAppStatus", "foundation:WhatsAppSession", PropertyType::ObjectProperty),
        ("foundation:whatsappStatusImportScope", "WhatsApp Status Import Scope", "Authenticated WhatsApp account scope that supplied this status.", "foundation:WhatsAppStatus", "foundation:WhatsAppImportScope", PropertyType::ObjectProperty),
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
        (PROTOCOL_PAYLOAD_PROPERTY, "WhatsApp Protocol Payload", "Serialized protocol state stored locally for session restoration.", PROTOCOL_RECORD_CLASS, "xsd:string", PropertyType::DatatypeProperty),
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
        let unit = match iri {
            "foundation:whatsappMediaDeclaredSize" => Some("unit:BYTE"),
            "foundation:whatsappMediaDuration" => Some("unit:SEC"),
            "foundation:whatsappMediaPixelWidth" | "foundation:whatsappMediaPixelHeight" => Some("unit:PIXEL"),
            _ if range == "xsd:integer" => Some("unit:Count"),
            _ => None,
        };
        if needs_assert {
            let domains = domain.split('|').collect::<Vec<_>>();
            Property::new(iri).assert(
                conn,
                kind,
                label,
                Some(comment),
                &domains,
                Some(range),
                unit,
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
                &[Triple::new(iri, "qudt:unit", Object::Iri(unit.unwrap_or("unit:Count").into()))],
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
        set_schema_version(conn, 16)?;
    }

    // The Inspector uses this marker for masking. Agent reads separately omit
    // the protocol payload and do not depend on the marker being present.
    let secret_marker_exists = owl::get_all_current_triples(conn, PROTOCOL_PAYLOAD_PROPERTY)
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
                PROTOCOL_PAYLOAD_PROPERTY,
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

/// Install the app-owned status used as an explicit, durable per-conversation
/// recovery request. Preserve every status already allowed by the ontology.
fn sync_conversation_recovery_status(conn: &mut Connection) -> Result<(), String> {
    const CLASS: &str = "foundation:WhatsAppConversation";
    let iri = CONVERSATION_RECOVERING_MESSAGES_STATUS;
    if !crate::owl::Individual::exists(conn, iri).map_err(|error| error.to_string())? {
        crate::owl::Individual::new(iri)
            .assert_without_icon(conn, "foundation:Status", "RecoveringMessages", ORIGIN)
            .map_err(|error| error.to_string())?;
    }
    let active = crate::core_ontology::status::resolve_active_status(conn)?;
    let mut allowed = owl::get_all_iri_properties(conn, CLASS, "foundation:allowedStatus")
        .map_err(|error| error.to_string())?;
    for status in [active.as_str(), iri] {
        if !allowed.iter().any(|value| value == status) {
            allowed.push(status.to_string());
        }
    }
    let refs = allowed.iter().map(String::as_str).collect::<Vec<_>>();
    owl::replace_all_property_iris(conn, CLASS, "foundation:allowedStatus", &refs, ORIGIN)
        .map_err(|error| error.to_string())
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
    let exists =
        crate::owl::Individual::exists(conn, SESSION_IRI).map_err(|error| error.to_string())?;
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
        // WhatsApp import totals are now generic calculated properties on the
        // account scope; the legacy session counter is intentionally not copied.
        set_schema_version(conn, 16)?;
    }
    Ok(())
}

pub(crate) fn hub_ordered_relationships() -> Vec<crate::owl::OrderedRelationshipRule> {
    vec![crate::owl::OrderedRelationshipRule {
        relation_predicate: "foundation:whatsappMessageConversation".into(),
        related_class_iri: "foundation:WhatsAppMessage".into(),
        order_predicate: "foundation:whatsappMessageTimestamp".into(),
    }]
}

// @story foundation:UserStory_1794857495179
// @ac foundation:AcceptanceCriterion_1798429482810
// @ac foundation:AcceptanceCriterion_1798429482879
pub(crate) fn persist_session_source_state(
    conn: &mut Connection,
    state: &str,
    authenticated_source: Option<&str>,
) -> Result<bool, String> {
    let connected_source = if state == "connected" {
        authenticated_source
    } else {
        None
    };
    owl::with_transaction(conn, |conn| {
        set_session_state(conn, state)?;
        let sources = owl::query_by_predicate_literal_value(
            conn, "foundation:integratedLibraryProvider", "whatsapp",
        ).map_err(|error| error.to_string())?.triples
            .into_iter().map(|triple| triple.subject).collect::<std::collections::BTreeSet<_>>();

        let mut published_connection = false;
        for source in sources {
            let literal = |conn: &Connection, predicate| {
                owl::get_literal_property(conn, &source, predicate).map_err(|error| error.to_string())
            };
            let account = literal(conn, "foundation:sourceAccountIdentifier")?;
            if !owl::is_instance_of(conn, &source, "foundation:DataSource")
                || literal(conn, "foundation:transportKind")?.as_deref()
                    != Some(crate::data_sync::integrated_library::TRANSPORT_INTEGRATED_LIBRARY)
                || !account.is_some_and(|account| {
                    crate::data_sync::integrated_library::data_source_iri("whatsapp", &account) == source
                })
            {
                continue;
            }
            let connected = connected_source == Some(source.as_str());
            if (literal(conn, "foundation:isConnected")?.as_deref() == Some("true")) != connected {
                owl::Individual::new(&source).add_property(
                    conn, "foundation:isConnected", vec![Object::Boolean(connected)], ORIGIN,
                ).map_err(|error| error.to_string())?;
            }
            published_connection |= connected;
        }
        Ok(published_connection)
    })
}

pub fn set_session_state(conn: &mut Connection, state: &str) -> Result<(), String> {
    let session = crate::owl::Individual::new(SESSION_IRI);
    let exists =
        crate::owl::Individual::exists(conn, SESSION_IRI).map_err(|error| error.to_string())?;
    if !exists {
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

    fn sync_test_schema(conn: &mut Connection) -> Result<(), String> {
        foundation_core::owl::seed_icon_library(conn);
        sync_schema(conn)
    }

    #[tokio::test]
    async fn datasync_connection_follows_authenticated_whatsapp_session_transitions() {
        use crate::core_ontology::data_sync::{get_data_source_status, list_data_source_statuses};
        use crate::data_sync::source::ensure_integrated_library_data_source;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("whatsapp-connection-state.sqlite");
        let mut conn = crate::eavto::initialize_db(&path).unwrap();
        sync_test_schema(&mut conn).unwrap();
        crate::core_ontology::data_sync::sync_schema(&mut conn).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, path);
        let first = ensure_integrated_library_data_source(&executor, "whatsapp", "test-account-a")
            .await.unwrap();
        let second = ensure_integrated_library_data_source(&executor, "whatsapp", "test-account-b")
            .await.unwrap();
        let imap = ensure_integrated_library_data_source(&executor, "imap", "test-mail")
            .await.unwrap();
        executor.write(move |conn| {
            let counts = [&first, &second, &imap].into_iter().flat_map(|source| {
                [
                    "foundation:dataSourcePendingRawRecordCount",
                    "foundation:dataSourceTransformedRawRecordCount",
                    "foundation:dataSourceErrorRawRecordCount",
                    "foundation:dataSourceSkippedRawRecordCount",
                ].into_iter().map(move |predicate| Triple::new(source, predicate, Object::Integer(0)))
            }).collect::<Vec<_>>();
            owl::assert_raw_triples_with_tx(conn, &counts, "test").map_err(|error| error.to_string())?;
            crate::core_ontology::data_sync::update_datasource_connection(conn, &imap, true, None)?;
            let check = |conn: &Connection, state, a, b| -> Result<(), String> {
                assert_eq!(session_state(conn)?.as_deref(), Some(state));
                assert_eq!(get_data_source_status(conn, &first)?.is_connected, a);
                assert_eq!(get_data_source_status(conn, &second)?.is_connected, b);
                assert!(get_data_source_status(conn, &imap)?.is_connected);
                let page = list_data_source_statuses(conn, 20, None)?;
                for (iri, expected) in [(&first, a), (&second, b), (&imap, true)] {
                    assert_eq!(page.items.iter().find(|row| &row.data_source_iri == iri).unwrap().is_connected, expected);
                }
                Ok(())
            };
            persist_session_source_state(conn, "connected", Some(&first))?;
            check(conn, "connected", true, false)?;
            persist_session_source_state(conn, "reconnecting", None)?;
            check(conn, "reconnecting", false, false)?;
            persist_session_source_state(conn, "connected", None)?;
            check(conn, "connected", false, false)?;
            persist_session_source_state(conn, "connected", Some(&imap))?;
            check(conn, "connected", false, false)?;
            persist_session_source_state(conn, "connected", Some(&first))?;
            check(conn, "connected", true, false)?;
            persist_session_source_state(conn, "connected", Some(&second))?;
            check(conn, "connected", false, true)?;
            persist_session_source_state(conn, "disconnected", None)?;
            check(conn, "disconnected", false, false)?;
            Ok(String::new())
        }).await.unwrap();
    }

    #[test]
    fn startup_schema_validation_does_not_enumerate_whatsapp_instances() {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::eavto::initialize_db(&dir.path().join("startup-whatsapp.sqlite")).unwrap();
        sync_test_schema(&mut conn).unwrap();
        let event_class = "foundation:WhatsAppRawEvent";
        let stanza_class = "foundation:WhatsAppInboundStanzaRecord";
        let facts: Vec<_> = (0..3000).map(|n| {
            let class = if n % 2 == 0 { event_class } else { stanza_class };
            Triple::new(format!("test:startup-record-{n}"), "rdf:type", Object::Iri(class.into()))
        }).collect();
        crate::eavto::store::assert_triples(&mut conn, &facts, "test").unwrap();

        let scanned = Arc::new(AtomicBool::new(false));
        let capture = Arc::clone(&scanned);
        conn.trace_v2(TraceEventCodes::SQLITE_TRACE_STMT, Some(move |event: TraceEvent<'_>| {
            if let TraceEvent::Stmt(statement, sql) = event {
                if sql.contains("MAX(tx) OVER")
                    && sql.contains("predicate = 'rdf:type' AND object =")
                    && statement.expanded_sql().is_some_and(|sql| {
                        sql.contains(event_class) || sql.contains(stanza_class)
                    })
                {
                    capture.store(true, Ordering::Relaxed);
                }
            }
        })).unwrap();
        sync_schema(&mut conn).unwrap();
        assert!(!scanned.load(Ordering::Relaxed), "schema validation enumerated WhatsApp instances");
        assert!(owl::Individual::exists(&conn, "test:startup-record-0").unwrap());
        assert!(owl::Individual::exists(&conn, "test:startup-record-2999").unwrap());

        Class::set_super_class(&mut conn, event_class, "foundation:AbstractContinuant", "test").unwrap();
        let error = sync_raw_event_schema(&mut conn).expect_err("wrong direct superclass");
        assert!(error.contains("Incompatible RAW event class"), "{error}");
    }

    #[test]
    fn recovering_messages_status_is_available_to_inspector_and_mcp_idempotently() {
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        owl::Class::new("foundation:Status")
            .assert(&mut conn, owl::ClassType::OwlClass, "Status", "category", None, "test")
            .unwrap();
        owl::Class::new("foundation:WhatsAppConversation")
            .assert(&mut conn, owl::ClassType::OwlClass, "WhatsApp conversation", "forum", Some("owl:Thing"), "test")
            .unwrap();
        owl::Property::new("foundation:allowedStatus")
            .assert(
                &mut conn,
                owl::PropertyType::ObjectProperty,
                "Allowed status",
                None,
                &["foundation:WhatsAppConversation"],
                Some("foundation:Status"),
                None,
                "test",
            )
            .unwrap();
        owl::Individual::new("test:ActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Active", "test")
            .unwrap();
        let active = crate::core_ontology::status::resolve_active_status(&conn).unwrap();
        let existing = ["test:ExistingConversationStatus"];
        owl::replace_all_property_iris(
            &mut conn,
            "foundation:WhatsAppConversation",
            "foundation:allowedStatus",
            &existing,
            "test",
        )
        .unwrap();

        sync_conversation_recovery_status(&mut conn).unwrap();
        sync_conversation_recovery_status(&mut conn).unwrap();
        let allowed = owl::get_all_iri_properties(
            &conn,
            "foundation:WhatsAppConversation",
            "foundation:allowedStatus",
        )
        .unwrap();
        assert!(allowed.iter().any(|iri| iri == &active));
        assert!(allowed
            .iter()
            .any(|iri| iri == CONVERSATION_RECOVERING_MESSAGES_STATUS));
        assert!(allowed.iter().any(|iri| iri == "test:ExistingConversationStatus"));
        assert_eq!(
            crate::owl::get_literal_property(
                &conn,
                CONVERSATION_RECOVERING_MESSAGES_STATUS,
                "rdfs:label",
            )
            .unwrap()
            .as_deref(),
            Some("RecoveringMessages")
        );
    }

    #[test]
    fn structured_message_schema_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("structured-schema.sqlite"),
        )
        .unwrap();
        sync_structured_message_schema(&mut conn).unwrap();
        let classes = [
            "foundation:WhatsAppLocationObservation",
            "foundation:WhatsAppPoll",
            "foundation:WhatsAppPollOption",
        ];
        let before = classes.map(|class| {
            owl::cardinality::get_class_cardinality_restrictions(&conn, class)
                .unwrap()
                .len()
        });
        sync_structured_message_schema(&mut conn).unwrap();
        let after = classes.map(|class| {
            owl::cardinality::get_class_cardinality_restrictions(&conn, class)
                .unwrap()
                .len()
        });
        assert_eq!(before, after);
        assert_eq!(
            Property::get(&conn, "foundation:whatsappLocationAccuracy")
                .unwrap()
                .unwrap()
                .unit
                .as_deref(),
            Some("unit:M")
        );
        assert_eq!(
            Property::get(&conn, "foundation:whatsappPollOptionOrdinal")
                .unwrap()
                .unwrap()
                .unit
                .as_deref(),
            Some("unit:UNITLESS")
        );
    }

    #[test]
    fn message_context_schema_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("context-schema.sqlite"))
                .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let before = owl::cardinality::get_class_cardinality_restrictions(
            &conn,
            "foundation:WhatsAppMessage",
        )
        .unwrap();
        sync_message_context_schema(&mut conn).unwrap();
        let after = owl::cardinality::get_class_cardinality_restrictions(
            &conn,
            "foundation:WhatsAppMessage",
        )
        .unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(
            Property::get(&conn, "foundation:whatsappEphemeralSettingTimestamp")
                .unwrap()
                .unwrap()
                .unit
                .as_deref(),
            Some("unit:SEC")
        );
    }

    #[test]
    fn inbound_stanza_output_schema_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("inbound-output-schema.sqlite"),
        )
        .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let class = "foundation:WhatsAppInboundStanzaOutput";
        let before = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        sync_inbound_stanza_output_schema(&mut conn).unwrap();
        let after = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        assert_eq!(before.len(), after.len());
        for iri in [
            "foundation:inboundOutputStanza",
            "foundation:inboundOutputPath",
            "foundation:inboundOutputOrdinal",
            "foundation:inboundOutputSignalJob",
            "foundation:inboundOutputKind",
            "foundation:inboundOutputState",
            "foundation:inboundOutputProof",
            "foundation:inboundOutputProofTx",
            "foundation:inboundOutputReplicaOf",
            "foundation:inboundOutputRuleVersion",
            "foundation:inboundStanzaManifestVersion",
            "foundation:inboundStanzaManifestDigest",
            "foundation:inboundStanzaManifestState",
            "foundation:inboundStanzaManifestCount",
            "foundation:inboundStanzaManifestGeneration",
            "foundation:inboundStanzaCompletedCount",
        ] {
            assert!(Property::get(&conn, iri).unwrap().is_some());
        }
    }

    #[test]
    fn inbound_envelope_schema_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("inbound-envelope-schema.sqlite"),
        )
        .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let class = "foundation:WhatsAppInboundEnvelopeJob";
        let before = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        sync_inbound_envelope_schema(&mut conn).unwrap();
        let after = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        assert_eq!(before.len(), after.len());
        for iri in [
            "foundation:inboundJobSession",
            "foundation:inboundJobStanzaKey",
            "foundation:inboundJobOrdinal",
            "foundation:inboundJobKind",
            "foundation:inboundJobPlaintextRecord",
            "foundation:inboundJobEnvelopeRecord",
            "foundation:inboundJobPaddingVersion",
            "foundation:inboundJobState",
            "foundation:inboundJobVersion",
        ] {
            assert!(Property::get(&conn, iri).unwrap().is_some());
        }
    }

    #[test]
    fn history_notification_schema_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("history-notification-schema.sqlite"),
        )
        .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let class = "foundation:WhatsAppHistoryNotificationJob";
        let before = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        sync_history_notification_schema(&mut conn).unwrap();
        let after = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        assert_eq!(before.len(), after.len());
        assert!(
            Property::get(&conn, "foundation:whatsappHistoryNotificationRawRecord")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn history_event_schema_is_additive_and_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("history-event-schema.sqlite"),
        )
        .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        for class in [
            "foundation:WhatsAppHistoryEventObservation",
            "foundation:WhatsAppReactionObservation",
            "foundation:WhatsAppReceiptObservation",
            "foundation:WhatsAppCallLogObservation",
            "foundation:WhatsAppCallParticipantObservation",
            "foundation:WhatsAppReceiptDeviceObservation",
        ] {
            assert!(Class::exists(&conn, class));
            let before =
                owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
            sync_history_event_schema(&mut conn).unwrap();
            let after = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
            assert_eq!(before.len(), after.len(), "{class}");
        }
        let restrictions = owl::cardinality::get_class_cardinality_restrictions(
            &conn,
            "foundation:WhatsAppReceiptDeviceObservation",
        )
        .unwrap();
        for property in [
            "foundation:whatsappReceiptDeviceReceipt",
            "foundation:whatsappReceiptDeviceListKind",
            "foundation:whatsappReceiptDevicePosition",
            "foundation:whatsappReceiptDeviceValue",
        ] {
            assert!(restrictions
                .iter()
                .any(|r| r.property_iri == property && r.min == Some(1)));
            assert!(restrictions
                .iter()
                .any(|r| r.property_iri == property && r.max == Some(1)));
        }
        let raw_restrictions =
            owl::cardinality::get_class_cardinality_restrictions(&conn, "foundation:RawDataRecord")
                .unwrap();
        assert!(raw_restrictions
            .iter()
            .any(|r| r.property_iri == "foundation:whatsappHistorySyncType" && r.max == Some(1)));
        assert!(!raw_restrictions
            .iter()
            .any(|r| r.property_iri == "foundation:whatsappHistorySyncType" && r.min.is_some()));
        let sync_type = Property::get(&conn, "foundation:whatsappHistorySyncType")
            .unwrap()
            .unwrap();
        assert_eq!(sync_type.domains, ["foundation:RawDataRecord"]);
        assert_eq!(sync_type.ranges, ["xsd:integer"]);
        assert_eq!(sync_type.unit.as_deref(), Some("unit:ONE"));
    }

    #[test]
    fn history_event_schema_rolls_back_on_incompatible_property() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("history-event-conflict.sqlite"),
        )
        .unwrap();
        let base = "foundation:WhatsAppHistoryEventObservation";
        Class::new(base)
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "History event",
                "history",
                Some("foundation:AbstractContinuant"),
                "test",
            )
            .unwrap();
        Property::new("foundation:whatsappHistoryEventEnvelopeFromMe")
            .assert(
                &mut conn,
                PropertyType::DatatypeProperty,
                "Invalid field",
                None,
                &[base],
                Some("xsd:string"),
                None,
                "test",
            )
            .unwrap();
        assert!(sync_history_event_schema(&mut conn).is_err());
        assert!(!Class::exists(
            &conn,
            "foundation:WhatsAppReactionObservation"
        ));
        let property = Property::get(&conn, "foundation:whatsappHistoryEventEnvelopeFromMe")
            .unwrap()
            .unwrap();
        assert_eq!(property.ranges, vec!["xsd:string".to_string()]);
    }

    #[test]
    fn history_attempt_schema_is_additive_and_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("attempt-schema.sqlite"))
                .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let class = "foundation:WhatsAppHistoryRecoveryAttempt";
        let before = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        sync_test_schema(&mut conn).unwrap();
        let after = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        assert_eq!(before.len(), after.len());
        for iri in [
            "foundation:whatsappRecoveryAttemptRequest",
            "foundation:whatsappRecoveryAttemptId",
            "foundation:whatsappRecoveryAttemptState",
            "foundation:whatsappRecoveryAttemptSentAt",
            "foundation:whatsappRecoveryAttemptNotBefore",
            "foundation:whatsappRecoveryAttemptResponseWaitUntil",
        ] {
            assert!(
                after
                    .iter()
                    .any(|r| r.property_iri == iri && r.max == Some(1)),
                "{iri}"
            );
        }
        for iri in [
            "foundation:whatsappRecoveryAttemptRequest",
            "foundation:whatsappRecoveryAttemptId",
            "foundation:whatsappRecoveryAttemptState",
        ] {
            assert!(
                after
                    .iter()
                    .any(|r| r.property_iri == iri && r.min == Some(1)),
                "{iri}"
            );
        }
        assert!(!after.iter().any(|r| r.property_iri
            == "foundation:whatsappRecoveryAttemptSentAt"
            && r.min.is_some_and(|n| n > 0)));
        assert!(!after.iter().any(|r| r.property_iri
            == "foundation:whatsappRecoveryAttemptNotBefore"
            && r.min.is_some_and(|n| n > 0)));
        assert!(!after.iter().any(|r| r.property_iri
            == "foundation:whatsappRecoveryAttemptResponseWaitUntil"
            && r.min.is_some_and(|n| n > 0)));
    }

    #[test]
    fn member_label_observation_schema_sync_is_additive_and_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("member-schema.sqlite"))
                .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let class = "foundation:WhatsAppGroupMemberLabelObservation";
        let before = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        sync_test_schema(&mut conn).unwrap();
        let after = owl::cardinality::get_class_cardinality_restrictions(&conn, class).unwrap();
        assert_eq!(before.len(), after.len());
        for iri in [
            "foundation:whatsappMemberLabelObservationMembership",
            "foundation:whatsappMemberLabelObservationSource",
            "foundation:whatsappMemberLabelObservationAction",
            "foundation:whatsappMemberLabelObservationValue",
            "foundation:whatsappMemberLabelObservationTimestamp",
        ] {
            assert!(
                after
                    .iter()
                    .any(|r| r.property_iri == iri && r.max == Some(1)),
                "{iri}"
            );
        }
        for iri in [
            "foundation:whatsappMemberLabelObservationMembership",
            "foundation:whatsappMemberLabelObservationSource",
            "foundation:whatsappMemberLabelObservationAction",
        ] {
            assert!(
                after
                    .iter()
                    .any(|r| r.property_iri == iri && r.min == Some(1)),
                "{iri}"
            );
        }
        for iri in [
            "foundation:whatsappMemberLabelObservationValue",
            "foundation:whatsappMemberLabelObservationTimestamp",
        ] {
            assert!(
                !after
                    .iter()
                    .any(|r| r.property_iri == iri && r.min.is_some_and(|value| value > 0)),
                "{iri}"
            );
        }
    }

    #[test]
    fn member_observation_schema_rolls_back_class_when_property_conflicts() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = foundation_core::eavto::initialize_db(
            &directory.path().join("member-schema-fail.sqlite"),
        )
        .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .unwrap();
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[Triple::new(
                "foundation:whatsappConversationContactIdentity",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".into()),
            )],
            "test",
        )
        .unwrap();
        assert!(sync_contact_identity_schema(&mut conn).is_err());
        assert!(!Class::exists(
            &conn,
            "foundation:WhatsAppGroupMemberLabelObservation"
        ));
        assert!(
            Property::get(&conn, "foundation:whatsappMemberLabelObservationAction")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn contact_name_schema_installs_and_upgrades_idempotently() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("name-schema.sqlite"))
                .unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let before = owl::cardinality::get_class_cardinality_restrictions(
            &conn,
            "foundation:WhatsAppIdentityNameObservation",
        )
        .unwrap();
        sync_test_schema(&mut conn).unwrap();
        let after = owl::cardinality::get_class_cardinality_restrictions(
            &conn,
            "foundation:WhatsAppIdentityNameObservation",
        )
        .unwrap();
        assert_eq!(before.len(), after.len());
        for iri in [
            "foundation:whatsappNameObservationIdentity",
            "foundation:whatsappNameObservationConversation",
            "foundation:whatsappNameObservationSession",
            "foundation:whatsappNameObservationSourceKey",
            "foundation:whatsappNameObservationSource",
            "foundation:whatsappNameObservationValue",
            "foundation:whatsappNameObservationTimestamp",
        ] {
            assert!(
                after
                    .iter()
                    .any(|r| r.property_iri == iri && r.max == Some(1)),
                "{iri}"
            );
        }
    }

    #[test]
    fn checkpoint_schema_sync_preserves_other_restrictions_and_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("schema.sqlite")).unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .unwrap();
        sync_test_schema(&mut conn).unwrap();
        owl::cardinality::add_class_max_cardinality(
            &mut conn,
            "foundation:WhatsAppConversation",
            "foundation:whatsappConversationKey",
            1,
            ORIGIN,
        )
        .unwrap();
        fn facts(conn: &Connection) -> Vec<String> {
            let mut result = Vec::new();
            let links = owl::query_by_entity_predicate(
                conn,
                "foundation:WhatsAppConversation",
                "rdfs:subClassOf",
            )
            .unwrap();
            for link in links.triples {
                result.push(format!("link:{:?}", link.object));
                if let Some(node) = link.object.as_iri().filter(|iri| iri.starts_with("_:")) {
                    for fact in owl::query_by_entity(conn, node).unwrap().triples {
                        result.push(format!("{node}:{}:{:?}", fact.predicate, fact.object));
                    }
                }
            }
            result.sort();
            result
        }
        let before = facts(&conn);
        sync_recovery_checkpoint_schema(&mut conn).unwrap();
        assert_eq!(facts(&conn), before);
        sync_recovery_checkpoint_schema(&mut conn).unwrap();
        assert_eq!(facts(&conn), before);
        let restrictions = owl::cardinality::get_class_cardinality_restrictions(
            &conn,
            "foundation:WhatsAppConversation",
        )
        .unwrap();
        for iri in [
            "foundation:whatsappRecoveryAnchorMessageId",
            "foundation:whatsappRecoveryAnchorTimestampMs",
            "foundation:whatsappRecoveryAnchorFromMe",
            "foundation:whatsappRecoveryCheckpointState",
        ] {
            assert!(restrictions
                .iter()
                .any(|r| r.property_iri == iri && r.max == Some(1)));
        }
    }

    #[test]
    fn ensure_session_matches_legacy_existence_for_partial_and_retracted_subject() {
        const CHILD_ENV: &str = "FOUNDATION_SESSION_EXISTS_TEST_DIR";
        let data_dir =
            dirs::data_local_dir().expect("fixture requires an isolated app-data directory");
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
        let mut conn =
            foundation_core::eavto::initialize_db(&database).expect("initialize fixture");
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "whatsapp-test")
            .expect("seed active status");
        sync_test_schema(&mut conn).expect("install WhatsApp schema");
        if crate::owl::Individual::get(&conn, SESSION_IRI)
            .unwrap()
            .is_some()
        {
            crate::owl::Individual::retract(&mut conn, SESSION_IRI, ORIGIN).unwrap();
        }
        let partial = crate::owl::Triple::new(
            SESSION_IRI,
            "rdfs:label",
            Object::Literal {
                value: "Partial session".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        );
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[partial.clone()], ORIGIN).unwrap();
        assert!(crate::owl::Individual::get(&conn, SESSION_IRI)
            .unwrap()
            .is_some());
        assert!(crate::owl::Individual::exists(&conn, SESSION_IRI).unwrap());
        assert!(ensure_session(&mut conn).is_err());
        assert!(
            crate::owl::query_by_entity_predicate(&conn, SESSION_IRI, "rdf:type")
                .unwrap()
                .triples
                .is_empty(),
            "partial subject must not be recreated"
        );
        crate::owl::retract_raw_triples(&mut conn, &[partial], ORIGIN).unwrap();
        assert!(!crate::owl::Individual::exists(&conn, SESSION_IRI).unwrap());
        ensure_session(&mut conn).expect("recreate fully retracted session");
        assert!(crate::owl::Individual::get(&conn, SESSION_IRI)
            .unwrap()
            .is_some());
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

        sync_test_schema(&mut conn).expect("install WhatsApp schema");
        sync_test_schema(&mut conn).expect("repeat WhatsApp schema sync");

        let direction = Property::get(&conn, "foundation:whatsappMessageDirectionState")
            .unwrap()
            .unwrap();
        assert_eq!(direction.domains, ["foundation:WhatsAppMessage"]);
        assert_eq!(direction.ranges, ["xsd:string"]);
        let restrictions = owl::cardinality::get_class_cardinality_restrictions(
            &conn,
            "foundation:WhatsAppMessage",
        )
        .unwrap();
        assert_eq!(
            restrictions
                .iter()
                .filter(
                    |r| r.property_iri == "foundation:whatsappMessageDirectionState"
                        && r.max == Some(1)
                )
                .count(),
            1
        );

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
        sync_test_schema(&mut conn).expect("install WhatsApp schema");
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
        sync_test_schema(&mut conn).expect("install WhatsApp schema");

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
        sync_test_schema(&mut conn).expect("install WhatsApp schema");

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
