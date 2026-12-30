use super::super::log_backend;
use super::trace;
use crate::ai::local::LocalProvider;
use crate::ai::openai_responses::OpenAIResponsesProvider;
use crate::ai::providers::{
    ClaudeProvider, ContentBlock as ApiContentBlock, MessageContent, OpenRouterProvider,
};
use crate::ai::{AiProvider, GenerateResponse, ToolCall};
use crate::commands::chat::cancellation::AiCancellationState;
use crate::commands::chat::loop_tools::{build_conversation_tools_for_scope, build_system_prompt};
use crate::commands::chat::message_utils::{
    extract_and_save_file_summaries, inject_attachments_for_current_turn, inject_datetime_context,
    inject_file_binaries_into_placeholders, message_to_api_format,
    response_content_to_blocks, sanitize_tool_pairs,
};
use crate::commands::chat::settings::AgentConfig;
use crate::commands::chat::tool_execution::execute_tools_from_message;
use crate::commands::chat_storage::{
    create_assistant_message, load_conversation_history_preserving_turns,
    log_api_call, AIConversationMessage, ContentBlock,
};
use crate::owl::DbExecutor;
use std::time::Instant;
use tauri::Emitter;

pub(super) const MAX_TOOL_LOOPS: usize = 200;

/// Context injected only on the first API call of a new user turn.
/// During recovery loops this is None — history already contains everything.
pub struct FirstTurnContext {
    pub focus_ids: Option<Vec<String>>,
    pub confirmed_delegation: Option<String>,
    pub routed_delegation: Option<(ToolCall, String)>,
    pub camera_images: Option<Vec<String>>,
    pub attachment_binaries: Vec<(String, String)>,
    pub files_needing_summary: Vec<(String, String)>,
    pub blackboard_context: Option<String>,
}

pub(super) async fn chat_provider(
    app: &tauri::AppHandle,
    executor: &DbExecutor,
    agent_config: &AgentConfig,
) -> Result<AiProvider, String> {
    let provider = if agent_config.is_local {
        let model_path =
            crate::commands::local_model::resolve_model_path(app, &agent_config.model_identifier)?
                .to_string_lossy()
                .into_owned();
        AiProvider::Local(
            LocalProvider::new(model_path)
                .with_session_cache(agent_config.local_profile.clone(), &agent_config.agent_iri),
        )
    } else if url::Url::parse(&agent_config.base_url)
        .ok()
        .and_then(|url| url.host_str().map(|host| host == "api.openai.com"))
        .unwrap_or(false)
    {
        let token = if agent_config.authentication_mode == "chatgpt_plan" {
            crate::ai::chatgpt_auth::access_token(executor).await?
        } else {
            agent_config.api_key.clone()
        };
        AiProvider::OpenAIResponses(OpenAIResponsesProvider::new(
            token,
            agent_config.model_identifier.clone(),
            agent_config.timeout_secs,
        ).with_effort(agent_config.reasoning_effort.clone()))
    } else if agent_config.base_url.contains("openrouter.ai") {
        AiProvider::OpenRouter(OpenRouterProvider::with_model(
            agent_config.api_key.clone(),
            agent_config.base_url.clone(),
            agent_config.model_identifier.clone(),
            agent_config.fallback_models.clone(),
            agent_config.timeout_secs,
        ))
    } else {
        AiProvider::Claude(ClaudeProvider::with_model(
            agent_config.api_key.clone(),
            agent_config.model_identifier.clone(),
            agent_config.timeout_secs,
        ))
    };
    Ok(provider)
}

