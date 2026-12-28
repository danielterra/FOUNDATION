use super::cancellation::{AiCancellationState, ConversationProcessingState};
use super::settings::load_agent_config;
use crate::owl::{get_literal_property, Connection, DbExecutor, Individual};
use tauri::Manager;

pub fn delete_messages_from_timestamp(
    conn: &mut Connection,
    conversation_iri: &str,
    from_timestamp: i64,
    exclude_exact: bool,
) -> Result<(), String> {
    delete_messages_from_timestamp_traced(
        conn,
        conversation_iri,
        from_timestamp,
        exclude_exact,
        None,
    )
}

pub(super) fn delete_messages_from_timestamp_traced(
    conn: &mut Connection,
    conversation_iri: &str,
    from_timestamp: i64,
    exclude_exact: bool,
    trace: Option<&super::retry_trace::RetryTrace>,
) -> Result<(), String> {
    let scan_started = std::time::Instant::now();
    let message_iris = Individual::find_by_class_and_properties(
        conn,
        "foundation:AIConversationMessage",
        &[("foundation:partOfConversation", conversation_iri)],
    )
    .map_err(|e| format!("Failed to query messages: {}", e))?;
    if let Some(trace) = trace {
        trace.mark("scan_conversation_messages", scan_started);
    }

    let retract_started = std::time::Instant::now();
    for iri in message_iris {
        let ind = match Individual::get(conn, &iri) {
            Ok(Some(i)) => i,
            _ => continue,
        };

        let ts = match ind
            .properties
            .iter()
            .find(|(k, _)| k == "foundation:sentAt")
            .and_then(|(_, v)| super::parse_timestamp(v))
        {
            Some(t) => t,
            None => continue,
        };

        let should_delete = if exclude_exact {
            ts > from_timestamp
        } else {
            ts >= from_timestamp
        };

        if should_delete {
            Individual::retract(conn, &iri, "chat")
                .map_err(|e| format!("Failed to retract message {}: {}", iri, e))?;
        }
    }
    if let Some(trace) = trace {
        trace.mark("inspect_and_retract_messages", retract_started);
    }

    Ok(())
}

/// Returns true if the newest message in the conversation is a real user-typed message
/// that the engine has not yet responded to.
///
/// Tool result messages also carry role="user" in the protocol, but they consist
/// exclusively of ToolResultBlock content. Those must NOT be treated as pending user
/// messages — doing so causes an infinite re-run loop when the model returns an empty
/// stop after executing tools (engine terminates → last message is tool result →
/// has_pending_user_message=true → engine starts again → repeat forever).
pub fn has_pending_user_message(conn: &Connection, conversation_iri: &str) -> bool {
    let iris = match crate::core_ontology::chat::find_messages_by_conversation(
        conn,
        conversation_iri,
        1,
        0,
    ) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let newest_iri = match iris.first() {
        Some(iri) => iri,
        None => return false,
    };

    let role_ok = matches!(
        get_literal_property(conn, newest_iri, "foundation:role"),
        Ok(Some(role)) if role == "user"
    );
    if !role_ok {
        return false;
    }

    // Exclude pure tool-result messages: they have only ToolResultBlock content blocks.
    // A real user message has at least one non-ToolResult block (Text, Image, Document, etc.).
    crate::core_ontology::chat::message_has_non_tool_result_block(conn, newest_iri.as_str())
}

fn build_recovery_first_turn_ctx(
    conn: &Connection,
    conversation_id: &str,
) -> Option<super::engine::FirstTurnContext> {
    // @story foundation:UserStory_1798410400966
    // @ac foundation:AcceptanceCriterion_1798410424410
    // A scoped turn must not retrieve the global subconscious context.
    if super::focus::load(conn, conversation_id).ok()
        .is_some_and(|state| !state.objectives.is_empty()) {
        return None;
    }
    let last_user_msg: String = conn
        .query_row(
            "SELECT message.subject FROM triples_current message
             JOIN triples_current role ON role.subject = message.subject
               AND role.predicate = 'foundation:role' AND role.object_value = 'user'
             JOIN triples_current sent ON sent.subject = message.subject
               AND sent.predicate = 'foundation:sentAt'
             WHERE message.predicate = 'foundation:partOfConversation'
               AND (message.object = ?1 OR (message.object IS NULL AND message.object_value = ?1))
             ORDER BY sent.object_value DESC, message.subject DESC LIMIT 1",
            [conversation_id],
            |row| row.get(0),
        )
        .ok()?;

    let json = get_literal_property(conn, &last_user_msg, "foundation:subconsciousContext")
        .ok()??;
    let blocks = crate::commands::chat_storage::load_content_blocks(conn, &last_user_msg).ok()?;
    let text = blocks.iter().filter_map(|block| match block {
        crate::commands::chat_storage::ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    }).collect::<Vec<_>>().join(" ");
    // Older turns may have cached memory from before their message was edited.
    if !super::subconscious::should_retrieve(&text, false, false) {
        return None;
    }

    let entities: Vec<super::subconscious::SubconsciousEntity> =
        serde_json::from_str(&json).ok()?;
    let formatted = super::subconscious::format_context(&entities)?;

    Some(super::engine::FirstTurnContext {
        focus_ids: None,
        routed_delegation: None,
        camera_images: None,
        attachment_binaries: vec![],
        files_needing_summary: vec![],
        subconscious_context: Some(formatted),
        blackboard_context: None,
    })
}

