use super::cancellation::{AiCancellationState, ConversationProcessingState};
use super::settings::load_agent_config;
use crate::owl::{get_iri_property, get_literal_property, Connection, DbExecutor, Individual};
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
    let focus = super::focus::load(conn, conversation_iri)?;
    let message_iris = Individual::find_by_class_and_properties(
        conn,
        "foundation:AIConversationMessage",
        &[("foundation:partOfConversation", conversation_iri)],
    )
    .map_err(|e| format!("Failed to query messages: {}", e))?;
    if let Some(trace) = trace {
        trace.mark("scan_conversation_messages", scan_started);
    }

    let window = super::history_reset::load_window(conn, conversation_iri)?;
    let retract_started = std::time::Instant::now();
    for iri in message_iris {
        if !window.visible(&iri) || is_task_receipt(conn, &focus, &iri) {
            continue;
        }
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
    let Ok(focus) = super::focus::load(conn, conversation_iri) else {
        return false;
    };
    let Ok(Some(newest_iri)) = latest_non_receipt(conn, conversation_iri, &focus) else {
        return false;
    };

    let role_ok = matches!(
        get_literal_property(conn, &newest_iri, "foundation:role"),
        Ok(Some(role)) if role == "user"
    );
    if !role_ok {
        return false;
    }

    // Exclude pure tool-result messages: they have only ToolResultBlock content blocks.
    // A real user message has at least one non-ToolResult block (Text, Image, Document, etc.).
    crate::core_ontology::chat::message_has_non_tool_result_block(conn, newest_iri.as_str())
}

