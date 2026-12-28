use crate::owl::{
    get_all_iri_properties, is_instance_of, Connection, Individual, OwlError, Result,
};
use rusqlite::OptionalExtension;

const CONVERSATION_CLASS: &str = "foundation:AIConversation";
const PARTICIPANT_PROPERTY: &str = "foundation:hasParticipant";
const THIS_USER: &str = "foundation:ThisUser";

pub fn is_active_conversation(conn: &Connection, conversation_iri: &str) -> bool {
    is_instance_of(conn, conversation_iri, CONVERSATION_CLASS)
}

pub fn is_human_conversation(conn: &Connection, conversation_iri: &str) -> Result<bool> {
    Ok(
        get_all_iri_properties(conn, conversation_iri, PARTICIPANT_PROPERTY)?
            .iter()
            .any(|participant| participant == THIS_USER),
    )
}

/// Select the most recent conversation owned by chat recovery. Task and
/// step conversations are resumed by their respective executors.
pub fn find_most_recent_active_conversation(conn: &Connection) -> Result<Option<String>> {
    conn.query_row(
        "WITH candidates AS (
             SELECT conv.subject, (
                 SELECT MAX(sent.object_value)
                 FROM triples_current link
                 JOIN triples_current sent ON sent.subject = link.subject
                   AND sent.predicate = 'foundation:sentAt'
                 JOIN triples_current role ON role.subject = link.subject
                   AND role.predicate = 'foundation:role'
                   AND role.object_value IN ('user', 'assistant')
                 WHERE link.predicate = 'foundation:partOfConversation'
                   AND link.object = conv.subject
             ) AS last_message
             FROM triples_current conv
             WHERE conv.predicate = 'rdf:type' AND conv.object = ?1
               AND EXISTS (
                   SELECT 1 FROM triples_current agent
                   WHERE agent.subject = conv.subject AND agent.predicate = 'foundation:handledBy'
               )
               AND NOT EXISTS (
                   SELECT 1 FROM triples_current origin
                   WHERE origin.subject = conv.subject
                     AND origin.predicate IN ('foundation:generatedByTask', 'foundation:generatedByStep')
               )
         )
         SELECT subject FROM candidates WHERE last_message IS NOT NULL
         ORDER BY last_message DESC, subject ASC LIMIT 1",
        [CONVERSATION_CLASS],
        |row| row.get(0),
    )
    .optional()
    .map_err(|error| OwlError::DatabaseError(error.to_string()))
}