pub async fn run_conversation_from_current_state(
    app: tauri::AppHandle,
    executor: DbExecutor,
    conversation_id: String,
    cancellation: &AiCancellationState,
    silent: bool,
) -> Result<(), String> {
    let validation_started = std::time::Instant::now();
    let conv_id_for_validation = conversation_id.clone();
    let is_active = executor
        .read(move |conn| {
            Ok(crate::core_ontology::conversation::is_active_conversation(
                conn,
                &conv_id_for_validation,
            ))
        })
        .await?;
    if let Some(trace) = super::retry_trace::current() {
        trace.mark("read_conversation_active", validation_started);
    }
    if !is_active {
        crate::commands::log_backend(
            "info",
            &format!(
                "[RECOVERY] Conversation {} is no longer active; skipping",
                conversation_id,
            ),
        );
        return Ok(());
    }

    let catalog_started = std::time::Instant::now();
    crate::commands::openai_model_catalog::ensure_fresh_for_conversation(
        app.clone(),
        &executor,
        &conversation_id,
    )
    .await?;
    if let Some(trace) = super::retry_trace::current() {
        trace.mark("model_catalog", catalog_started);
    }

    let conv_id_for_config = conversation_id.clone();
    let app_for_config = app.clone();
    let config_started = std::time::Instant::now();
    let agent_config = executor
        .read(move |conn| load_agent_config(conn, &conv_id_for_config, &app_for_config))
        .await?;
    if let Some(trace) = super::retry_trace::current() {
        trace.mark("agent_config", config_started);
    }

    // Re-inject stored subconscious context so retry/recovery behaves like a fresh send.
    let conv_id_for_sc = conversation_id.clone();
    let context_started = std::time::Instant::now();
    let first_turn_ctx = executor
        .read(move |conn| Ok(build_recovery_first_turn_ctx(conn, &conv_id_for_sc)))
        .await
        .ok()
        .flatten();
    if let Some(trace) = super::retry_trace::current() {
        trace.mark("recovery_context", context_started);
    }

    super::engine::run_conversation_loop(
        &app,
        &executor,
        &conversation_id,
        &agent_config,
        first_turn_ctx,
        silent,
        false,
        cancellation,
    )
    .await
}

