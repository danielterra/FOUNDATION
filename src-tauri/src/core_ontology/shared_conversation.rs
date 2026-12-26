//! Shared direct conversations across external messaging channels.
//!
//! The caller must resolve a participant to a canonical `foundation:Person`
//! before calling this module. Source/account provenance belongs to the
//! caller's `foundation:SyncRecord` and is deliberately not inferred here.

use sha2::{Digest, Sha256};

use crate::owl::{
    get_all_iri_properties, get_iri_property, is_instance_of, query_by_predicate_object,
    Connection, Individual,
};

const CONVERSATION_CLASS: &str = "foundation:Conversation";
const PERSON_CLASS: &str = "foundation:Person";
const DIRECT_PEER: &str = "foundation:conversationDirectPeer";
const STATUS: &str = "foundation:hasStatus";

/// Ensure the shared properties used by channel transformations exist at startup.
pub fn sync_schema(conn: &mut Connection) -> Result<(), String> {
    use crate::owl::{Property, PropertyType};

    crate::owl::with_transaction(conn, |conn| {
        for (iri, label, comment, domain, range, kind) in [
            ("foundation:outgoingRequestId", "Outgoing Request ID", "Identifies a local outgoing message request.", "foundation:Message", "xsd:string", PropertyType::DatatypeProperty),
            ("foundation:outgoingTransportId", "Outgoing Transport ID", "The message identifier assigned by the transport.", "foundation:Message", "xsd:string", PropertyType::DatatypeProperty),
            ("foundation:outgoingTransportState", "Outgoing Transport State", "The state of the outgoing transport attempt.", "foundation:Message", "xsd:string", PropertyType::DatatypeProperty),
            ("foundation:widgetTypeId", "Widget Type ID", "Identifies the widget type.", "foundation:JsonRenderSpec", "xsd:string", PropertyType::DatatypeProperty),
            (DIRECT_PEER, "Direct Conversation Peer", "The confirmed other participant of a direct conversation.", CONVERSATION_CLASS, "foundation:AgentCapacity", PropertyType::ObjectProperty),
            ("foundation:messageDataSource", "Message Data Source", "The account-specific DataSource that supplied this message.", "foundation:Message", "foundation:DataSource", PropertyType::ObjectProperty),
            ("foundation:messageHtmlContent", "Message HTML Content", "The original formatted HTML body of a message, when provided by its source.", "foundation:Message", "xsd:string", PropertyType::DatatypeProperty),
        ] {
            let current = Property::get(conn, iri).map_err(|error| error.to_string())?;
            let (label, comment, mut domains) = if let Some(current) = current {
                if current.property_type != kind || current.ranges.iter().any(|value| value != range) {
                    return Err(format!("Shared conversation property {iri} has an incompatible type or range"));
                }
                (current.label.unwrap_or_else(|| label.into()), current.comment, current.domains)
            } else {
                (label.into(), Some(comment.into()), Vec::new())
            };
            if !domains.iter().any(|value| value == domain) {
                domains.push(domain.into());
            }
            let domain_refs = domains.iter().map(String::as_str).collect::<Vec<_>>();
            Property::new(iri)
                .assert(conn, kind, &label, comment.as_deref(), &domain_refs, Some(range), None, "shared_conversation_schema")
                .map_err(|error| format!("Shared conversation property {iri}: {error}"))?;
        }
        ensure_conversation_widgets(conn)?;
        // Data Sync requires an explicit allowed status for each created class.
        // Keep any other statuses configured for the shared classes.
        for (class, status) in [
            ("foundation:EmailAddress", "foundation:Status_1773183515321"),
            ("foundation:Person", "foundation:Status_1797789231006"),
            (CONVERSATION_CLASS, "foundation:Status_1773183515321"),
            ("foundation:ConversationThread", "foundation:Status_1773183515321"),
        ] {
            let mut allowed = crate::owl::get_all_iri_properties(conn, class, "foundation:allowedStatus")
                .map_err(|error| error.to_string())?;
            if !allowed.iter().any(|value| value == status) {
                allowed.push(status.into());
                let refs = allowed.iter().map(String::as_str).collect::<Vec<_>>();
                crate::owl::replace_all_property_iris(conn, class, "foundation:allowedStatus", &refs, "shared_conversation_schema")
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    })
}

/// Resolve the exact WhatsApp route recorded by Data Sync for a conversation.
/// Reject ambiguous routes instead of choosing an account implicitly.
pub(crate) fn whatsapp_route(conn: &Connection, conversation: &str) -> Result<Option<(String, String)>, String> {
    if !is_instance_of(conn, conversation, CONVERSATION_CLASS) {
        return Ok(None);
    }
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    let mut routes = Vec::new();
    let mut cursor = None;
    loop {
      let records = crate::owl::get_backlinks_page(conn, conversation, "foundation:mapsToThing",
          Some("foundation:SyncRecord"), cursor, 100, snapshot)?;
      if records.is_empty() { break; }
      cursor = records.last().map(|(iri, tx)| (*tx, iri.clone()));
      for (record, _) in records {
        let Some(source) = get_iri_property(conn, &record, "foundation:belongsToDataSource").map_err(|e| e.to_string())? else { continue };
        if crate::owl::get_literal_property(conn, &source, "foundation:integratedLibraryProvider").map_err(|e| e.to_string())?.as_deref() != Some("whatsapp") { continue; }
        let Some(external) = crate::owl::get_literal_property(conn, &record, "foundation:externalId").map_err(|e| e.to_string())? else { continue };
        let prefix = format!("conversation|{}|", hex::encode(Sha256::digest(source.as_bytes())));
        if let Some(chat) = external.strip_prefix(&prefix).filter(|chat| !chat.is_empty() && !chat.ends_with("@broadcast")) {
            routes.push((source, chat.to_string()));
        }
      }
    }
    routes.sort();
    routes.dedup();
    match routes.as_slice() {
        [] => Ok(None),
        [route] => Ok(Some(route.clone())),
        _ => Err("The conversation has multiple WhatsApp routes".into()),
    }
}

fn ensure_conversation_widgets(conn: &mut Connection) -> Result<(), String> {
    use crate::owl::{self, Class, ClassType, Property, PropertyType};

    const INBOX_CLASS: &str = "foundation:ConversationInbox";
    const INBOX: &str = "foundation:ConversationInbox_1798113184080";
    const CONVERSATION_SPEC: &str = "foundation:JsonRenderSpec_1798043244585";
    const INBOX_SPEC: &str = "foundation:JsonRenderSpec_1798113200359";
    const ORIGIN: &str = "shared_conversation_schema";

    for (iri, label, comment) in [
        ("foundation:ConversationThread", "Conversation Thread", "A discussion within a conversation. Its topic is a display label, not an identity key."),
        ("foundation:CommunicationMedium", "Communication Medium", "The channel through which a message is transmitted."),
    ] {
        if !Class::exists(conn, iri) {
            Class::new(iri).assert(conn, ClassType::OwlClass, label, "forum", Some("foundation:AbstractContinuant"), ORIGIN)
                .map_err(|error| error.to_string())?;
            let _ = comment;
        }
    }
    for (iri, label, domain, range, kind) in [
        ("foundation:threadConversation", "Thread Conversation", "foundation:ConversationThread", CONVERSATION_CLASS, PropertyType::ObjectProperty),
        ("foundation:threadTopic", "Thread Topic", "foundation:ConversationThread", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:messageThread", "Message Thread", "foundation:Message", "foundation:ConversationThread", PropertyType::ObjectProperty),
        ("foundation:transmittedVia", "Transmitted Via", "foundation:Message", "foundation:CommunicationMedium", PropertyType::ObjectProperty),
        ("foundation:mediumName", "Medium Name", "foundation:CommunicationMedium", "xsd:string", PropertyType::DatatypeProperty),
        ("foundation:mediumType", "Medium Type", "foundation:CommunicationMedium", "xsd:string", PropertyType::DatatypeProperty),
    ] {
        let current = Property::get(conn, iri).map_err(|error| error.to_string())?;
        let (label, comment, mut domains) = if let Some(current) = current {
            if current.property_type != kind || current.ranges.iter().any(|value| value != range) {
                return Err(format!("Shared conversation property {iri} has an incompatible type or range"));
            }
            (current.label.unwrap_or_else(|| label.into()), current.comment, current.domains)
        } else {
            (label.into(), None, Vec::new())
        };
        if !domains.iter().any(|value| value == domain) { domains.push(domain.into()); }
        let refs = domains.iter().map(String::as_str).collect::<Vec<_>>();
        Property::new(iri).assert(conn, kind, &label, comment.as_deref(), &refs, Some(range), None, ORIGIN)
            .map_err(|error| error.to_string())?;
    }
    if !Class::exists(conn, INBOX_CLASS) {
        Class::new(INBOX_CLASS)
            .assert(conn, ClassType::OwlClass, "Conversation Inbox", "forum", Some("foundation:AbstractContinuant"), ORIGIN)
            .map_err(|error| error.to_string())?;
    }
    for (iri, label, domain, range, query) in [
        ("foundation:inboxConversations", "Conversations", INBOX_CLASS, CONVERSATION_CLASS, serde_json::json!({
            "targetClass": CONVERSATION_CLASS,
            "filters": [{"propertyIri": "rdf:type", "operator": "eq", "value": CONVERSATION_CLASS}]
        })),
        ("foundation:conversationLatestMessage", "Latest Message", CONVERSATION_CLASS, "foundation:Message", serde_json::json!({
            "targetClass": "foundation:Message",
            "filters": [{"propertyIri": "foundation:partOfConversation", "operator": "eq", "value": "{{self.iri}}"}],
            "orderBy": [{"propertyIri": "foundation:sentAt", "direction": "desc"}],
            "limit": 1
        })),
    ] {
        let current = Property::get(conn, iri).map_err(|error| error.to_string())?;
        let (label, comment, mut domains) = if let Some(current) = current {
            if current.property_type != PropertyType::ObjectProperty || current.ranges.iter().any(|value| value != range) {
                return Err(format!("Shared conversation query {iri} has an incompatible type or range"));
            }
            (current.label.unwrap_or_else(|| label.into()), current.comment, current.domains)
        } else {
            (label.into(), None, Vec::new())
        };
        if !domains.iter().any(|value| value == domain) {
            domains.push(domain.into());
        }
        let refs = domains.iter().map(String::as_str).collect::<Vec<_>>();
        Property::new(iri).assert(conn, PropertyType::ObjectProperty, &label, comment.as_deref(), &refs, Some(range), None, ORIGIN)
            .map_err(|error| error.to_string())?;
        let query_text = query.to_string();
        let config = owl::query_property::parse_query_config(&query_text).map_err(|error| error.to_string())?;
        owl::query_property::validate_query_config(conn, &config).map_err(|error| format!("{iri}: {error}"))?;
        match owl::get_literal_property(conn, iri, "foundation:queryConfig").map_err(|error| error.to_string())? {
            Some(existing) => {
                let existing: serde_json::Value = serde_json::from_str(&existing).map_err(|error| format!("{iri}: {error}"))?;
                if existing != query {
                    return Err(format!("Shared conversation query {iri} has a conflicting queryConfig"));
                }
            }
            None => Individual::new(iri).add_property(conn, "foundation:queryConfig", vec![crate::owl::Object::Literal {
                value: query_text, datatype: Some("xsd:string".into()), language: None,
            }], ORIGIN).map_err(|error| error.to_string())?,
        }
    }
    let status = crate::core_ontology::status::resolve_active_status(conn)?;
    const EMAIL_MEDIUM: &str = "foundation:CommunicationMedium_1798114393256";
    if !Individual::exists(conn, EMAIL_MEDIUM).map_err(|error| error.to_string())? {
        let medium = Individual::new(EMAIL_MEDIUM);
        medium.assert_without_icon(conn, "foundation:CommunicationMedium", "Email", ORIGIN).map_err(|error| error.to_string())?;
        for (predicate, value) in [("foundation:mediumName", "Email"), ("foundation:mediumType", "email")] {
            medium.add_property(conn, predicate, vec![owl::Object::Literal {
                value: value.into(), datatype: Some("xsd:string".into()), language: None,
            }], ORIGIN).map_err(|error| error.to_string())?;
        }
        medium.add_property(conn, STATUS, vec![owl::Object::Iri(status.clone())], ORIGIN).map_err(|error| error.to_string())?;
    } else if !owl::is_instance_of(conn, EMAIL_MEDIUM, "foundation:CommunicationMedium") {
        return Err(format!("{EMAIL_MEDIUM} is not a CommunicationMedium"));
    }
    if !Individual::exists(conn, INBOX).map_err(|error| error.to_string())? {
        let inbox = Individual::new(INBOX);
        inbox.assert_without_icon(conn, INBOX_CLASS, "Conversas", ORIGIN).map_err(|error| error.to_string())?;
        inbox.add_property(conn, STATUS, vec![owl::Object::Iri(status.clone())], ORIGIN).map_err(|error| error.to_string())?;
    } else if !owl::is_instance_of(conn, INBOX, INBOX_CLASS) {
        return Err(format!("{INBOX} is not a ConversationInbox"));
    }
    for (iri, target, label, source, pins) in [
        (CONVERSATION_SPEC, CONVERSATION_CLASS, "Conversation", include_str!("../../../src/lib/json-render/semantic/conversation-view.json"), &["Information_v1", "Records_v4", "Transcription_v8"][..]),
        (INBOX_SPEC, INBOX, "Conversations", include_str!("../../../src/lib/json-render/semantic/conversation-inbox.json"), &["Records_v4"][..]),
    ] {
        if Individual::exists(conn, iri).map_err(|error| error.to_string())? {
            if !owl::is_instance_of(conn, iri, "foundation:JsonRenderSpec") || owl::get_iri_property(conn, iri, "foundation:rendersEntity").map_err(|error| error.to_string())?.as_deref() != Some(target) {
                return Err(format!("Shared conversation specification {iri} has a conflicting target"));
            }
            // Upgrade only the exact bundled inbox. Preserve customized specifications.
            if iri == INBOX_SPEC
                && owl::get_literal_property(conn, iri, "foundation:specSource").map_err(|error| error.to_string())?
                    .and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
                    == serde_json::from_str::<serde_json::Value>(include_str!("../../../src/lib/json-render/semantic/conversation-inbox-v3.json")).ok()
            {
                let spec = Individual::new(iri);
                spec.replace_property_literals(conn, "foundation:specSource", vec![owl::Object::Literal {
                    value: source.trim().into(), datatype: Some("rdf:JSON".into()), language: None
                }], ORIGIN).map_err(|error| error.to_string())?;
                let old = "foundation:SemanticComponentDefinition_Records_v3";
                let existing_pins = owl::get_all_iri_properties(conn, iri, "foundation:usesComponentContract").map_err(|error| error.to_string())?;
                if existing_pins.iter().any(|value| value == old) {
                    Individual::clear_property(conn, iri, "foundation:usesComponentContract", ORIGIN).map_err(|error| error.to_string())?;
                    let updated = existing_pins.into_iter().map(|pin| owl::Object::Iri(if pin == old { "foundation:SemanticComponentDefinition_Records_v4".into() } else { pin })).collect();
                    spec.add_property(conn, "foundation:usesComponentContract", updated, ORIGIN).map_err(|error| error.to_string())?;
                }
            }
            continue;
        }
        let spec = Individual::new(iri);
        spec.assert_without_icon(conn, "foundation:JsonRenderSpec", label, ORIGIN).map_err(|error| error.to_string())?;
        for (predicate, values) in [
            (STATUS, vec![owl::Object::Iri(status.clone())]),
            ("foundation:rendersEntity", vec![owl::Object::Iri(target.into())]),
            ("foundation:specSource", vec![owl::Object::Literal { value: source.trim().into(), datatype: Some("rdf:JSON".into()), language: None }]),
            ("foundation:widgetTypeId", vec![owl::Object::Literal { value: "semantic_json_render".into(), datatype: Some("xsd:string".into()), language: None }]),
            ("foundation:usesComponentContract", pins.iter().map(|pin| owl::Object::Iri(format!("foundation:SemanticComponentDefinition_{pin}"))).collect()),
        ] {
            spec.add_property(conn, predicate, values, ORIGIN).map_err(|error| error.to_string())?;
        }
    }
    for (class, spec) in [(CONVERSATION_CLASS, CONVERSATION_SPEC), (INBOX_CLASS, INBOX_SPEC)] {
        if owl::get_literal_property(conn, class, "foundation:defaultWidgetType").map_err(|error| error.to_string())?.is_none() {
            Individual::new(class).add_property(conn, "foundation:defaultWidgetType", vec![owl::Object::Literal {
                value: "semantic_json_render".into(), datatype: Some("xsd:string".into()), language: None,
            }], ORIGIN).map_err(|error| error.to_string())?;
        }
        match owl::get_iri_property(conn, class, "foundation:defaultWidgetSpec").map_err(|error| error.to_string())? {
            None => Individual::new(class).add_property(conn, "foundation:defaultWidgetSpec", vec![owl::Object::Iri(spec.into())], ORIGIN).map_err(|error| error.to_string())?,
            Some(_) => {}
        }
    }
    Ok(())
}

/// Finds or creates the unique direct conversation for a previously resolved
/// Person IRI. The lookup and creation run under `BEGIN IMMEDIATE`, so writers
/// from different channels serialize and cannot create parallel conversations.
/// Existing duplicates or malformed peer assignments are reported as conflicts;
/// this helper never merges or rewrites existing conversations.
pub fn resolve_or_create_direct_conversation(
    conn: &mut Connection,
    person_iri: &str,
) -> Result<String, String> {
    if person_iri.trim().is_empty() {
        return Err("Direct conversation requires a resolved Person IRI".into());
    }

    crate::owl::with_transaction(conn, |conn| {
        resolve_or_create_direct_conversation_in_transaction(conn, person_iri)
    })
}

/// Resolves or creates a direct conversation without opening a transaction.
/// Call only from the caller's existing transaction so the conversation can be
/// committed atomically with its message, RAW record, and SyncRecord.
pub fn resolve_or_create_direct_conversation_in_transaction(
    conn: &mut Connection,
    person_iri: &str,
) -> Result<String, String> {
    if person_iri.trim().is_empty() {
        return Err("Direct conversation requires a resolved Person IRI".into());
    }
    if !is_instance_of(conn, person_iri, PERSON_CLASS) {
        return Err("Direct conversation peer is not a foundation:Person".into());
    }

    let matching_subjects = query_by_predicate_object(conn, DIRECT_PEER, person_iri)
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .map(|triple| triple.subject)
        .collect::<std::collections::BTreeSet<_>>();
    let mut matches = Vec::with_capacity(matching_subjects.len());
    for conversation_iri in matching_subjects {
        if !is_instance_of(conn, &conversation_iri, CONVERSATION_CLASS) {
            return Err(format!(
                "Direct peer link {conversation_iri} is not a foundation:Conversation"
            ));
        }
        let peers = get_all_iri_properties(conn, &conversation_iri, DIRECT_PEER)
            .map_err(|error| error.to_string())?;
        if peers.len() != 1 || peers[0] != person_iri {
            return Err(format!(
                "Direct conversation {conversation_iri} has conflicting direct peers"
            ));
        }
        matches.push(conversation_iri);
    }

    match matches.as_slice() {
        [conversation_iri] => return Ok(conversation_iri.clone()),
        [] => {}
        _ => {
            return Err(format!(
                "Multiple direct conversations already exist for Person {person_iri}"
            ));
        }
    }

    let mut digest = Sha256::new();
    digest.update(person_iri.as_bytes());
    let conversation_iri = format!(
        "foundation:DirectConversation_{}",
        hex::encode(digest.finalize())
    );
    if get_iri_property(conn, &conversation_iri, "rdf:type")
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err("Deterministic direct conversation IRI is occupied by another entity".into());
    }

    let status = crate::core_ontology::status::resolve_active_status(conn)?;
    crate::core_ontology::status::validate_allowed_status(conn, CONVERSATION_CLASS, &status)
        .map_err(|error| error.to_string())?;
    let conversation = Individual::new(&conversation_iri);
    conversation
        .assert_without_icon(
            conn,
            CONVERSATION_CLASS,
            "Direct conversation",
            "shared_conversation",
        )
        .map_err(|error| format!("Create direct conversation: {error}"))?;
    conversation
        .add_property(
            conn,
            DIRECT_PEER,
            vec![crate::owl::Object::Iri(person_iri.to_string())],
            "shared_conversation",
        )
        .map_err(|error| format!("Set direct conversation peer: {error}"))?;
    conversation
        .add_property(
            conn,
            STATUS,
            vec![crate::owl::Object::Iri(status)],
            "shared_conversation",
        )
        .map_err(|error| format!("Set direct conversation status: {error}"))?;

    Ok(conversation_iri)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::eavto::{store, Object, Triple};
    use crate::owl::{Class, ClassType, Property, PropertyType};
    use std::sync::{Arc, Barrier};

    const ACTIVE_STATUS: &str = "foundation:Status_1773183515321";

    #[test]
    fn shared_widgets_install_without_replacing_existing_specs() {
        let mut conn = setup_test_db();
        crate::owl::seed_icon_library(&mut conn);
        configure_test_schema(&mut conn);
        Property::new("rdf:type").assert(&mut conn, PropertyType::ObjectProperty, "type", None, &["rdfs:Resource"], Some("rdfs:Class"), None, "test").unwrap();
        for (iri, label) in [("foundation:Message", "Message"), ("foundation:JsonRenderSpec", "Json Render Spec")] {
            Class::new(iri).assert(&mut conn, ClassType::OwlClass, label, "circle", Some("owl:Thing"), "test").unwrap();
        }
        for (iri, kind, range) in [
            ("foundation:partOfConversation", PropertyType::ObjectProperty, CONVERSATION_CLASS),
            ("foundation:sentAt", PropertyType::DatatypeProperty, "xsd:dateTime"),
            ("foundation:rendersEntity", PropertyType::ObjectProperty, "owl:Thing"),
            ("foundation:usesComponentContract", PropertyType::ObjectProperty, "owl:Thing"),
            ("foundation:specSource", PropertyType::DatatypeProperty, "rdf:JSON"),
            ("foundation:widgetTypeId", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:defaultWidgetType", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:defaultWidgetSpec", PropertyType::ObjectProperty, "owl:Thing"),
            ("foundation:hasStatus", PropertyType::ObjectProperty, "foundation:Status"),
        ] {
            Property::new(iri).assert(&mut conn, kind, iri, None, &["owl:Thing"], Some(range), None, "test").unwrap();
        }
        for pin in ["Information_v1", "Records_v4", "Transcription_v8"] {
            Individual::new(&format!("foundation:SemanticComponentDefinition_{pin}"))
                .assert_without_icon(&mut conn, "owl:Thing", pin, "test").unwrap();
        }
        sync_schema(&mut conn).unwrap();
        let spec = "foundation:JsonRenderSpec_1798113200359";
        let before = crate::owl::get_literal_property(&conn, spec, "foundation:specSource").unwrap();
        sync_schema(&mut conn).unwrap();
        assert!(before.is_some());
        assert_eq!(before, crate::owl::get_literal_property(&conn, spec, "foundation:specSource").unwrap());
        assert_eq!(get_iri_property(&conn, "foundation:ConversationInbox", "foundation:defaultWidgetSpec").unwrap().as_deref(), Some(spec));
        assert!(crate::owl::is_instance_of(&conn, "foundation:CommunicationMedium_1798114393256", "foundation:CommunicationMedium"));
        assert_eq!(crate::owl::get_literal_property(&conn, "foundation:CommunicationMedium_1798114393256", "foundation:mediumType").unwrap().as_deref(), Some("email"));
        for iri in ["foundation:threadConversation", "foundation:threadTopic", "foundation:messageThread", "foundation:transmittedVia"] {
            assert!(Property::get(&conn, iri).unwrap().is_some());
        }
    }

    #[test]
    fn shared_schema_installs_and_reuses_message_properties() {
        let mut conn = configured_test_db();
        Class::new("foundation:JsonRenderSpec").assert(&mut conn, ClassType::OwlClass,
            "Json Render Spec", "circle", Some("owl:Thing"), "test").unwrap();
        Property::new("foundation:sentAt").assert(&mut conn, PropertyType::DatatypeProperty,
            "Sent at", None, &["foundation:Message"], Some("xsd:dateTime"), None, "test").unwrap();
        for (iri, kind, range) in [
            ("foundation:rendersEntity", PropertyType::ObjectProperty, "owl:Thing"),
            ("foundation:usesComponentContract", PropertyType::ObjectProperty, "owl:Thing"),
            ("foundation:specSource", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:defaultWidgetType", PropertyType::DatatypeProperty, "xsd:string"),
            ("foundation:defaultWidgetSpec", PropertyType::ObjectProperty, "owl:Thing"),
        ] {
            Property::new(iri).assert(&mut conn, kind, iri, None, &["owl:Thing"], Some(range), None, "test").unwrap();
        }
        for pin in ["Information_v1", "Records_v4", "Transcription_v8"] {
            Individual::new(&format!("foundation:SemanticComponentDefinition_{pin}"))
                .assert_without_icon(&mut conn, "owl:Thing", pin, "test").unwrap();
        }
        sync_schema(&mut conn).unwrap();
        sync_schema(&mut conn).unwrap();
        for (iri, kind, domain, range) in [
            (DIRECT_PEER, PropertyType::ObjectProperty, CONVERSATION_CLASS, "foundation:AgentCapacity"),
            ("foundation:messageDataSource", PropertyType::ObjectProperty, "foundation:Message", "foundation:DataSource"),
            ("foundation:messageHtmlContent", PropertyType::DatatypeProperty, "foundation:Message", "xsd:string"),
        ] {
            let property = crate::owl::Property::get(&conn, iri).unwrap().unwrap();
            assert_eq!(property.property_type, kind);
            assert!(property.domains.iter().any(|value| value == domain));
            assert!(property.ranges.iter().any(|value| value == range));
        }
    }

    fn configure_test_schema(conn: &mut Connection) {
        for (iri, label, parent) in [
            ("foundation:AgentCapacity", "Agent capacity", "owl:Thing"),
            (PERSON_CLASS, "Person", "foundation:AgentCapacity"),
            ("foundation:EmailAddress", "Email address", "owl:Thing"),
            ("foundation:Message", "Shared message", "owl:Thing"),
            (CONVERSATION_CLASS, "Conversation", "owl:Thing"),
            ("foundation:Status", "Status", "owl:Thing"),
            ("test:Message", "Message", "owl:Thing"),
        ] {
            Class::new(iri)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    label,
                    "circle",
                    Some(parent),
                    "test_schema",
                )
                .unwrap();
        }
        for (iri, label, domains, range) in [
            ("rdf:type", "type", vec!["rdfs:Resource"], "rdfs:Class"),
            (
                "foundation:allowedStatus",
                "Allowed status",
                vec!["owl:Class"],
                "foundation:Status",
            ),
            (STATUS, "Status", vec!["owl:Thing"], "foundation:Status"),
            (
                DIRECT_PEER,
                "Direct peer",
                vec![CONVERSATION_CLASS],
                "foundation:AgentCapacity",
            ),
            (
                "foundation:partOfConversation",
                "Part of conversation",
                vec!["test:Message"],
                CONVERSATION_CLASS,
            ),
        ] {
            Property::new(iri)
                .assert(
                    conn,
                    PropertyType::ObjectProperty,
                    label,
                    None,
                    &domains,
                    Some(range),
                    None,
                    "test_schema",
                )
                .unwrap();
        }
        Individual::new(ACTIVE_STATUS)
            .assert_without_icon(conn, "foundation:Status", "Ativo", "test_schema")
            .unwrap();
        Individual::new(CONVERSATION_CLASS)
            .add_property(
                conn,
                "foundation:allowedStatus",
                vec![Object::Iri(ACTIVE_STATUS.into())],
                "test_schema",
            )
            .unwrap();
    }

    fn configured_test_db() -> Connection {
        let mut conn = setup_test_db();
        configure_test_schema(&mut conn);
        conn
    }

    fn person(conn: &mut Connection, iri: &str) {
        store::assert_triples(
            conn,
            &[Triple::new(
                iri,
                "rdf:type",
                Object::Iri(PERSON_CLASS.into()),
            )],
            "test",
        )
        .unwrap();
    }

    #[test]
    fn creates_once_and_reuses_direct_conversation_across_calls() {
        let mut conn = configured_test_db();
        person(&mut conn, "test:Person_1");

        let first = resolve_or_create_direct_conversation(&mut conn, "test:Person_1").unwrap();
        let second = resolve_or_create_direct_conversation(&mut conn, "test:Person_1").unwrap();

        assert_eq!(first, second);
        assert!(is_instance_of(&conn, &first, CONVERSATION_CLASS));
        assert_eq!(
            get_all_iri_properties(&conn, &first, DIRECT_PEER).unwrap(),
            vec!["test:Person_1"]
        );
        assert_eq!(
            get_iri_property(&conn, &first, STATUS).unwrap().as_deref(),
            Some(ACTIVE_STATUS)
        );
    }

    #[test]
    fn rejects_non_person_without_creating_conversation() {
        let mut conn = configured_test_db();
        let error = resolve_or_create_direct_conversation(&mut conn, "test:Unknown").unwrap_err();
        assert!(error.contains("not a foundation:Person"));
        assert!(crate::owl::Class::get_instances(&conn, CONVERSATION_CLASS)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn rejects_existing_duplicate_conversations_without_merging() {
        let mut conn = configured_test_db();
        person(&mut conn, "test:Person_1");
        for iri in ["test:Conversation_A", "test:Conversation_B"] {
            let conversation = Individual::new(iri);
            conversation
                .assert_without_icon(&mut conn, CONVERSATION_CLASS, "Existing", "test")
                .unwrap();
            conversation
                .add_property(
                    &mut conn,
                    DIRECT_PEER,
                    vec![Object::Iri("test:Person_1".into())],
                    "test",
                )
                .unwrap();
        }

        let error = resolve_or_create_direct_conversation(&mut conn, "test:Person_1").unwrap_err();
        assert!(error.contains("Multiple direct conversations"));
        assert_eq!(
            crate::owl::Class::get_instances(&conn, CONVERSATION_CLASS)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn rejects_direct_peer_link_on_non_conversation_entity() {
        let mut conn = configured_test_db();
        person(&mut conn, "test:Person_1");
        store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:OtherEntity",
                DIRECT_PEER,
                Object::Iri("test:Person_1".into()),
            )],
            "test",
        )
        .unwrap();

        let error = resolve_or_create_direct_conversation(&mut conn, "test:Person_1").unwrap_err();
        assert!(error.contains("is not a foundation:Conversation"));
    }

    #[test]
    fn in_transaction_helper_can_commit_conversation_with_caller_facts() {
        let mut conn = configured_test_db();
        person(&mut conn, "test:Person_1");

        let conversation_iri = crate::owl::with_transaction(&mut conn, |conn| {
            let conversation_iri =
                resolve_or_create_direct_conversation_in_transaction(conn, "test:Person_1")?;
            let message = Individual::new("test:Message_1");
            message
                .assert_without_icon(conn, "test:Message", "Message", "test")
                .map_err(|error| error.to_string())?;
            message
                .add_property(
                    conn,
                    "foundation:partOfConversation",
                    vec![Object::Iri(conversation_iri.clone())],
                    "test",
                )
                .map_err(|error| error.to_string())?;
            Ok(conversation_iri)
        })
        .unwrap();

        assert!(is_instance_of(&conn, &conversation_iri, CONVERSATION_CLASS));
        assert_eq!(
            get_iri_property(&conn, "test:Message_1", "foundation:partOfConversation")
                .unwrap()
                .as_deref(),
            Some(conversation_iri.as_str())
        );
    }

    #[test]
    fn concurrent_channel_creates_serialize_to_one_conversation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("shared-conversation.sqlite");
        let mut conn = crate::owl::initialize_db(&path).unwrap();
        configure_test_schema(&mut conn);
        person(&mut conn, "test:Person_1");
        drop(conn);

        let barrier = Arc::new(Barrier::new(2));
        let handles = (0..2)
            .map(|_| {
                let path = path.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let mut conn = Connection::open(path).unwrap();
                    conn.busy_timeout(std::time::Duration::from_secs(10))
                        .unwrap();
                    barrier.wait();
                    resolve_or_create_direct_conversation(&mut conn, "test:Person_1").unwrap()
                })
            })
            .collect::<Vec<_>>();
        let results = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();

        assert_eq!(results[0], results[1]);
        let conn = Connection::open(path).unwrap();
        assert_eq!(
            query_by_predicate_object(&conn, DIRECT_PEER, "test:Person_1")
                .unwrap()
                .triples
                .into_iter()
                .map(|triple| triple.subject)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            1
        );
    }
}