/// The single shared conversation loop used by both chat__send_and_reply and recovery.
///
/// Recovery carries its cancellation handle across preparation and provider dispatch.
/// Never reset a Stop received while loading the agent or executing a pending tool.
// @story foundation:UserStory_1796701884929
// @ac foundation:AcceptanceCriterion_1796701856234
pub async fn run_conversation_loop(
    app: &tauri::AppHandle,
    executor: &DbExecutor,
    conversation_id: &str,
    agent_config: &AgentConfig,
    first_turn_ctx: Option<FirstTurnContext>,
    silent: bool,
    thinking_enabled: bool,
    accepted_at: Option<Instant>,
    cancellation: &AiCancellationState,
    cancel_rx: Option<tokio::sync::oneshot::Receiver<()>>,
) -> Result<(), String> {
    super::compaction::cancel_compaction(conversation_id);
    let mut cancel_rx = cancel_rx.unwrap_or_else(|| cancellation.begin(conversation_id));

    let provider = chat_provider(app, executor, agent_config).await?;
    let _replay_scope = crate::ai::openai_responses::enter_generation(&provider);
    let (budget, reserve) = agent_config.budget.for_provider(&provider, agent_config.max_output_tokens)?;
    let (input_target, _) = budget.input(reserve)?;
    let mut last_preflight = 0;

    let mut memory = super::subconscious::TurnMemory::default();
    let mut generation = crate::ai::context_budget::Generation::default();
    let mut generation_epoch = None;
    let mut procedure = None;
    let direct = first_turn_ctx.as_ref().is_some_and(|c| c.routed_delegation.is_some() || c.confirmed_delegation.is_some());
    let mut loop_count = 0;
    let mut strip_thinking = false;
    let mut is_first_iteration = true;
    let mut none_stop_retries = 0usize;
    let mut empty_end_nudged = false;
    let mut nudge_at = None;
    let mut tool_fingerprints: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    let loop_start = std::time::Instant::now();
    let mut trace_steps: Vec<trace::TraceStep> = Vec::new();
    let mut total_input_tokens = 0usize;
    let mut total_output_tokens = 0usize;
    let mut termination_reason = "end_turn";
    let mut loop_error: Option<String> = None;

    // @story foundation:UserStory_1797093491641
    // @ac foundation:AcceptanceCriterion_1797093497043
    // Foundation architecture and widget type context are static for the entire lifetime
    // of a conversation — loading them once here avoids one executor.read() per iteration.
    let context_started = std::time::Instant::now();
    let (foundation_context, widget_context) = executor
        .read(|conn| {
            Ok((
                super::foundation_context::foundation_architecture_context(conn),
                crate::commands::widget::widget_system_context(conn),
            ))
        })
        .await
        .unwrap_or_default();
    if let Some(trace) = super::retry_trace::current() {
        trace.mark("foundation_widget_context", context_started);
    }

    // Load history once — cached in memory for all iterations.
    // Each iteration appends the new assistant + tool_result messages to the cache
    // instead of reloading the full history from DB every turn.
    if !silent {
        if let Some(event) = cancellation.activity(
            conversation_id, "prep", "Loading history...", None, None,
        ) {
            app.emit("ai-status", event).ok();
        }
    }
    let history_start = std::time::Instant::now();
    // Keep per-message identity for receipt, epoch and quarantine checks on every provider.
    let (mut cached_history, mut cached_tokens) = load_conversation_history_preserving_turns(
        executor, conversation_id, input_target,
    ).await?;
    let (human_conversation, coordinator) = executor.read({
        let conversation = conversation_id.to_owned();
        let agent = agent_config.agent_iri.clone();
        let scope = agent_config.tool_scope.clone();
        move |conn| {
            let human = crate::core_ontology::conversation::is_human_conversation(conn, &conversation)
                .map_err(|e| e.to_string())?;
            Ok((human, super::coordination::Coordinator::load(conn, &agent, human, &scope)?))
        }
    }).await?;
    if let Some(trace) = super::retry_trace::current() {
        trace.mark("history", history_start);
    }
    log_backend(
        "debug",
        &format!(
            "[ENGINE] Initial history loaded in {}ms (msgs={}, tokens={})",
            history_start.elapsed().as_millis(),
            cached_history.len(),
            cached_tokens
        ),
    );

    // Only a dispatch executed in this fresh human turn can receive an
    // acceptance acknowledgement. Recovery and explicit retries reconcile separately.
    let new_turn_start = (human_conversation && !silent && accepted_at.is_some()
        && super::retry_trace::current().is_none()).then_some(cached_history.len());
    let mut iter_start = std::time::Instant::now();

    'main: loop {
        loop_count += 1;
        let iter_elapsed_ms = loop_start.elapsed().as_millis();
        log_backend(
            "info",
            &format!(
                "[ENGINE] Iteration {} started (elapsed={}ms, cached_msgs={}, cached_tokens={})",
                loop_count,
                iter_elapsed_ms,
                cached_history.len(),
                cached_tokens
            ),
        );

        if loop_count > MAX_TOOL_LOOPS {
            let msg =
                "Too many tool execution loops — stopping to prevent infinite loop".to_string();
            termination_reason = "max_loops";
            loop_error = Some(msg);
            break 'main;
        }

        if cancellation.is_cancelled(conversation_id) {
            termination_reason = "cancelled";
            break 'main;
        }

        // @story foundation:UserStory_1798410400966
        // @ac foundation:AcceptanceCriterion_1798410424422
        // @ac foundation:AcceptanceCriterion_1798410424463
        // Refresh the index each generation, including asynchronous updates.
        let (focus_state, personal, work) = executor.read({
            let conversation = conversation_id.to_owned();
            let recent_users: Vec<_> = if human_conversation && agent_config.tool_scope.chat_allows("describe_individual") {
                cached_history.iter().rev().filter(|msg| msg.role == "user"
                    && !msg.iri.starts_with("synthetic:")
                    && msg.stop_reason.as_deref() != Some(crate::commands::chat_storage::TASK_RECEIPT_STOP_REASON)
                    && msg.content.iter().any(|b| !matches!(b, ContentBlock::ToolResult { .. })))
                    .take(8).map(|m|m.iri.clone()).collect()
            } else { vec![] };
            move |conn| {
                let state = super::focus::load(conn, &conversation)?;
                let work = state.recent_work(conn, &conversation, &recent_users)?;
                Ok((state, super::focus::load_personal(conn, &conversation)?, work))
            }
        }).await?;
        let selected_focus = first_turn_ctx.as_ref().and_then(|ctx| ctx.focus_ids.clone())
            .or_else(|| cached_history.iter().rev().find(|m| !is_task_receipt(m, &focus_state))
                .and_then(|m| focus_state.links.get(&m.iri).cloned()))
            .unwrap_or_default();
        let selected_focus = focus_state.validate_ids(&selected_focus).unwrap_or_default();
        let scoped = focus_state.has_objective_context() || !selected_focus.is_empty()
            || first_turn_ctx.as_ref().is_some_and(|ctx| ctx.focus_ids.is_some());
        let mut history = super::focus::select_history(&cached_history, &focus_state, &selected_focus);

        // A late update must not replace the newest human request or a pending tool result.
        while history.last().is_some_and(|m| is_task_receipt(m, &focus_state)) {
            history.pop();
        }

        {
            let mut pending_q: Option<(String, usize)> = None; // (tool_use_id, assistant_index)
            for (i, msg) in history.iter().enumerate().rev() {
                if is_task_receipt(msg, &focus_state) {
                    continue;
                }
                if msg.role == "assistant" {
                    let q_id = msg.content.iter().find_map(|b| match b {
                        ContentBlock::ToolUse { id, name, input, .. } if name == "ask_question" && super::structured_question::valid(input) => {
                            Some(id.clone())
                        }
                        ContentBlock::QuestionOutput { id, .. } => Some(id.clone()),
                        _ => None,
                    });
                    if let Some(id) = q_id {
                        let already_answered = history.iter().skip(i + 1).any(|m| {
                            m.role == "user"
                                && m.content.iter().any(|b| {
                                    matches!(b,
                                    ContentBlock::ToolResult { tool_use_id, .. }
                                    if tool_use_id == &id)
                                })
                        });
                        if !already_answered {
                            pending_q = Some((id, i));
                        }
                    }
                    break;
                }
            }

            if let Some((_q_id, q_idx)) = pending_q {
                let user_message_after = history.iter().skip(q_idx + 1).any(|m| {
                    !is_task_receipt(m, &focus_state) && m.role == "user"
                        && m.content
                            .iter()
                            .any(|b| !matches!(b, ContentBlock::ToolResult { .. }))
                });

                if user_message_after {
                    log_backend(
                        "info",
                        "[ENGINE] Unanswered ask_question — user continued; dismiss will be injected in-memory",
                    );
                    // Do NOT create a DB record: the dismiss timestamp would fall after the user's
                    // new message, causing the history validator to see the wrong order and strip the
                    // tool_use instead. sanitize_tool_pairs injects the synthetic ToolResult into
                    // api_messages before the API call.
                } else {
                    log_backend(
                        "info",
                        "[ENGINE] Conversation paused — waiting for user answer to ask_question",
                    );
                    termination_reason = "question";
                    break 'main;
                }
            }
        }

        let ended_cleanly = history.last().map_or(false, |m| {
            m.role == "assistant"
                && m.content.is_empty()
                && m.stop_reason.as_deref() == Some("end_turn")
        });
        if ended_cleanly {
            log_backend(
                "info",
                "[ENGINE] Conversation already ended cleanly — nothing to do",
            );
            break 'main;
        }

        let mut api_messages: Vec<crate::ai::ChatMessage> =
            history.iter().map(|message| {
                let mut api_message = message_to_api_format(message);
                if is_task_receipt(message, &focus_state) {
                    api_message.role = "assistant".to_owned();
                }
                api_message
            }).collect();

        let source = crate::ai::context_budget::Source::capture(
            &api_messages, &history.iter().map(|m| m.iri.as_str()).collect::<Vec<_>>(),
        );
        if generation_epoch.replace(focus_state.history_through_tx)
            .is_some_and(|old| old != focus_state.history_through_tx) {
            termination_reason = "history_changed";
            break 'main;
        }
        // File binaries: re-inject on every iteration. On iterations 2+ the history
        // is reloaded from DB (which only stores FileRef, not the binary), so
        // message_to_api_format produces an [Attached file:] placeholder. The function
        // below finds that placeholder message and replaces it with the actual binary.
        if let Some(ref ctx) = first_turn_ctx {
            inject_file_binaries_into_placeholders(&mut api_messages, &ctx.attachment_binaries);
        }

        // Camera frames and system hints: first iteration only.
        if is_first_iteration {
            if let Some(ref ctx) = first_turn_ctx {
                inject_attachments_for_current_turn(
                    &mut api_messages,
                    ctx.camera_images.as_deref(),
                    &ctx.files_needing_summary,
                );
            }
        }

        sanitize_tool_pairs(&mut api_messages);
        inject_datetime_context(&mut api_messages);

        if empty_end_nudged {
            // Keep this synthetic item in its original position if the model
            // answers the nudge with another tool call.
            let at = *nudge_at.get_or_insert(api_messages.len());
            api_messages.insert(at.min(api_messages.len()), crate::ai::ChatMessage {
                tool_result_refs: Vec::new(),
                is_context_summary: false,
                is_context_continuation: true,
                role: "user".to_string(),
                content: crate::ai::providers::MessageContent::Text(
                    "[System] You returned an empty response. You MUST reply to the user with text now — \
                     summarize what was done, report the result, or explain what happened.".to_string()
                ),
            });
        }

        if strip_thinking {
            log_backend("warn", "[ENGINE] Stripping thinking blocks from history (previous 400 thinking-block error)");
            for msg in api_messages.iter_mut() {
                if msg.role != "assistant" {
                    continue;
                }
                if let MessageContent::ContentBlocks(ref mut blocks) = msg.content {
                    blocks.retain(|b| {
                        !matches!(
                            b,
                            ApiContentBlock::Thinking { .. }
                                | ApiContentBlock::RedactedThinking { .. }
                        )
                    });
                }
            }
            api_messages.retain(|m| {
                if m.role != "assistant" {
                    return true;
                }
                match &m.content {
                    MessageContent::ContentBlocks(b) => !b.is_empty(),
                    _ => true,
                }
            });
        }

        let last_role = api_messages.last().map(|m| m.role.as_str());
        if last_role == Some("assistant") {
            log_backend("info", "[ENGINE] Conversation ends with assistant message after sanitization — nothing to do");
            break 'main;
        }

        let conversation_id_for_validation = conversation_id.to_string();
        let is_active = executor
            .read(move |conn| {
                Ok(crate::core_ontology::conversation::is_active_conversation(
                    conn,
                    &conversation_id_for_validation,
                ))
            })
            .await?;
        if !is_active {
            log_backend(
                "info",
                &format!(
                    "[ENGINE] Conversation {} was retracted while loading history; stopping",
                    conversation_id,
                ),
            );
            termination_reason = "conversation_inactive";
            break 'main;
        }

        if api_messages.is_empty() {
            loop_error =
                Some("Conversation history is empty — cannot send request to Claude".to_string());
            termination_reason = "error";
            break 'main;
        }

        let camera_count = first_turn_ctx
            .as_ref()
            .and_then(|ctx| ctx.camera_images.as_ref())
            .filter(|f| !f.is_empty())
            .map(|f| f.len());

        let preparation_started = std::time::Instant::now();
        let mut system_prompt = build_system_prompt(
            agent_config,
            &foundation_context,
            &widget_context,
            camera_count,
            conversation_id,
        );

        system_prompt.push_str(&coordinator.instruction);
        if human_conversation {
            system_prompt.push_str("\nContinue the conversation across topics. Objectives are optional. Use relevant verified links only. Never request or create a goal merely to act or delegate. Task status is evidence of state, not proof of outcome.");
        }
        let avatar_emotion = human_conversation && !silent
            && agent_config.agent_iri == "foundation:LocalAIAssistant";
        if avatar_emotion {
            system_prompt.push_str(super::avatar::EMOTION_INSTRUCTION);
        }

        // The global blackboard summary can contain unrelated objectives.
        let blackboard_context = if scoped || first_turn_ctx.as_ref().is_some_and(|ctx| ctx.routed_delegation.is_some()) {
            None
        } else if is_first_iteration {
            first_turn_ctx
                .as_ref()
                .and_then(|ctx| ctx.blackboard_context.clone())
        } else {
            super::build_blackboard_context(executor, conversation_id).await
        };

        let mut tools = build_conversation_tools_for_scope(&agent_config.tool_scope);
        super::delegation_routing::after_failed_dispatch(&cached_history, &mut system_prompt, &mut tools);
        let prior_dispatch = first_turn_ctx.as_ref().and_then(|ctx| ctx.confirmed_delegation.as_deref());
        // @ac foundation:AcceptanceCriterion_1798645832979
        let acceptance = if prior_dispatch.is_none() {
            super::delegation_routing::fresh_dispatch_confirmation(&cached_history, new_turn_start, &work)
        } else {
            None
        };
        let receipt_only = prior_dispatch.is_some() || acceptance.is_some()
            || super::delegation_routing::latest_receipt(&cached_history).is_some();
        if receipt_only {
            tools.clear();
            system_prompt.push_str("\nUse only verified dispatch state. Explain conflicts, failures or pending work briefly. Do not dispatch again or claim an outcome without evidence.");
        }
        if let Some(trace) = super::retry_trace::current() {
            trace.mark("prompt_and_tools", preparation_started);
        }

        let mut request = crate::ai::GenerateRequest {
            messages: api_messages,
            max_tokens: Some(reserve),
            temperature: None,
            system: Some(system_prompt),
            blackboard_context,
            tools: (!tools.is_empty()).then_some(tools),
            supports_web_tools: !receipt_only && agent_config.supports_web_tools,
            thinking: if thinking_enabled {
                Some(crate::ai::ThinkingConfig::Adaptive)
            } else {
                None
            },
            tool_choice: None,
        };
        if scoped || human_conversation {
            crate::ai::objective_context::attach_index(
                &mut request, &selected_focus, &focus_state.context_index(&selected_focus, &personal),
                &agent_config.agent_iri, &format!("{conversation_id}:{}", focus_state.history_through_tx),
                &work, prior_dispatch,
            );
        }

        if generation.active() && !memory.still_authorized(executor, agent_config).await {
            generation.reset(&provider, "recall_access");
        }
        let raw_len = request.messages.len();
        let locked = generation.resume(&provider, &source, &mut request);
        let mut memory_preflight = None;
        // @ac foundation:AcceptanceCriterion_1798553945480
        // Recover only against the human request actually present in this projection.
        // No lookup on automatic receipts, tool results, or direct dispatch.
        if locked == 0 && human_conversation && !direct && !silent && acceptance.is_none() {
            let human = |m: &AIConversationMessage| m.role=="user" && !is_task_receipt(m,&focus_state)
                && m.content.iter().any(|b| !matches!(b,ContentBlock::ToolResult{..}));
            if let Some(message) = cached_history.iter().rev().find(|m| human(m))
                .filter(|m| history.iter().any(|included|included.iri==m.iri)) {
                let text=message.content.iter().filter_map(|b|match b {
                    ContentBlock::Text{text}=>Some(text.as_str()),_=>None
                }).collect::<Vec<_>>().join(" ");
                if procedure.is_none() && super::subconscious::should_retrieve(&text, scoped, direct) {
                    let step = crate::process_automation::procedures::Work::Chat { origin: conversation_id.into() };
                    let hint = crate::process_automation::procedures::retrieve(
                        executor, step, &agent_config.agent_iri, &text, request.tools.as_deref().unwrap_or_default(),
                    ).await;
                    procedure = Some((message.iri.clone(), hint));
                }
                if let Some((id, hint)) = &procedure {
                    if id == &message.iri { hint.apply(&mut request, input_target.saturating_add(reserve as usize)); }
                }
                // @solution foundation:Solution_1798584301314
                // Measure the complete candidate, including procedure hints, just once.
                memory_preflight = memory.apply(Some((app,cancellation)), executor, conversation_id,
                    agent_config, &message.iri, &text, scoped, direct, &mut request, &provider, budget).await;
            }
        }
        if cancellation.is_cancelled(conversation_id) {
            termination_reason = "cancelled";
            break 'main;
        }

        let conversation_id_for_validation = conversation_id.to_string();
        let is_active = executor
            .read(move |conn| {
                Ok(crate::core_ontology::conversation::is_active_conversation(
                    conn,
                    &conversation_id_for_validation,
                ))
            })
            .await?;
        if !is_active {
            log_backend(
                "info",
                &format!(
                    "[ENGINE] Conversation {} was retracted before provider request; stopping",
                    conversation_id,
                ),
            );
            termination_reason = "conversation_inactive";
            break 'main;
        }

        let llm_start = std::time::Instant::now();
        let routed_delegation = first_turn_ctx.as_ref()
            .filter(|_| is_first_iteration && loop_count == 1)
            .and_then(|ctx| ctx.routed_delegation.as_ref());
        let deterministic = routed_delegation.is_some() || acceptance.is_some();
        if !deterministic {
            // The same path handles normal sends, post-tool rounds and recovery.
            match generation.admit(&provider, &mut request, budget, true, source, raw_len, memory_preflight) {
                Ok(report) => last_preflight = report.before,
                Err(error) => {
                    loop_error = Some(error);
                    termination_reason = "context_budget";
                    break 'main;
                }
            }
        }
        let routed_response = acceptance.or_else(|| {
            routed_delegation.map(|(call, _)| GenerateResponse {
                content: String::new(),
                tool_calls: vec![call.clone()],
                thinking_blocks: Vec::new(),
                stop_reason: Some("tool_use".into()),
                usage: None,
                model_used: None,
            })
        });
        let api_result = if let Some(response) = routed_response {
            tokio::select! {
                biased;
                _ = &mut cancel_rx => {
                    log_backend("info", "[ENGINE] Cancelled before specialist dispatch or receipt");
                    termination_reason = "cancelled";
                    break 'main;
                }
                result = std::future::ready(Ok(response)) => result,
            }
        } else {
            if !silent {
                let avatar = if request.thinking.is_some() { "thinking" } else { "typing" };
                // Only a public purpose, independent of the selected provider or chat scope.
                let intent = history.last().filter(|m| m.role == "user")
                    .and_then(|m| super::step_intent::for_step(&m.content));
                if let Some(event) = cancellation.generation(conversation_id, avatar, intent) {
                    app.emit("ai-status", event).ok();
                }
            }
            if let Some(trace) = super::retry_trace::current() {
                trace.mark("provider_dispatch", std::time::Instant::now());
                app.emit(
                    "chat-retry-provider-dispatch",
                    serde_json::json!({"attemptId": trace.id, "conversationId": conversation_id}),
                )
                .ok();
            }
            log_backend("info", "[ENGINE] Calling AI provider (streaming)...");
            tokio::select! {
                biased;
                _ = &mut cancel_rx => {
                    log_backend("info", "[ENGINE] Cancelled mid-request");
                    termination_reason = "cancelled";
                    break 'main;
                }
                result = provider.generate_stream(request, app, conversation_id) => result,
            }
        };
        let response_finished = Instant::now();
        let llm_ms = response_finished.duration_since(llm_start).as_millis();

        let api_response = match api_result {
            Ok(r) => r,
            Err(e)
                if !strip_thinking
                    && e.contains("thinking")
                    && e.contains("cannot be modified") =>
            {
                log_backend(
                    "warn",
                    &format!(
                        "[ENGINE] Thinking block error, retrying without thinking: {}",
                        e
                    ),
                );
                generation.reset(&provider, "thinking_policy");
                strip_thinking = true;
                is_first_iteration = false;
                continue;
            }
            Err(e) => {
                loop_error = Some(format!("AI error: {}", e));
                termination_reason = "error";
                break 'main;
            }
        };

        if receipt_only && !api_response.tool_calls.is_empty() {
            loop_error = Some("Unexpected tool call during read-only delegation summary.".into());
            termination_reason = "error";
            break 'main;
        }
        is_first_iteration = false;

        let stop_reason = match api_response.stop_reason.clone() {
            Some(r) => {
                none_stop_retries = 0;
                r
            }
            None => {
                none_stop_retries += 1;
                if none_stop_retries >= 3 {
                    loop_error = Some(
                        "API returned a truncated response (stop_reason=None) 3 consecutive times"
                            .to_string(),
                    );
                    termination_reason = "error";
                    break 'main;
                }
                log_backend(
                    "warn",
                    &format!(
                        "[ENGINE] stop_reason=None — truncated response, retry {}/3",
                        none_stop_retries
                    ),
                );
                continue;
            }
        };
        let usage = api_response.usage.as_ref();
        log_backend(
            "info",
            &format!(
            "[ENGINE] {} in {}ms (stop_reason={}, in={}, out={}, iter_since_last={}ms)",
            if deterministic { "Delegation resolved" } else { "LLM responded" },
            llm_ms,
            stop_reason,
            usage.map(|u| u.input_tokens).unwrap_or(0),
            usage.map(|u| u.output_tokens).unwrap_or(0),
            iter_start.elapsed().as_millis(),
        ),
        );
        iter_start = std::time::Instant::now();
        if let Some(u) = usage {
            total_input_tokens += u.input_tokens as usize;
            total_output_tokens += u.output_tokens as usize;
        }

        let (content, emotion) = super::avatar::extract_emotion(&api_response.content);
        let content_blocks = response_content_to_blocks(
            &content,
            &api_response.tool_calls,
            &api_response.thinking_blocks,
        )?;

        let content_blocks = extract_and_save_file_summaries(content_blocks, executor).await;

        if content_blocks.is_empty() && stop_reason != "tool_use" && stop_reason != "tool_calls" {
            if !empty_end_nudged {
                log_backend("warn", "[ENGINE] Empty end turn — nudging model to respond");
                empty_end_nudged = true;
                continue;
            }
            log_backend(
                "info",
                "[ENGINE] Empty end turn after nudge — conversation complete, not saving",
            );
            if !silent {
                app.emit(
                    "ai-status",
                    serde_json::json!({
                        "status": null, "conversationId": conversation_id
                    }),
                )
                .ok();
            }
            break 'main;
        }

        // Loop detection must run before saving the assistant message to avoid orphaned ToolUseBlocks.
        for tc in &api_response.tool_calls {
            if tc.name == "ask_question" && super::structured_question::normalize(&tc.input).is_some() {
                continue;
            }
            let fingerprint = format!("{}:{}", tc.name, tc.input);
            let count = tool_fingerprints.entry(fingerprint).or_insert(0);
            *count += 1;
            if *count >= 3 {
                log_backend(
                    "warn",
                    &format!(
                        "[ENGINE] Loop detected — '{}' called {} times with the same arguments",
                        tc.name, count
                    ),
                );
                loop_error = Some(format!(
                    "Loop detected: the tool '{}' was called {} consecutive times with the same arguments",
                    tc.name, count
                ));
                termination_reason = "loop_detected";
                break 'main;
            }
        }

        let model = if deterministic {
            super::delegation_routing::ROUTING_MODEL
        } else {
            agent_config.model_identifier.as_str()
        };

        // Save assistant message (includes ask_question ToolUse if present — treated as a regular tool)
        let content_json = serde_json::to_string(&content_blocks)
            .map_err(|e| format!("Failed to serialize content: {}", e))?;

        // @story foundation:UserStory_1774441958106
        // @ac foundation:AcceptanceCriterion_1798474235791
        // @ac foundation:AcceptanceCriterion_1798551930767
        let response_clock = final_response_clock(
            accepted_at,
            api_response.tool_calls.is_empty(),
            &stop_reason,
            &content_blocks,
        );
        let assistant_msg_iri = create_assistant_message(
            executor,
            conversation_id,
            &content_json,
            model,
            &stop_reason,
            usage.map(|u| (
                u.input_tokens as usize, u.output_tokens as usize,
                u.cache_creation_input_tokens as usize, u.cache_read_input_tokens as usize,
            )),
            response_clock,
        )
        .await?;

        // Fire-and-forget: log_api_call writes ~8 DB triples sequentially,
        // each emitting entity-updated → chat-message-added. Running it on the
        // critical path delays the final message save and causes the streaming
        // bubble to stay visible because the frontend sees intermediate loads
        // with the same IRI as the current last message.
        if let Some(u) = usage {
            let (executor_c, app_c) = (executor.clone(), app.clone());
            let (model_c, conv_c, msg_c) = (
                model.to_string(),
                conversation_id.to_string(),
                assistant_msg_iri.clone(),
            );
            let (inp, out, cc, cr) = (
                u.input_tokens,
                u.output_tokens,
                u.cache_creation_input_tokens,
                u.cache_read_input_tokens,
            );
            tokio::spawn(async move {
                log_api_call(
                    &executor_c,
                    &app_c,
                    &model_c,
                    inp,
                    out,
                    cc,
                    cr,
                    Some(&conv_c),
                    Some(&msg_c),
                )
                .await
                .unwrap_or_else(|e| {
                    log_backend("warn", &format!("[ENGINE] Failed to log API call: {}", e))
                });
            });
        }

        if scoped {
            super::focus::link_message(executor, conversation_id, &assistant_msg_iri, &selected_focus, false, None).await?;
        }
        // Build the assistant message in-memory and append to cache — no DB read needed.
        let assistant_msg = AIConversationMessage {
            tool_result_refs: Vec::new(),
            iri: assistant_msg_iri.clone(),
            role: "assistant".to_string(),
            content: content_blocks.clone(),
            timestamp: chrono::Utc::now().timestamp_millis(),
            token_count: usage.map(|u| u.output_tokens as usize),
            model: Some(model.to_string()),
            stop_reason: Some(stop_reason.clone()),
            input_tokens: usage.map(|u| u.input_tokens as usize),
            output_tokens: usage.map(|u| u.output_tokens as usize),
        };
        cached_tokens += assistant_msg.token_count.unwrap_or(0);
        cached_history.push(assistant_msg.clone());

        log_backend(
            "info",
            &format!("[ENGINE] Created assistant message: {}", assistant_msg_iri),
        );
        app.emit(
            "chat-message-added",
            serde_json::json!({"conversationId": conversation_id}),
        )
        .ok();

        if avatar_emotion && api_response.tool_calls.is_empty()
            && matches!(stop_reason.as_str(), "end_turn" | "stop" | "completed")
            && !content.trim().is_empty() && !cancellation.is_cancelled(conversation_id)
        {
            app.emit("chat-avatar-feedback", serde_json::json!({
                "conversationId": conversation_id, "type": "emotion", "emotion": emotion,
            })).ok();
        }

        // ask_question pauses the loop — user must answer via the UI before we continue
        if agent_config.tool_scope.chat_allows("ask_question")
            && assistant_msg.content.iter().any(super::structured_question::is_question)
        {
            log_backend(
                "info",
                "[ENGINE] ask_question — conversation paused awaiting user answer",
            );
            termination_reason = "question";
            break 'main;
        }

        let has_tool_use = !api_response.tool_calls.is_empty();

        if stop_reason == "tool_use"
            || stop_reason == "tool_calls"
            || (stop_reason == "max_tokens" && has_tool_use)
        {
            log_backend("info", "[ENGINE] Executing tools...");
            let (tool_result_msg_iri, tool_result_msg, mut new_steps) =
                execute_tools_from_message(executor, app, cancellation, conversation_id, &assistant_msg,
                    routed_delegation.map(|(_, origin)| origin.as_str())
                        .or_else(|| super::tool_execution::initiating_user_message(&cached_history)),
                    agent_config.tool_scope.chat_allows("read_property_page"), &agent_config.tool_scope).await?;

            if scoped && !tool_result_msg.content.is_empty() {
                super::focus::link_message(executor, conversation_id, &tool_result_msg_iri, &selected_focus, false, None).await?;
            }
            // Append tool result to cache so the next iteration sees it immediately.
            cached_tokens += tool_result_msg.token_count.unwrap_or(0);
            cached_history.push(tool_result_msg);

            for step in &mut new_steps {
                step.iteration = loop_count;
            }
            trace_steps.extend(new_steps);

            log_backend(
                "info",
                &format!("[ENGINE] Tool results saved: {}", tool_result_msg_iri),
            );

            if cancellation.is_cancelled(conversation_id) {
                termination_reason = "cancelled";
                break 'main;
            }

            continue;
        }

        break 'main;
    }

    // All open views receive the terminal phase, including observers of a normal send.
    // A superseded loop must not clear the replacement request's indicator.
    if !silent && (termination_reason != "cancelled" || cancellation.is_cancelled(conversation_id))
    {
        app.emit(
            "ai-status",
            serde_json::json!({ "status": null, "conversationId": conversation_id }),
        )
        .ok();
    }

    // Save trace (best-effort — never fail the conversation over a trace write error)
    let duration_ms = loop_start.elapsed().as_millis() as u64;
    if total_input_tokens > 0 || !trace_steps.is_empty() {
        trace::save_trace(
            executor,
            conversation_id,
            &trace_steps,
            termination_reason,
            loop_count,
            total_input_tokens,
            total_output_tokens,
            duration_ms,
        )
        .await
        .unwrap_or_else(|e| log_backend("warn", &format!("[ENGINE] Trace save failed: {}", e)));
    }

    if loop_error.is_none() && termination_reason == "end_turn" {
        super::compaction::schedule_compaction(
            executor.clone(),
            app.clone(),
            conversation_id.to_string(),
            super::compaction::CompactionConfig::from_agent_config(agent_config, input_target),
            last_preflight.max(cached_tokens),
        );
    }
    match loop_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn final_response_clock(
    accepted_at: Option<Instant>,
    without_tools: bool,
    stop_reason: &str,
    blocks: &[ContentBlock],
) -> Option<crate::commands::chat_storage::ResponseClock> {
    if !without_tools
        || !matches!(stop_reason, "end_turn" | "stop" | "stop_sequence")
        || !blocks.iter().any(|block| matches!(block, ContentBlock::Text { text } if !text.trim().is_empty()))
    {
        return None;
    }
    accepted_at.map(crate::commands::chat_storage::ResponseClock::Accepted)
}