// @story foundation:UserStory_1776084579676
// @ac foundation:AcceptanceCriterion_1797075982426
/// Process a conversation until no more pending user messages remain.
/// Must be called only after `queue_state.try_acquire(conv_id)` returned true.
pub async fn process_conversation_queue(
    app: tauri::AppHandle,
    executor: DbExecutor,
    conversation_id: String,
) {
    let queue_state = match app.try_state::<ConversationProcessingState>() {
        Some(s) => s,
        None => {
            crate::commands::log_backend(
                "warn",
                "[conversation_queue] ConversationProcessingState not registered",
            );
            return;
        }
    };
    let cancellation = match app.try_state::<AiCancellationState>() {
        Some(s) => s,
        None => {
            crate::commands::log_backend(
                "warn",
                "[conversation_queue] AiCancellationState not registered",
            );
            return;
        }
    };

    loop {
        if let Err(e) = run_conversation_from_current_state(
            app.clone(),
            executor.clone(),
            conversation_id.clone(),
            &cancellation,
            false,
        )
        .await
        {
            crate::commands::log_backend(
                "warn",
                &format!("[conversation_queue] Failed for {}: {}", conversation_id, e),
            );
        }

        queue_state.release(&conversation_id);

        let has_more = executor
            .read({
                let conv_id = conversation_id.clone();
                move |conn| Ok(has_pending_user_message(conn, &conv_id))
            })
            .await
            .unwrap_or(false);

        if !has_more || !queue_state.try_acquire(&conversation_id) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::eavto::{store, Object, Triple};

    fn insert_msg(conn: &mut rusqlite::Connection, iri: &str, conv: &str, role: &str, ts: i64) {
        let rfc3339 = chrono::DateTime::from_timestamp_millis(ts)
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
                    Object::Iri(conv.to_string()),
                ),
                Triple::new(
                    iri,
                    "foundation:role",
                    Object::Literal {
                        value: role.to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(iri, "foundation:sentAt", Object::DateTime(rfc3339)),
            ],
            "test",
        )
        .unwrap();
    }

    fn attach_text_block(conn: &mut rusqlite::Connection, msg_iri: &str, block_iri: &str) {
        store::assert_triples(
            conn,
            &[
                Triple::new(
                    block_iri,
                    "rdf:type",
                    Object::Iri("anthropic:TextBlock".to_string()),
                ),
                Triple::new(
                    msg_iri,
                    "foundation:hasContentBlock",
                    Object::Iri(block_iri.to_string()),
                ),
            ],
            "test",
        )
        .unwrap();
    }

    fn attach_tool_result_block(conn: &mut rusqlite::Connection, msg_iri: &str, block_iri: &str) {
        store::assert_triples(
            conn,
            &[
                Triple::new(
                    block_iri,
                    "rdf:type",
                    Object::Iri("anthropic:ToolResultBlock".to_string()),
                ),
                Triple::new(
                    msg_iri,
                    "foundation:hasContentBlock",
                    Object::Iri(block_iri.to_string()),
                ),
            ],
            "test",
        )
        .unwrap();
    }

    #[test]
    fn recovery_keeps_memory_for_a_current_topical_request() {
        let mut conn = setup_test_db();
        insert_msg(&mut conn, "test:topic-message", "test:memory-chat", "user", 2_000);
        attach_text_block(&mut conn, "test:topic-message", "anthropic:TopicFixture");
        let literal = |text: &str| Object::Literal {
            value: text.into(), datatype: Some("xsd:string".into()), language: None,
        };
        let memory = r#"[{"iri":"test:project","label":"Projeto Continue QA731","type_iri":"test:Project","type_label":"Project","score":1.0}]"#;
        store::assert_triples(&mut conn, &[
            Triple::new("anthropic:TopicFixture", "anthropic:text", literal("Consulte Projeto Continue QA731")),
            Triple::new("test:topic-message", "foundation:subconsciousContext", literal(memory)),
        ], "test").unwrap();

        let recovered = build_recovery_first_turn_ctx(&conn, "test:memory-chat").unwrap();
        assert!(recovered.subconscious_context.unwrap().contains("Projeto Continue QA731"));
    }

    #[test]
    fn plain_continuation_ignores_stale_memory_when_recovered() {
        let mut conn = setup_test_db();
        insert_msg(&mut conn, "test:memory-message", "test:memory-chat", "user", 2_000);
        attach_text_block(&mut conn, "test:memory-message", "anthropic:MemoryFixture");
        let literal = |text: &str| Object::Literal {
            value: text.into(), datatype: Some("xsd:string".into()), language: None,
        };
        let memory = r#"[{"iri":"test:old-project","label":"Previous project","type_iri":"test:Project","type_label":"Project","score":1.0}]"#;
        store::assert_triples(&mut conn, &[
            Triple::new("anthropic:MemoryFixture", "anthropic:text", literal("Por favor, continue!")),
            Triple::new("test:memory-message", "foundation:subconsciousContext", literal(memory)),
        ], "test").unwrap();
        assert_eq!(crate::commands::chat_storage::load_content_blocks(&conn, "test:memory-message").unwrap().len(), 1);
        assert!(build_recovery_first_turn_ctx(&conn, "test:memory-chat").is_none());
        super::super::recompute_subconscious_for_message(
            &mut conn, "test:memory-message", "Por favor, continue!", false,
        ).unwrap();
        assert_eq!(
            crate::owl::get_literal_property(&conn, "test:memory-message", "foundation:subconsciousContext").unwrap(),
            None,
        );
    }

    #[test]
    fn has_pending_user_message_returns_true_when_last_is_user_with_text() {
        let mut conn = setup_test_db();
        insert_msg(
            &mut conn,
            "foundation:Msg1",
            "foundation:ConvA",
            "assistant",
            1_000,
        );
        insert_msg(
            &mut conn,
            "foundation:Msg2",
            "foundation:ConvA",
            "user",
            2_000,
        );
        attach_text_block(&mut conn, "foundation:Msg2", "anthropic:Block1");
        assert!(has_pending_user_message(&conn, "foundation:ConvA"));
    }

    #[test]
    fn has_pending_user_message_returns_false_when_last_is_tool_result() {
        let mut conn = setup_test_db();
        insert_msg(
            &mut conn,
            "foundation:Msg1",
            "foundation:ConvA",
            "assistant",
            1_000,
        );
        insert_msg(
            &mut conn,
            "foundation:Msg2",
            "foundation:ConvA",
            "user",
            2_000,
        );
        attach_tool_result_block(&mut conn, "foundation:Msg2", "anthropic:Block1");
        assert!(
            !has_pending_user_message(&conn, "foundation:ConvA"),
            "a tool result message should not be treated as a pending user message"
        );
    }

    #[test]
    fn has_pending_user_message_returns_false_when_last_is_assistant() {
        let mut conn = setup_test_db();
        insert_msg(
            &mut conn,
            "foundation:Msg1",
            "foundation:ConvA",
            "user",
            1_000,
        );
        attach_text_block(&mut conn, "foundation:Msg1", "anthropic:Block1");
        insert_msg(
            &mut conn,
            "foundation:Msg2",
            "foundation:ConvA",
            "assistant",
            2_000,
        );
        assert!(!has_pending_user_message(&conn, "foundation:ConvA"));
    }

    #[test]
    fn has_pending_user_message_returns_false_on_empty_conversation() {
        let conn = setup_test_db();
        assert!(!has_pending_user_message(&conn, "foundation:ConvEmpty"));
    }
}