/// Returns the IRI of the conversation with the most recent user message
/// among conversations that have a `foundation:handledBy` triple.
pub fn find_conversation_by_last_user_message(conn: &Connection) -> Result<Option<String>> {
    Individual::find_class_instance_ordered_by_child_timestamp(
        conn,
        "foundation:AIConversation",
        "foundation:handledBy",
        "foundation:partOfConversation",
        "foundation:sentAt",
        "foundation:role",
        "user",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::eavto::{store, Object, Triple};

    fn insert_conversation(conn: &mut Connection, iri: &str) {
        store::assert_triples(
            conn,
            &[
                Triple::new(iri, "rdf:type", Object::Iri(CONVERSATION_CLASS.to_string())),
                Triple::new(
                    iri,
                    "foundation:handledBy",
                    Object::Iri("foundation:Agent".to_string()),
                ),
            ],
            "test",
        )
        .unwrap();
    }

    fn insert_message(conn: &mut Connection, iri: &str, conversation_iri: &str, sent_at_ms: i64) {
        let sent_at = chrono::DateTime::from_timestamp_millis(sent_at_ms)
            .unwrap_or_default()
            .to_rfc3339();
        store::assert_triples(
            conn,
            &[
                Triple::new(
                    iri,
                    "rdf:type",
                    Object::Iri("foundation:AIConversationMessage".to_string()),
                ),
                Triple::new(
                    iri,
                    "foundation:partOfConversation",
                    Object::Iri(conversation_iri.to_string()),
                ),
                Triple::new(
                    iri,
                    "foundation:role",
                    Object::Literal {
                        value: "user".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(iri, "foundation:sentAt", Object::DateTime(sent_at)),
            ],
            "test",
        )
        .unwrap();
    }

    #[test]
    fn most_recent_active_conversation_ignores_retracted_parent() {
        let mut conn = setup_test_db();
        insert_conversation(&mut conn, "foundation:ActiveConversation");
        insert_message(
            &mut conn,
            "foundation:ActiveMessage",
            "foundation:ActiveConversation",
            1_000,
        );
        insert_conversation(&mut conn, "foundation:RetractedConversation");
        insert_message(
            &mut conn,
            "foundation:RetractedMessage",
            "foundation:RetractedConversation",
            2_000,
        );

        store::retract_triples(
            &mut conn,
            &[Triple::new(
                "foundation:RetractedConversation",
                "rdf:type",
                Object::Iri(CONVERSATION_CLASS.to_string()),
            )],
            "test",
        )
        .unwrap();

        assert_eq!(
            find_most_recent_active_conversation(&conn).unwrap(),
            Some("foundation:ActiveConversation".to_string()),
        );
        assert!(!is_active_conversation(
            &conn,
            "foundation:RetractedConversation"
        ));
    }

    #[test]
    fn human_conversation_requires_this_user_participant() {
        let mut conn = setup_test_db();
        insert_conversation(&mut conn, "foundation:HumanConversation");
        store::assert_triples(
            &mut conn,
            &[Triple::new(
                "foundation:HumanConversation",
                PARTICIPANT_PROPERTY,
                Object::Iri(THIS_USER.to_string()),
            )],
            "test",
        )
        .unwrap();
        insert_conversation(&mut conn, "foundation:InternalConversation");
        store::assert_triples(
            &mut conn,
            &[Triple::new(
                "foundation:InternalConversation",
                PARTICIPANT_PROPERTY,
                Object::Iri("foundation:LocalAIAssistant".to_string()),
            )],
            "test",
        )
        .unwrap();

        assert!(is_human_conversation(&conn, "foundation:HumanConversation").unwrap());
        assert!(!is_human_conversation(&conn, "foundation:InternalConversation").unwrap());
    }

    #[test]
    fn most_recent_active_conversation_returns_none_without_survivor() {
        let mut conn = setup_test_db();
        insert_conversation(&mut conn, "foundation:RetractedConversation");
        insert_message(
            &mut conn,
            "foundation:Message",
            "foundation:RetractedConversation",
            2_000,
        );
        store::retract_triples(
            &mut conn,
            &[Triple::new(
                "foundation:RetractedConversation",
                "rdf:type",
                Object::Iri(CONVERSATION_CLASS.to_string()),
            )],
            "test",
        )
        .unwrap();

        assert_eq!(find_most_recent_active_conversation(&conn).unwrap(), None);
    }

    #[test]
    fn most_recent_active_conversation_skips_sources_owned_by_workers() {
        let mut conn = setup_test_db();
        insert_conversation(&mut conn, "test:chat");
        insert_message(&mut conn, "test:human-msg", "test:chat", 1_000);
        for (conversation, message, predicate, timestamp) in [
            ("test:task-conversation", "test:task-msg", "foundation:generatedByTask", 2_000),
            ("test:step-conversation", "test:step-msg", "foundation:generatedByStep", 3_000),
        ] {
            insert_conversation(&mut conn, conversation);
            insert_message(&mut conn, message, conversation, timestamp);
            store::assert_triples(&mut conn, &[Triple::new(
                conversation, predicate, Object::Iri("test:worker-owner".into()),
            )], "test").unwrap();
        }
        assert_eq!(find_most_recent_active_conversation(&conn).unwrap().as_deref(), Some("test:chat"));
    }

    #[test]
    fn most_recent_active_conversation_selects_newest_current_message() {
        let mut conn = setup_test_db();
        insert_conversation(&mut conn, "foundation:OlderConversation");
        insert_message(
            &mut conn,
            "foundation:OlderMessage",
            "foundation:OlderConversation",
            1_000,
        );
        insert_conversation(&mut conn, "foundation:NewerConversation");
        insert_message(
            &mut conn,
            "foundation:NewerMessage",
            "foundation:NewerConversation",
            2_000,
        );

        assert_eq!(
            find_most_recent_active_conversation(&conn).unwrap(),
            Some("foundation:NewerConversation".to_string()),
        );
    }
}