pub(super) struct ReplayOptions {
    pub editing: bool,
    pub thinking: bool,
    pub focus_ids: Option<Vec<String>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ReplayPlan {
    focus_ids: Option<Vec<String>>,
    routed_delegation: Option<(crate::ai::ToolCall, String)>,
    confirmed_delegation: Option<String>,
}

impl ReplayPlan {
    fn into_context(self) -> super::engine::FirstTurnContext {
        super::engine::FirstTurnContext {
            focus_ids: self.focus_ids,
            routed_delegation: self.routed_delegation,
            confirmed_delegation: self.confirmed_delegation,
            camera_images: None,
            attachment_binaries: Vec::new(),
            files_needing_summary: Vec::new(),
            blackboard_context: None,
        }
    }
}

pub(super) fn is_task_receipt(conn: &Connection, focus: &super::focus::FocusState, iri: &str) -> bool {
    focus.is_task_receipt(iri)
        || get_literal_property(conn, iri, "foundation:stopReason").ok().flatten().as_deref()
            == Some(crate::commands::chat_storage::TASK_RECEIPT_STOP_REASON)
}

fn latest_non_receipt(
    conn: &Connection, conversation: &str, focus: &super::focus::FocusState,
) -> Result<Option<String>, String> {
    let mut offset = 0;
    let mut page_size = 1;
    loop {
        let page = crate::core_ontology::chat::recent_in_window(
            conn, conversation, focus.history_through_tx, page_size, offset,
        )?;
        if let Some(iri) = page.iter().find(|iri| !is_task_receipt(conn, focus, iri)) {
            return Ok(Some(iri.clone()));
        }
        if page.len() < page_size {
            return Ok(None);
        }
        offset += page.len();
        page_size = 16;
    }
}

// @ac foundation:AcceptanceCriterion_1798508734202
// Startup recovery is for interrupted exchanges. A failure/Stop is a
// terminal event even when the final persisted block is a tool result.
// The conversation queue serializes turns. Match both interval bounds
// so neither an older failure nor a later turn can mask an interruption.
pub(super) fn terminal_trace_covers(
    conn: &Connection, conversation: &str, message_ms: i64,
) -> Result<bool, String> {
    let mut stmt = conn.prepare(
        "SELECT started.object_value, ended.object_value
         FROM triples_current link
         JOIN triples_current reason ON reason.subject = link.subject
           AND reason.predicate = 'foundation:traceTerminationReason'
           AND reason.object_value IN ('error', 'cancelled')
         JOIN triples_current kind ON kind.subject = link.subject
           AND kind.predicate = 'rdf:type' AND kind.object = 'foundation:AgentTrace'
         JOIN triples_current started ON started.subject = link.subject
           AND started.predicate = 'foundation:hasStartTime'
         JOIN triples_current ended ON ended.subject = link.subject
           AND ended.predicate = 'foundation:hasEndTime'
         WHERE link.predicate = 'foundation:partOfConversation' AND link.object = ?1"
    ).map_err(|e| e.to_string())?;
    let mut rows = stmt.query([conversation]).map_err(|e| e.to_string())?;
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let time = |i: usize| row.get::<_, String>(i).ok()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
            .map(|dt| dt.timestamp_millis());
        if let (Some(start), Some(end)) = (time(0), time(1)) {
            if (start..=end).contains(&message_ms) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn latest_human_message(conn: &Connection, conversation: &str) -> Result<Option<String>, String> {
    let focus = super::focus::load(conn, conversation)?;
    human_message_at(conn, conversation, &focus, 0)
}

pub(super) fn human_message_at(
    conn: &Connection, conversation: &str, focus: &super::focus::FocusState, offset: i64,
) -> Result<Option<String>, String> {
    use rusqlite::OptionalExtension;
    let receipts: Vec<_> = focus.task_receipts.values().map(|(message, _)| message.as_str()).collect();
    let receipts = serde_json::to_string(&receipts).map_err(|error| error.to_string())?;
    conn.query_row(
        "SELECT msg.subject FROM triples_current msg
         JOIN triples_current role ON role.subject = msg.subject
             AND role.predicate = 'foundation:role' AND role.object_value = 'user'
         JOIN triples_current sent ON sent.subject = msg.subject AND sent.predicate = 'foundation:sentAt'
         WHERE msg.predicate = 'foundation:partOfConversation'
           AND (msg.object = ?1 OR (msg.object IS NULL AND msg.object_value = ?1))
           AND msg.tx > ?3 AND msg.subject NOT IN (SELECT value FROM json_each(?2))
           AND EXISTS (
             SELECT 1 FROM triples_current block
             JOIN triples_current kind ON kind.subject = block.object AND kind.predicate = 'rdf:type'
             WHERE block.subject = msg.subject AND block.predicate = 'foundation:hasContentBlock'
               AND kind.object <> 'anthropic:ToolResultBlock'
           )
         ORDER BY sent.object_value DESC, msg.subject DESC LIMIT 1 OFFSET ?4",
        rusqlite::params![conversation, receipts, focus.history_through_tx, offset], |row| row.get(0),
    ).optional().map_err(|error| error.to_string())
}

fn plan_replay(
    conn: &mut Connection,
    conversation: &str,
    agent: &str,
    allow_delegation: bool,
    options: &ReplayOptions,
) -> Result<ReplayPlan, String> {
    use crate::commands::chat_storage::{load_content_blocks, ContentBlock};
    use super::{delegation_routing, focus};

    let user = latest_human_message(conn, conversation)?
        .ok_or("Não foi possível localizar o pedido humano do retry.")?;
    let blocks = load_content_blocks(conn, &user)?;
    let text = blocks.iter().filter_map(|block| match block {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    }).collect::<Vec<_>>().join(" ");
    let allow_delegation = allow_delegation
        && blocks.iter().all(|block| matches!(block, ContentBlock::Text { .. }));
    let state = focus::load(conn, conversation)?;
    let original = state.links.get(&user).filter(|ids| !ids.is_empty());
    // A completed goal remains part of history but cannot be a precondition for replay.
    let preserve_link = options.focus_ids.is_none() && !options.editing
        && original.is_some_and(|ids| state.validate_ids(ids).is_err());
    let selected = options.focus_ids.as_deref().or_else(|| {
        // @ac foundation:AcceptanceCriterion_1798509833480
        // An automatically persisted empty link records no match. It is not
        // the same thing as an explicit empty selection in this request.
        (!options.editing && !preserve_link).then(|| original.map(Vec::as_slice)).flatten()
    });
    let mut plan = delegation_routing::plan_conversation_input(
        conn, conversation, agent, &text, selected, allow_delegation, &state, true,
    )?;

    let origin = focus::DelegationOrigin::load(conn, &user)?;
    let mut tasks = Vec::new();
    if allow_delegation {
        for (task, saved) in &state.delegation_origins {
            if saved != &origin {
                continue;
            }
            let owner = get_iri_property(conn, task, "foundation:delegatedFromConversation")
                .map_err(|error| error.to_string())?;
            let target = plan.delegation.as_ref().and_then(|call| call.input["agent_iri"].as_str());
            let assignee = get_iri_property(conn, task, "foundation:assignee")
                .map_err(|error| error.to_string())?;
            if owner.as_deref() == Some(conversation)
                && assignee.is_some() && target.is_none_or(|target| assignee.as_deref() == Some(target))
                && crate::owl::is_instance_of(conn, task, "foundation:Task")
            {
                let objective = get_iri_property(conn, task, "foundation:taskObjective")
                    .map_err(|error| error.to_string())?;
                if state.matches_delegation(task, objective.as_deref(), assignee.as_deref().unwrap_or_default()) {
                    let status = get_iri_property(conn, task, "foundation:hasStatus")
                        .map_err(|error| error.to_string())?;
                    tasks.push(serde_json::json!({"task":task,"specialist":assignee,"status":status}));
                }
            }
        }
    }

    let confirmed_delegation = if tasks.is_empty() {
        // An older or edited request may leave a task without comparable
        // provenance. A replay must not dispatch a second task to its assignee.
        if let Some(target) = plan.delegation.as_ref().and_then(|call| call.input["agent_iri"].as_str()) {
            let mut conflicting_task = None;
            for task in state.delegation_requests.values() {
                let prior = state.delegation_origins.get(task);
                if prior.is_some_and(|prior| prior.user_message != user) {
                    continue;
                }
                if get_iri_property(conn, task, "foundation:delegatedFromConversation")
                    .map_err(|error| error.to_string())?.as_deref() == Some(conversation)
                    && get_iri_property(conn, task, "foundation:assignee")
                        .map_err(|error| error.to_string())?.as_deref() == Some(target)
                {
                    conflicting_task = Some(task);
                    break;
                }
            }
            if let Some(task) = conflicting_task {
                plan.delegation = None;
                Some(format!("A tarefa `{task}` já existe para este especialista, mas o vínculo com o pedido atual precisa ser confirmado antes de repetir o encaminhamento."))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        plan.delegation = None;
        // Supply evidence to the provider. A previous rejection or a pending
        // dispatch is not proof of success and cannot authorize another effect.
        Some(serde_json::Value::Array(tasks).to_string())
    };
    let scoped = state.has_objective_context() || selected.is_some() || !plan.focus_ids.is_empty();
    if !preserve_link {
        crate::owl::with_transaction(conn, |conn| {
            focus::store_message_link(conn, conversation, &user, &plan.focus_ids, true, None)
        })?;
    }

    // Memory is selected outside the writer by the same engine as a new turn.
    Ok(ReplayPlan {
        focus_ids: scoped.then_some(plan.focus_ids),
        routed_delegation: plan.delegation.map(|call| (call, user)),
        confirmed_delegation,
    })
}

// @ac foundation:AcceptanceCriterion_1798459940940
fn plan_pending_request(
    conn: &mut Connection,
    conversation: &str,
    agent: &str,
) -> Result<Option<ReplayPlan>, String> {
    if !has_pending_user_message(conn, conversation) {
        return Ok(None);
    }
    let options = ReplayOptions { editing: false, thinking: false, focus_ids: None };
    plan_replay(conn, conversation, agent, true, &options).map(Some)
}

pub async fn run_conversation_from_current_state(
    app: tauri::AppHandle,
    executor: DbExecutor,
    conversation_id: String,
    cancellation: &AiCancellationState,
    silent: bool,
) -> Result<(), String> {
    run_with_optional_replay(app, executor, conversation_id, cancellation, silent, None, None).await
}

pub(super) async fn run_conversation_after_replay(
    app: tauri::AppHandle,
    executor: DbExecutor,
    conversation_id: String,
    cancellation: &AiCancellationState,
    accepted_at: std::time::Instant,
    replay: ReplayOptions,
) -> Result<(), String> {
    run_with_optional_replay(app, executor, conversation_id, cancellation, false, Some((replay, accepted_at)), None).await
}

pub(super) async fn run_with_optional_replay(
    app: tauri::AppHandle,
    executor: DbExecutor,
    conversation_id: String,
    cancellation: &AiCancellationState,
    silent: bool,
    replay: Option<(ReplayOptions, std::time::Instant)>,
    cancel_rx: Option<tokio::sync::oneshot::Receiver<()>>,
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
    // An automatic recovery can start after completed provider or tool rounds.
    // Only an explicit retry can measure a whole new generation.
    let (replay, accepted_at) = replay.unzip();
    let thinking = replay.as_ref().is_some_and(|options| options.thinking);
    // A restart can occur after persisting the human message and before
    // dispatch. Never feed an outstanding tool result back into the planner.
    let allow = agent_config.tool_scope.chat_allows("delegate_task");
    let pending = replay.is_none() && allow && executor.read({
        let conversation = conversation_id.clone();
        move |conn| Ok(has_pending_user_message(conn, &conversation))
    }).await?;
    let first_turn_ctx = if replay.is_some() || pending {
        let agent = agent_config.agent_iri.clone();
        let plan = executor.write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let plan = if let Some(replay) = replay {
                Some(plan_replay(conn, &conv_id_for_sc, &agent, allow, &replay)?)
            } else {
                plan_pending_request(conn, &conv_id_for_sc, &agent)?
            };
            serde_json::to_string(&plan).map_err(|error| error.to_string())
        }).await?;
        let plan: Option<ReplayPlan> = serde_json::from_str(&plan).map_err(|error| error.to_string())?;
        plan.map(ReplayPlan::into_context)
    } else {
        None
    };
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
        thinking,
        accepted_at,
        cancellation,
        cancel_rx,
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
                Triple::new(conv, "rdf:type", Object::Iri("foundation:AIConversation".to_string())),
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
    fn recovery_ignores_only_terminated_exchanges_in_the_same_conversation() {
        let mut conn = setup_test_db();
        let ms = 1_800_000_000_000i64;
        let iso = |delta| chrono::DateTime::from_timestamp_millis(ms+delta).unwrap().to_rfc3339();
        assert!(!terminal_trace_covers(&conn, "test:c", ms).unwrap());
        for (id, reason, delta) in [("test:err","error",0), ("test:stop","cancelled",10)] {
            crate::owl::assert_raw_triples_with_tx(&mut conn, &[
                Triple::new(id, "rdf:type", Object::Iri("foundation:AgentTrace".into())),
                Triple::new(id, "foundation:partOfConversation", Object::Iri("test:c".into())),
                Triple::new(id, "foundation:hasStartTime", Object::DateTime(iso(delta - 1))),
                Triple::new(id, "foundation:hasEndTime", Object::DateTime(iso(delta + 1))),
                Triple::new(id, "foundation:traceTerminationReason", Object::Literal {
                    value: reason.into(), datatype: Some("xsd:string".into()), language: None,
                }),
            ], "test").unwrap();
            assert!(terminal_trace_covers(&conn, "test:c", ms+delta).unwrap());
            assert!(!terminal_trace_covers(&conn, "test:other", ms+delta).unwrap());
            assert!(!terminal_trace_covers(&conn, "test:c", ms+delta+2).unwrap());
            assert!(!terminal_trace_covers(&conn, "test:c", ms+delta-2).unwrap());
        }
    }

    // @ac foundation:AcceptanceCriterion_1798509833480
    const LAUNCH: &str = "sim quero, vamos planejar melhor esse lançamento! Criar e atribuir as tarefas necessárias além do próprio desenvolvimento";
    const PLAN: &str = "Quero lançar a versão do projeto Aurora. O que falta?";
    fn launch_fixture(prior: &str, request: &str, linked: bool) -> Connection {
        let mut conn = crate::ai::functions::delegation::fixture();
        for (iri, block, role, time, body) in [
            ("test:prior", "anthropic:Prior", "user", 1_000, prior),
            ("test:offer", "anthropic:Offer", "assistant", 2_000, "Quer organizar o plano e as tarefas?"),
            ("test:launch", "anthropic:Launch", "user", 3_000, request),
        ] {
            insert_msg(&mut conn, iri, "test:conversation", role, time);
            attach_text_block(&mut conn, iri, block);
            crate::owl::assert_raw_triples_with_tx(&mut conn, &[Triple::new(block,
                "anthropic:text", Object::Literal { value:body.into(),datatype:Some("xsd:string".into()),language:None }
            )],"test").unwrap();
        }
        let iri = |s, p, value: &str| Triple::new(s, p, Object::Iri(value.into()));
        let lit = |s, p, value: &str| Triple::new(s, p, Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let route = serde_json::json!([{"agent_iri":"test:po","request_starts":["sim quero vamos planejar","sim vamos planejar","vamos planejar","quero planejar","planeje","planejar"],"required_terms":[["esse lançamento","este lançamento","o lançamento","esse lancamento","este lancamento","o lancamento"],["criar e atribuir","crie e atribua","crie as tarefas e atribua","criar as tarefas e atribuir"],["tarefas"]],"prior_topic_terms":[["lançar","lancar","lançamento","lancamento"],["projeto","produto","versão","versao","release","software"]],"expected_guidance":"Confirme o projeto na ontologia. Planeje o lançamento além do desenvolvimento e confira as tarefas já existentes antes de criar e atribuir as necessárias. Use somente responsáveis e vínculos válidos. Relate as IRIs verificadas e qualquer pendência. Não publique, envie mensagens externas nem invente entregas."}]);
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[
            iri("test:po", "rdf:type", "foundation:SoftwareAgent"),
            iri("test:po", "foundation:hasStatus", "foundation:Status_1773183515321"),
            lit("test:po", "rdfs:label", "Product Owner"),
            iri("test:route", "rdf:type", "foundation:SoftwareSetting"),
            iri("test:route", "foundation:hasStatus", "foundation:Completed"),
            lit("test:route", "foundation:settingKey", "specialistDelegationRoutes:test:nova"),
            lit("test:route", "foundation:settingValue", &route.to_string()),
        ], "test").unwrap();
        let mut state = super::super::focus::load(&conn,"test:conversation").unwrap();
        state.links.insert("test:launch".into(),vec![]);
        if linked { state.links.insert("test:prior".into(), vec!["test:objective".into()]); }
        super::super::focus::save(&mut conn,"test:conversation",&state).unwrap();
        conn
    }

    // @ac foundation:AcceptanceCriterion_1798549907976
    #[test]
    fn progress_and_follow_up_remain_a_single_request_for_inference() {
        use crate::commands::chat_storage::{load_content_blocks, ContentBlock};
        use super::super::{delegation_routing, focus};
        let conversation = "test:conversation";
        let request = "Como está o andamento das vagas de emprego que aplicamos? E veja se há algum retorno";
        let mut db = launch_fixture(PLAN, request, false);
        let before = focus::load(&db, conversation).unwrap();
        let plan = delegation_routing::plan_conversation_turn(
            &db, conversation, "test:nova", request, None, true, &before,
        ).unwrap();
        assert!(plan.delegation.is_none());
        for editing in [false, true] {
            let replay = plan_replay(&mut db, conversation, "test:nova", true,
                &ReplayOptions { editing, thinking: false, focus_ids: None }).unwrap();
            assert!(replay.confirmed_delegation.is_none() && replay.routed_delegation.is_none());
            let blocks = load_content_blocks(&db, "test:launch").unwrap();
            assert!(matches!(blocks.as_slice(), [ContentBlock::Text { text }] if text == request));
            let message = crate::commands::chat_storage::AIConversationMessage {
                iri: "test:launch".into(), role: "user".into(), content: blocks,
                timestamp: 3_000, token_count: None, model: None, stop_reason: None,
                input_tokens: None, output_tokens: None, tool_result_refs: vec![],
            };
            let api = super::super::message_utils::message_to_api_format(&message);
            assert!(delegation_routing::latest_receipt(&[message]).is_none());
            use crate::ai::providers::{ContentBlock as ApiBlock, MessageContent};
            let MessageContent::ContentBlocks(parts) = api.content else {
                panic!("expected a user message");
            };
            assert_eq!(api.role, "user");
            assert!(matches!(parts.as_slice(), [ApiBlock::Text { text }] if text == request));
            let after = focus::load(&db, conversation).unwrap();
            assert_eq!(before.task_origins, after.task_origins);
            assert_eq!(before.objectives, after.objectives);
        }
    }

    // @story foundation:UserStory_1798410400966
    // @ac foundation:AcceptanceCriterion_1798459940940
    #[test]
    fn retry_reuses_unselected_project_handoff_without_claiming_completion() {
        use super::super::{delegation_routing, focus};
        use crate::ai::functions::delegation;
        use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};
        let mut conn = launch_fixture(PLAN, "Organize as entregas do projeto de teste.", false);
        let conversation = "test:conversation";
        let target = "test:pending-planning";
        let iri = |s, p, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri(target, "rdf:type", "foundation:Objective"),
                iri(target, "foundation:hasStatus", "foundation:Pending"),
                iri("test:project", "foundation:hasObjective", target),
            ],
            "test",
        )
        .unwrap();
        let opts = ReplayOptions {
            editing: false,
            thinking: false,
            focus_ids: None,
        };
        let initial = plan_replay(&mut conn, conversation, "test:nova", true, &opts).unwrap();
        assert!(initial.routed_delegation.is_none() && initial.confirmed_delegation.is_none());
        let previous = focus::load(&conn, conversation).unwrap();
        assert!(previous.links["test:launch"].is_empty() && previous.last_focus.is_empty());
        let request = |obj: &str| serde_json::json!({"objective_iri":obj,"agent_iri":"test:po","instruction":"Organize as entregas simuladas","expected_result":"Plano de teste"});
        let dispatch = |conn: &mut Connection, obj: &str| {
            delegation::create(
                conn,
                conversation,
                "test:assistant",
                "test:launch",
                &request(obj),
                None,
            )
        };
        let message = |role: &str, block| AIConversationMessage {
            iri: format!("test:{role}"),
            role: role.into(),
            content: vec![block],
            timestamp: 0,
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
            tool_result_refs: vec![],
        };
        for (obj, valid) in [("test:unknown", false), (target, true)] {
            let result = dispatch(&mut conn, obj);
            assert_eq!(result.success, valid, "{:?}", result.error);
            let receipt = delegation_routing::latest_receipt(&[
                message(
                    "assistant",
                    ContentBlock::ToolUse {
                        id: "delivery".into(),
                        name: "delegate_task".into(),
                        input: request(obj),
                        reason: Some("Organizar entregas".into()),
                    },
                ),
                message(
                    "user",
                    ContentBlock::ToolResult {
                        tool_use_id: "delivery".into(),
                        content: serde_json::to_string(&result).unwrap(),
                        is_error: Some(!result.success),
                        duration_ms: None,
                    },
                ),
            ]);
            if !valid {
                assert!(receipt.is_none());
                assert!(focus::load(&conn, conversation)
                    .unwrap()
                    .task_origins
                    .is_empty());
                continue;
            }
            let receipt = receipt.unwrap();
            let result = result.result.unwrap();
            let task = result["results"][0]["iri"].as_str().unwrap();
            assert_eq!(receipt, task);
            let repeated = plan_replay(&mut conn, conversation, "test:nova", true, &opts).unwrap();
            assert!(repeated.routed_delegation.is_none());
            let reply = repeated.confirmed_delegation.unwrap();
            assert!(reply.contains(task) && !reply.contains("conclu"));
            let after = focus::load(&conn, conversation).unwrap();
            assert_eq!(after.links, previous.links);
            assert_eq!(after.last_focus, previous.last_focus);
            assert_eq!(after.task_origins.len(), 1);
            assert_eq!(after.task_origins[task], [target]);
        }
    }

