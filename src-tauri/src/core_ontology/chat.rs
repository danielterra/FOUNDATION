use crate::owl::{Connection, Individual, OwlError, Property, PropertyType};

pub(crate) const RESPONSE_GENERATION_DURATION_MS: &str = "foundation:responseGenerationDurationMs";

pub(crate) fn sync_response_duration_property(conn: &mut Connection) -> Result<(), String> {
    if Property::get(conn, RESPONSE_GENERATION_DURATION_MS).map_err(|error| error.to_string())?.is_none() {
        Property::new(RESPONSE_GENERATION_DURATION_MS)
            .assert(
                conn,
                PropertyType::DatatypeProperty,
                "Response generation duration (ms)",
                Some("Elapsed time from the first model request to the final generated response, including tool rounds."),
                &["foundation:AIConversationMessage"],
                Some("xsd:integer"),
                Some("unit:MilliSEC"),
                "chat_response_metrics",
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Returns IRIs of messages in `conversation_iri` with sentAt > `since_rfc3339`, ordered
/// newest-first. The compaction message (if any) is included because its sentAt is always
/// after the summarized messages.
pub fn find_messages_by_conversation_since(
    conn: &Connection,
    conversation_iri: &str,
    since_rfc3339: &str,
) -> Result<Vec<String>, OwlError> {
    let sql = "
        SELECT subject FROM (
            SELECT t_conv.subject, MAX(t_sent.object_value) AS ts
            FROM (
                SELECT subject, retracted,
                       MAX(tx) OVER (PARTITION BY subject, predicate) AS max_tx, tx
                FROM triples
                WHERE predicate = 'foundation:partOfConversation'
                  AND (object = ?1 OR object_value = ?1)
            ) t_conv
            INNER JOIN triples t_sent
                ON t_conv.subject = t_sent.subject
               AND t_sent.predicate = 'foundation:sentAt'
               AND t_sent.retracted = 0
            WHERE t_conv.tx = t_conv.max_tx AND t_conv.retracted = 0
            GROUP BY t_conv.subject
            HAVING MAX(t_sent.object_value) > ?2
        )
        ORDER BY ts DESC
    ";
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
    let iris = stmt
        .query_map(rusqlite::params![conversation_iri, since_rfc3339], |row| {
            row.get(0)
        })
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
    Ok(iris)
}

/// Returns IRIs of messages in `conversation_iri` ordered by sentAt descending (newest first).
/// Pass `limit = usize::MAX` for no limit.
pub fn find_messages_by_conversation(
    conn: &Connection,
    conversation_iri: &str,
    limit: usize,
    offset: usize,
) -> Result<Vec<String>, OwlError> {
    Individual::find_subjects_linked_to_ordered_by(
        conn,
        conversation_iri,
        "foundation:partOfConversation",
        "foundation:sentAt",
        limit,
        offset,
    )
}

/// List current chat messages for compaction in reverse chronological order.
pub fn find_compaction_messages(
    conn: &Connection,
    conversation_iri: &str,
    since: Option<&str>,
) -> rusqlite::Result<Vec<String>> {
    // Agent traces and widgets can also link to a conversation. Their records
    // are distinct from the message stream and need no chat role.
    let mut stmt = conn.prepare(
        "WITH linked(subject) AS (
             SELECT subject FROM triples_current
             WHERE predicate = 'foundation:partOfConversation' AND object = ?1
             UNION
             SELECT subject FROM triples_current
             WHERE predicate = 'foundation:partOfConversation' AND object IS NULL AND object_value = ?1
         )
         SELECT linked.subject FROM linked
         JOIN triples_current sent ON sent.subject = linked.subject
             AND sent.predicate = 'foundation:sentAt'
         WHERE EXISTS (
             SELECT 1 FROM triples_current kind WHERE kind.subject = linked.subject
             AND kind.predicate = 'rdf:type' AND kind.object = 'foundation:AIConversationMessage'
         )
         GROUP BY linked.subject
         HAVING ?2 IS NULL OR MAX(sent.object_value) > ?2
         ORDER BY MAX(sent.object_value) DESC, linked.subject DESC",
    )?;
    let rows = stmt.query_map(rusqlite::params![conversation_iri, since], |row| row.get(0))?;
    rows.collect()
}

/// Returns the IRI of the first message in `conversation_iri` whose tool result
/// corresponds to `tool_use_id`. Used to detect duplicate tool-result storage on recovery.
pub fn find_tool_result_message_iri(
    conn: &Connection,
    tool_use_id: &str,
    conversation_iri: &str,
) -> Option<String> {
    // A provider may reuse its local tool ID in a new session. Never revive a prior result.
    let after = history_through(conn, conversation_iri).ok()?;
    if after > 0 {
        let usage = current_tool_use(conn, conversation_iri, after, tool_use_id).ok()??;
        return conn.query_row(
            "SELECT m.subject FROM triples_current r
             JOIN triples_current b ON b.object=r.subject AND b.predicate='foundation:hasContentBlock'
             JOIN triples_current m ON m.subject=b.subject AND m.predicate='foundation:partOfConversation'
             WHERE r.predicate='anthropic:resultOf' AND r.object=?1
               AND (m.object=?2 OR (m.object IS NULL AND m.object_value=?2)) AND m.tx>?3 LIMIT 1",
            rusqlite::params![usage,conversation_iri,after], |row| row.get(0),
        ).ok();
    }
    Individual::find_parent_by_linked_id_and_scope(
        conn,
        tool_use_id,
        "anthropic:toolUseId",
        "anthropic:resultOf",
        "foundation:hasContentBlock",
        "foundation:partOfConversation",
        conversation_iri,
    )
}

/// Returns true if `message_iri` has at least one content block that is NOT a ToolResultBlock.
/// Used to distinguish real user messages from system-generated tool-result messages.
pub fn message_has_non_tool_result_block(conn: &Connection, message_iri: &str) -> bool {
    Individual::has_linked_object_without_type(
        conn,
        message_iri,
        "foundation:hasContentBlock",
        "anthropic:ToolResultBlock",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::eavto::{store, Object, Triple};
    use crate::owl::vocabulary::rdf;

    fn insert_message(conn: &mut Connection, iri: &str, conversation_iri: &str, sent_at_ms: i64) {
        let rfc3339 = chrono::DateTime::from_timestamp_millis(sent_at_ms)
            .unwrap_or_default()
            .to_rfc3339();
        store::assert_triples(
            conn,
            &[
                Triple::new(
                    iri,
                    rdf::TYPE,
                    Object::Iri("foundation:AIConversationMessage".to_string()),
                ),
                Triple::new(
                    iri,
                    "foundation:partOfConversation",
                    Object::Iri(conversation_iri.to_string()),
                ),
                Triple::new(iri, "foundation:sentAt", Object::DateTime(rfc3339)),
            ],
            "test",
        )
        .unwrap();
    }

    #[test]
    fn find_messages_empty_db() {
        let conn = setup_test_db();
        let result =
            find_messages_by_conversation(&conn, "foundation:ConvA", usize::MAX, 0).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn find_messages_ordered_newest_first() {
        let mut conn = setup_test_db();
        insert_message(&mut conn, "foundation:Msg1", "foundation:ConvA", 1_000);
        insert_message(&mut conn, "foundation:Msg2", "foundation:ConvA", 3_000);
        insert_message(&mut conn, "foundation:Msg3", "foundation:ConvA", 2_000);
        let result =
            find_messages_by_conversation(&conn, "foundation:ConvA", usize::MAX, 0).unwrap();
        assert_eq!(result.len(), 3);
        assert_eq!(result[0], "foundation:Msg2");
        assert_eq!(result[1], "foundation:Msg3");
        assert_eq!(result[2], "foundation:Msg1");
    }

    #[test]
    fn find_messages_respects_limit() {
        let mut conn = setup_test_db();
        insert_message(&mut conn, "foundation:Msg1", "foundation:ConvA", 1_000);
        insert_message(&mut conn, "foundation:Msg2", "foundation:ConvA", 3_000);
        insert_message(&mut conn, "foundation:Msg3", "foundation:ConvA", 2_000);
        let result = find_messages_by_conversation(&conn, "foundation:ConvA", 2, 0).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], "foundation:Msg2");
        assert_eq!(result[1], "foundation:Msg3");
    }

    #[test]
    fn find_messages_respects_offset() {
        let mut conn = setup_test_db();
        insert_message(&mut conn, "foundation:Msg1", "foundation:ConvA", 1_000);
        insert_message(&mut conn, "foundation:Msg2", "foundation:ConvA", 3_000);
        insert_message(&mut conn, "foundation:Msg3", "foundation:ConvA", 2_000);
        let result =
            find_messages_by_conversation(&conn, "foundation:ConvA", usize::MAX, 1).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0], "foundation:Msg3");
        assert_eq!(result[1], "foundation:Msg1");
    }

    #[test]
    fn find_messages_excludes_other_conversations() {
        let mut conn = setup_test_db();
        insert_message(&mut conn, "foundation:Msg1", "foundation:ConvA", 1_000);
        insert_message(&mut conn, "foundation:Msg2", "foundation:ConvB", 3_000);
        let result =
            find_messages_by_conversation(&conn, "foundation:ConvA", usize::MAX, 0).unwrap();
        assert_eq!(result, vec!["foundation:Msg1".to_string()]);
    }
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798497907947
/// The transaction that linked a message is independent of clock skew and
/// later edits to content. Clearing a timeline never retracts a message.
pub(crate) fn history_watermark(conn: &Connection, conversation: &str) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COALESCE(MAX(tx),0) FROM triples_current
         WHERE predicate='foundation:partOfConversation'
           AND (object=?1 OR (object IS NULL AND object_value=?1))",
        [conversation],
        |row| row.get(0),
    )
}