fn is_task_receipt(
    message: &crate::commands::chat_storage::AIConversationMessage, focus: &super::focus::FocusState,
) -> bool {
    message.stop_reason.as_deref() == Some(crate::commands::chat_storage::TASK_RECEIPT_STOP_REASON)
        || focus.is_task_receipt(&message.iri)
}

#[cfg(test)]
mod generation_duration_tests {
    use super::*;
    use std::time::Duration;

    fn final_generation_duration(
        start: Option<Instant>, written: Instant, without_tools: bool, stop: &str, blocks: &[ContentBlock],
    ) -> Option<i64> {
        final_response_clock(start, without_tools, stop, blocks)?.at_write(written)
    }

    #[test]
    fn generation_duration_counts_from_acceptance_through_final_storage() {
        let started = Instant::now();
        let after_first_call = started + Duration::from_millis(190);
        let finished = started + Duration::from_millis(1365);
        let retry = started + Duration::from_millis(1000);
        let text = [ContentBlock::Text { text: "Resultado".into() }];
        assert_eq!(final_generation_duration(Some(started), after_first_call, true, "stop", &text), Some(190));
        assert_eq!(final_generation_duration(Some(started), after_first_call, false, "tool_use", &text), None);
        assert_eq!(final_generation_duration(Some(retry), finished, true, "end_turn", &text), Some(365));
        assert_eq!(final_generation_duration(Some(retry), after_first_call, true, "end_turn", &text), None);
        for complete_reason in ["end_turn", "stop", "stop_sequence"] {
            assert_eq!(final_generation_duration(Some(started), finished, true, complete_reason, &text), Some(1365));
        }
    }

    #[test]
    fn generation_duration_omits_partial_recovered_and_tool_rounds() {
        let started = Instant::now();
        let finished = started + Duration::from_millis(900);
        let text = [ContentBlock::Text { text: "Resultado".into() }];
        assert_eq!(final_generation_duration(None, finished, true, "end_turn", &text), None);
        assert_eq!(final_generation_duration(Some(started), finished, false, "end_turn", &text), None);
        assert_eq!(final_generation_duration(Some(started), finished, true, "end_turn", &[]), None);
        for partial_reason in ["error", "cancelled", "length", "max_tokens", "tool_calls"] {
            assert_eq!(final_generation_duration(Some(started), finished, true, partial_reason, &text), None);
        }
    }
}