    #[test]
    fn launch_replay_preserves_human_scope_and_has_one_verified_dispatch() {
        use super::super::focus;
        for linked in [false, true] {
            let mut conn = launch_fixture(PLAN, LAUNCH, linked);
            // Simulate the explicit retry boundary, including an old oversized result.
            insert_msg(&mut conn, "test:old-tool", "test:conversation", "user", 4_000);
            attach_tool_result_block(&mut conn, "test:old-tool", "anthropic:Old");
            crate::owl::assert_raw_triples_with_tx(&mut conn, &[Triple::new("anthropic:Old",
                "anthropic:content", Object::Literal { value:"unused ".repeat(50_000),
                    datatype:Some("xsd:string".into()),language:None })],"test").unwrap();
            delete_messages_from_timestamp(&mut conn,"test:conversation",3_000,true).unwrap();
            let retry = |conn: &mut Connection| plan_replay(conn, "test:conversation","test:nova",true,
                &ReplayOptions{editing:false,thinking:true,focus_ids:None}).unwrap();
            let started = std::time::Instant::now();
            let first = retry(&mut conn);
            let (call, origin) = first.routed_delegation.expect("route to configured PO");
            assert_eq!(origin,"test:launch");
            assert_eq!(call.input["agent_iri"],"test:po");
            let instruction = call.input["instruction"].as_str().unwrap();
            assert!(instruction.contains("Aurora") && instruction.contains(LAUNCH));
            assert!(call.input.to_string().len()<2048 && !super::super::subconscious::should_retrieve(LAUNCH,linked,true));
            let ids = first.focus_ids.unwrap();
            assert!(ids.is_empty());
            assert!(call.input["objective_iri"].is_null());
            let blocks = super::super::response_content_to_blocks("", &[call], &[]).unwrap();
            let [crate::commands::chat_storage::ContentBlock::ToolUse { input, reason, .. }] = blocks.as_slice() else {panic!()};
            assert!(reason.is_some());
            let result = crate::ai::functions::delegation::create(&mut conn,"test:conversation","test:assistant",&origin,input,None);
            assert!(result.success,"{:?}",result.error);
            let entry = |role:&str, content| crate::commands::chat_storage::AIConversationMessage {
                iri:format!("test:{role}"), role:role.into(), content, timestamp:0, token_count:None,
                model:None, stop_reason:None, input_tokens:None, output_tokens:None, tool_result_refs:vec![],
            };
            let payload = serde_json::to_string(&result).unwrap();
            let bytes = input.to_string().len() + payload.len();
            let crate::commands::chat_storage::ContentBlock::ToolUse { id, .. } = &blocks[0] else { unreachable!() };
            let reply = crate::commands::chat_storage::ContentBlock::ToolResult {
                tool_use_id:id.clone(),content:payload,is_error:Some(false),duration_ms:None,
            };
            let receipt = super::super::delegation_routing::latest_receipt(&[
                entry("assistant",blocks),entry("user",vec![reply]),
            ]).unwrap();
            assert!(bytes < 4096);
            eprintln!("launch linked={linked} bytes={bytes} dispatch_to_receipt_ms={}",started.elapsed().as_millis());
            let task = result.result.unwrap()["results"][0]["iri"].as_str().unwrap().to_owned();
            assert_eq!(get_iri_property(&conn,&task,"foundation:assignee").unwrap().as_deref(),Some("test:po"));
            assert_eq!(get_iri_property(&conn,&task,"foundation:taskObjective").unwrap(),None);
            let repeated = retry(&mut conn);
            assert!(repeated.routed_delegation.is_none());
            let ack = repeated.confirmed_delegation.unwrap();
            assert!(ack.contains(&task) && !ack.contains("conclu"));
            let state = focus::load(&conn,"test:conversation").unwrap();
            assert_eq!(receipt,task);
            assert_eq!(state.task_origins.len(),1);
            assert_eq!(state.links[&origin],ids);
            assert_eq!(state.task_origins[&task],ids);
            assert_eq!(state.objectives.len(),1);
            if linked { assert_eq!(state.links["test:prior"], ["test:objective"]); }
        }
    }

