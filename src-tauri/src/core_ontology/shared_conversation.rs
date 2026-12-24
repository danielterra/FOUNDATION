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
        Ok(())
    })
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

    const ACTIVE_STATUS: &str = "test:ActiveStatus";

    #[test]
    fn shared_schema_installs_and_reuses_message_properties() {
        let mut conn = setup_test_db();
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