pub(crate) fn messages_after(
    conn: &Connection,
    conversation: &str,
    through: i64,
) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut stmt = conn.prepare(
        "SELECT subject FROM triples_current
         WHERE predicate='foundation:partOfConversation'
           AND (object=?1 OR (object IS NULL AND object_value=?1))
           AND tx>?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![conversation, through], |row| row.get(0))?;
    rows.collect()
}

pub(crate) fn question_in_window(
    conn: &Connection,
    conversation: &str,
    through: i64,
    id: &str,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
        SELECT 1 FROM triples_current q
        JOIN triples_current b ON b.object=q.subject AND b.predicate='foundation:hasContentBlock'
        JOIN triples_current m ON m.subject=b.subject AND m.predicate='foundation:partOfConversation'
        WHERE q.predicate IN ('anthropic:toolUseId','foundation:questionToolUseId')
          AND q.object_value=?1 AND (m.object=?2 OR (m.object IS NULL AND m.object_value=?2))
          AND m.tx>?3
          AND (q.predicate='foundation:questionToolUseId' OR EXISTS (
              SELECT 1 FROM triples_current name WHERE name.subject=q.subject
                  AND name.predicate='anthropic:toolName' AND name.object_value='ask_question'))
          AND NOT EXISTS (
              SELECT 1 FROM triples_current result
              JOIN triples_current ref ON ref.object=result.subject AND ref.predicate='foundation:hasContentBlock'
              JOIN triples_current reply ON reply.subject=ref.subject AND reply.predicate='foundation:partOfConversation'
              WHERE result.predicate='anthropic:resultOf' AND result.object=q.subject
                AND (reply.object=?2 OR (reply.object IS NULL AND reply.object_value=?2))))",
        rusqlite::params![id,conversation,through],
        |row|row.get(0)
    )
}