    #[test]
    fn launch_never_guesses_an_authorization_or_crosses_a_conversation_boundary() {
        for (prior, request, allow) in [
            ("O que há na caixa de entrada?",LAUNCH,true),
            ("Quero lançar uma despesa no cartão.",LAUNCH,true),
            (PLAN,"Sim quero, vamos planejar esse lançamento sem criar e atribuir tarefas.",true),
            (PLAN,"Vamos planejar esse lançamento? Como criar e atribuir tarefas?",true),
            (PLAN,"Vamos planejar esse lançamento. Não quero criar e atribuir tarefas.",true),
            (PLAN,"Qual o andamento do lançamento?",true),(PLAN,LAUNCH,false),
        ] {
            let mut conn=launch_fixture(prior,request,false);
            let plan=plan_replay(&mut conn,"test:conversation","test:nova",allow,
                &ReplayOptions{editing:false,thinking:false,focus_ids:None}).unwrap();
            assert!(plan.routed_delegation.is_none(),"{request}");
            assert_eq!(super::super::focus::load(&conn,"test:conversation").unwrap().objectives.len(),1);
        }
    }

    #[test]
    fn launch_normal_send_and_reset_read_only_the_preceding_human_request() {
        let mut conn = launch_fixture(PLAN, LAUNCH, false);
        delete_messages_from_timestamp(&mut conn,"test:conversation",3_000,false).unwrap();
        let mut state=super::super::focus::load(&conn,"test:conversation").unwrap();
        let plan=|state:&super::super::focus::FocusState, chosen:Option<&[String]>|
            super::super::delegation_routing::plan_conversation_turn(
                &conn,"test:conversation","test:nova",LAUNCH,chosen,true,state,
            ).unwrap();
        assert!(plan(&state,Some(&[])).delegation.unwrap().input["objective_iri"].is_null());
        let next = plan(&state,None);
        assert_eq!(next.delegation.unwrap().input["agent_iri"],"test:po");
        state.history_through_tx=crate::owl::current_snapshot_tx(&conn).unwrap();
        let cleared=plan(&state,None);
        assert!(cleared.delegation.is_none());
    }

    // @solution foundation:Solution_1798584301631
    #[test]
    fn attachment_only_send_survives_page_reconciliation_without_showing_tool_results() {
        let mut conn = replay_fixture();
        let conv = "test:conversation";
        insert_msg(&mut conn, "test:upload", conv, "user", 4_000);
        let iri = |s, p, value: &str| Triple::new(s, p, Object::Iri(value.into()));
        let lit = |s, p, value: &str| Triple::new(s, p, Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        });
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[
            iri("test:upload", "foundation:hasContentBlock", "test:ref"),
            iri("test:ref", "rdf:type", "foundation:FileRefBlock"),
            iri("test:ref", "foundation:fileRef", "test:file"),
            lit("test:ref", "foundation:attachedFileName", "sample.png"),
            iri("test:file", "rdf:type", "foundation:File"),
            lit("test:file", "foundation:filePath", "/synthetic/sample.png"),
        ], "test").unwrap();
        let page = super::super::recent_message_page(&conn, conv, 10).unwrap();
        let rows = page["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["iri"], "test:replay-origin");
        assert_eq!(rows[1]["iri"], "test:upload");
        assert_eq!(rows[1]["text"], "");
        assert_eq!(rows[1]["attachments"][0]["fileName"], "sample.png");
    }

    fn replay_fixture() -> rusqlite::Connection {
        let mut conn = crate::ai::functions::delegation::fixture();
        let message = "test:replay-origin";
        insert_msg(&mut conn, message, "test:conversation", "user", 2_000);
        attach_text_block(&mut conn, message, "anthropic:ReplayOrigin");
        insert_msg(&mut conn, "test:tool-reply", "test:conversation", "user", 3_000);
        attach_tool_result_block(&mut conn, "test:tool-reply", "anthropic:ReplayToolResult");
        let iri = |s, p, value: &str| Triple::new(s, p, Object::Iri(value.into()));
        let lit = |s, p, value: &str| Triple::new(s, p, Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        });
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[
            iri("test:replay-route", "rdf:type", "foundation:SoftwareSetting"),
            iri("test:replay-route", "foundation:hasStatus", "foundation:Completed"),
            lit("test:replay-route", "foundation:settingKey", "specialistDelegationRoutes:test:nova"),
            lit("test:replay-route", "foundation:settingValue",
                r#"[{"agent_iri":"test:widget-designer","request_starts":["analise"],"required_terms":[["orçamento"]]}]"#),
            lit("anthropic:ReplayOrigin", "anthropic:text", "Analise o orçamento do projeto sintético."),
        ], "test").unwrap();
        conn
    }

    // @ac foundation:AcceptanceCriterion_1798553181044
    #[test]
    fn canonical_replay_page_is_pinned_and_preserves_the_origin() {
        use super::super::recent_message_page;
        let conv = "test:conversation";
        let mut conn = launch_fixture("First request", "Second request", false);
        let page = recent_message_page(&conn, conv, 2).unwrap();
        assert_eq!(page["has_more"], true);
        assert_eq!(page["messages"].as_array().unwrap().len(), 2);
        assert_eq!(page["messages"][1]["iri"], "test:launch");
        assert_eq!(page["snapshot_tx"], crate::owl::current_snapshot_tx(&conn).unwrap());
        delete_messages_from_timestamp(&mut conn, conv, 1_000, true).unwrap();
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[Triple::new(
            "anthropic:Prior", "anthropic:text", Object::Literal {
                value: "Changed".into(), datatype: Some("xsd:string".into()), language: None,
            },
        )], "test").unwrap();
        let edited = recent_message_page(&conn, conv, 2).unwrap();
        assert_eq!(edited["snapshot_tx"], crate::owl::current_snapshot_tx(&conn).unwrap());
        assert!(edited["snapshot_tx"].as_i64() > page["snapshot_tx"].as_i64());
        assert_eq!(edited["has_more"], false);
        assert_eq!(edited["messages"].as_array().unwrap().len(), 1);
        assert_eq!(edited["messages"][0]["iri"], "test:prior");
        assert_eq!(edited["messages"][0]["text"], "Changed");
        assert!(conn.is_autocommit());
    }

    // @solution foundation:Solution_1798563845143
    #[tokio::test]
    async fn explicit_retry_captures_human_revision_once_and_never_leaks_to_recovery() {
        use crate::ai::functions::delegation::retry::{dispatch, dispatch_with_manual};
        use super::super::{history_reset, retry_trace};
        let mut conn = replay_fixture();
        let conv = "test:conversation";
        let plan = || ReplayOptions { editing: false, thinking: false, focus_ids: None };
        let first = plan_replay(&mut conn, conv, "test:nova", true, &plan()).unwrap();
        let (call, origin) = first.routed_delegation.unwrap();
        assert_eq!(origin, "test:replay-origin");
        let normalized = |call| {
            let blocks = super::super::response_content_to_blocks("", &[call], &[]).unwrap();
            let [crate::commands::chat_storage::ContentBlock::ToolUse { input, reason, .. }] = blocks.as_slice()
                else { panic!("expected one tool call") };
            assert!(reason.is_some());
            input.clone()
        };
        let args = normalized(call);
        for _ in 0..2 {
            let failed = dispatch(&mut conn, conv, "test:assistant", &origin, &args, true, false, None);
            assert!(!failed.success);
        }
        // A plain recovery gets no new correction, even with the missing reason fixed.
        assert!(!dispatch(&mut conn, conv, "test:assistant", &origin, &args, true, true, None).success);
        let lock = history_reset::reserve(conv, true).unwrap();
        assert!(history_reset::reserve(conv, true).is_err());
        assert!(history_reset::reserve(conv, false).is_err());
        let trace = retry_trace::RetryTrace::new("manual".into());
        delete_messages_from_timestamp_traced(&mut conn, conv, 2_000, true, Some(&trace)).unwrap();
        trace.capture_dispatch(&conn, conv).unwrap();
        assert!(retry_trace::current_dispatch().is_none());
        retry_trace::RETRY_TRACE.scope(trace, async {
            let grant = retry_trace::current_dispatch().unwrap();
            assert!(tokio::spawn(async { retry_trace::current_dispatch().is_none() }).await.unwrap());
            let replay = plan_replay(&mut conn, conv, "test:nova", true, &plan()).unwrap();
            let (second, user) = replay.routed_delegation.unwrap();
            assert_eq!(user, origin);
            let response = dispatch_with_manual(&mut conn, conv, "test:assistant", &user,
                &normalized(second), true, true, None, Some(&grant));
            assert!(response.success, "{response:?}");
            let verified = plan_replay(&mut conn, conv, "test:nova", true, &plan()).unwrap();
            assert!(verified.routed_delegation.is_none());
            assert!(verified.confirmed_delegation.unwrap().contains(
                response.result.unwrap()["results"][0]["iri"].as_str().unwrap()));
        }).await;
        assert!(retry_trace::current_dispatch().is_none());
        drop(lock);
        assert!(!history_reset::is_reserved(conv));
    }

    #[test]
    fn recovery_only_plans_an_unanswered_human_request() {
        let mut conn = replay_fixture();
        let plan = |conn: &mut Connection| {
            plan_pending_request(conn, "test:conversation", "test:nova").unwrap()
        };
        assert!(plan(&mut conn).is_none(), "tool result must not dispatch");
        delete_messages_from_timestamp(&mut conn, "test:conversation", 2_000, true).unwrap();
        let first = plan(&mut conn).unwrap();
        let resumed = plan(&mut conn).unwrap();
        assert_eq!(first.focus_ids, resumed.focus_ids);
        let (call, origin) = resumed.routed_delegation.unwrap();
        assert!(call.input["objective_iri"].is_null() && first.focus_ids.unwrap().is_empty());
        let blocks = super::super::response_content_to_blocks("", &[call], &[]).unwrap();
        let [crate::commands::chat_storage::ContentBlock::ToolUse { input, .. }] = blocks.as_slice()
            else { panic!() };
        let result = crate::ai::functions::delegation::create(
            &mut conn, "test:conversation", "test:assistant", &origin, input, None,
        );
        assert!(result.success);
        let prior = plan(&mut conn).unwrap();
        assert!(prior.routed_delegation.is_none());
        assert!(prior.confirmed_delegation.unwrap()
            .contains(result.result.unwrap()["results"][0]["iri"].as_str().unwrap()));
        assert_eq!(super::super::focus::load(&conn, "test:conversation").unwrap().task_origins.len(), 1);
    }

    #[test]
    fn replay_uses_shared_planning_and_reuses_task_for_the_original_blocks() {
        let mut conn = replay_fixture();
        let replay = ReplayOptions { editing: false, thinking: true, focus_ids: None };
        let first = plan_replay(&mut conn, "test:conversation", "test:nova", true, &replay).unwrap();
        let focus = first.focus_ids.unwrap();
        assert!(focus.is_empty());
        let (call, origin) = first.routed_delegation.unwrap();
        assert_eq!(origin, "test:replay-origin");
        assert!(first.confirmed_delegation.is_none());

        let blocks = super::super::response_content_to_blocks("", &[call], &[]).unwrap();
        let [crate::commands::chat_storage::ContentBlock::ToolUse { input, reason, .. }] = blocks.as_slice() else {
            panic!("Expected one valid delegation");
        };
        assert!(reason.is_some());
        let outcome = crate::ai::functions::delegation::create(
            &mut conn, "test:conversation", "test:assistant", &origin, input, None,
        );
        assert!(outcome.success, "{:?}", outcome.error);
        let result = outcome.result.unwrap();
        let task = result["results"][0]["iri"].as_str().unwrap();
        let retry = plan_replay(&mut conn, "test:conversation", "test:nova", true, &replay).unwrap();
        assert_eq!(retry.focus_ids, Some(focus.clone()));
        assert!(retry.routed_delegation.is_none());
        assert!(retry.confirmed_delegation.unwrap().contains(task));
        let state = super::super::focus::load(&conn, "test:conversation").unwrap();
        assert_eq!(state.task_origins[task], focus);
        assert_eq!(state.delegation_requests.len(), 1);
        crate::owl::with_transaction(&mut conn, |conn| {
            super::super::focus::record_receipt(conn, "test:conversation", task, 1, "fixture", "test:later", Some("foundation:Rejected"))
        }).unwrap();
        let state = super::super::focus::load(&conn, "test:conversation").unwrap();
        assert_eq!(state.links["test:later"], focus);

        insert_msg(&mut conn, "test:later", "test:conversation", "user", 4_000);
        attach_text_block(&mut conn, "test:later", "anthropic:LegacyReceipt");
        // Legacy receipts have the same stored role as a human request.
        assert_eq!(latest_human_message(&conn, "test:conversation").unwrap().as_deref(), Some(origin.as_str()));
        assert!(!has_pending_user_message(&conn, "test:conversation"));
        delete_messages_from_timestamp(&mut conn, "test:conversation", 2_000, true).unwrap();
        assert!(Individual::get(&conn, "test:later").unwrap().is_some());
        assert!(has_pending_user_message(&conn, "test:conversation"));
        let replay_with_receipt = plan_replay(&mut conn, "test:conversation", "test:nova", true, &replay).unwrap();
        assert!(replay_with_receipt.confirmed_delegation.unwrap().contains(task));
        assert!(replay_with_receipt.routed_delegation.is_none());

        Individual::clear_property(&mut conn, &origin, "foundation:hasContentBlock", "test").unwrap();
        attach_text_block(&mut conn, &origin, "anthropic:EditedReplayOrigin");
        store::assert_triples(&mut conn, &[Triple::new("anthropic:EditedReplayOrigin", "anthropic:text",
            Object::Literal {
                value: "Analise o orçamento do outro projeto.".into(),
                datatype: Some("xsd:string".into()), language: None,
            })], "test").unwrap();
        let edit = ReplayOptions { editing: true, thinking: true, focus_ids: Some(vec!["test:objective".into()]) };
        let edited = plan_replay(&mut conn, "test:conversation", "test:nova", true, &edit).unwrap();
        assert_eq!(edited.focus_ids, Some(vec!["test:objective".into()]));
        assert!(edited.routed_delegation.is_none());
        assert!(edited.confirmed_delegation.unwrap().contains("precisa ser confirmado"));
        assert_eq!(super::super::focus::load(&conn, "test:conversation").unwrap().task_origins[task], focus);
    }

    #[test]
    fn recovery_keeps_memory_for_a_current_topical_request() {
        let mut conn = setup_test_db();
        insert_msg(&mut conn, "test:topic-message", "test:memory-chat", "user", 2_000);
        attach_text_block(&mut conn, "test:topic-message", "anthropic:TopicFixture");
        let literal = |text: &str| Object::Literal {
            value: text.into(), datatype: Some("xsd:string".into()), language: None,
        };
        store::assert_triples(&mut conn, &[
            Triple::new("anthropic:TopicFixture", "anthropic:text", literal("Consulte Projeto Continue QA731")),
            Triple::new("test:project", "rdf:type", Object::Iri("test:Project".into())),
            Triple::new("test:project", "rdfs:label", literal("Projeto Continue QA731")),
        ], "test").unwrap();
        super::super::subconscious::test_cached_recovery(&mut conn, "test:topic-message", "test:project");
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
        assert!(!super::super::subconscious::should_retrieve("Por favor, continue!",true,false));
        super::super::subconscious::clear_selection(&mut conn, "test:memory-message").unwrap();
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