/// Local tool IDs can repeat in other conversations and after a reset.
/// Resolve the most recent use in this conversation's current history only.
pub(crate) fn current_tool_use(
    conn: &Connection,
    conversation: &str,
    after: i64,
    id: &str,
) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "SELECT usage.subject FROM triples_current usage
         JOIN triples_current block ON block.object=usage.subject AND block.predicate='foundation:hasContentBlock'
         JOIN triples_current msg ON msg.subject=block.subject AND msg.predicate='foundation:partOfConversation'
         WHERE usage.predicate IN ('anthropic:toolUseId','foundation:questionToolUseId')
           AND usage.object_value=?1 AND (msg.object=?2 OR (msg.object IS NULL AND msg.object_value=?2))
           AND msg.tx>?3
         ORDER BY msg.tx DESC, usage.subject DESC LIMIT 1",
        rusqlite::params![id,conversation,after],|row|row.get(0)
    ).optional()
}

pub(crate) fn recent_in_window(
    conn: &Connection,
    conversation: &str,
    after: i64,
    limit: usize,
    offset: usize,
) -> Result<Vec<String>, String> {
    if after == 0 {
        return find_messages_by_conversation(conn, conversation, limit, offset)
            .map_err(|e| e.to_string());
    }
    let mut stmt = conn
        .prepare(
            "SELECT m.subject FROM triples_current m
          JOIN triples_current sent ON sent.subject=m.subject AND sent.predicate='foundation:sentAt'
          WHERE m.predicate='foundation:partOfConversation'
            AND (m.object=?1 OR (m.object IS NULL AND m.object_value=?1)) AND m.tx>?2
          GROUP BY m.subject ORDER BY MAX(sent.object_value) DESC, MAX(m.tx) DESC, m.subject DESC
          LIMIT ?3 OFFSET ?4",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(
            rusqlite::params![conversation, after, limit as i64, offset as i64],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())
}

pub(crate) const CONVERSATION_FOCUS: &str = "foundation:conversationFocusState";

pub(crate) fn stored_focus(conn: &Connection, conversation: &str) -> Result<Option<serde_json::Value>, String> {
    crate::owl::get_literal_property(conn, conversation, CONVERSATION_FOCUS)
        .map_err(|error| error.to_string())?
        .filter(|value| !value.is_empty())
        .map(|value| serde_json::from_str(&value)
            .map_err(|error| format!("Invalid conversation focus state: {error}")))
        .transpose()
}

pub(crate) fn history_through(conn: &Connection, conversation: &str) -> Result<i64, String> {
    match stored_focus(conn, conversation)?.and_then(|state| state.get("historyThroughTx").cloned()) {
        None => Ok(0),
        Some(value) => value.as_i64().filter(|n| *n >= 0)
            .ok_or_else(|| "Invalid chat history boundary".to_string()),
    }
}
