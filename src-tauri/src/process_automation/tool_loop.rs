#[cfg(test)]
use crate::ai::functions::{execute_read_only_tool, execute_tool as execute_fn};
use crate::ai::functions::{
    execute_tool_observed, is_async_tool, is_read_only_tool,
    ToolCall as FunctionToolCall,
};
use crate::ai::providers::{ContentBlock, MessageContent, ToolDefinition};
use crate::ai::{AiProvider, ChatMessage, GenerateOnce, GenerateRequest, GenerateResponse};
use crate::owl::DbExecutor;
use tauri::Emitter;

mod working_set;

type Result<T> = std::result::Result<T, String>;

pub(crate) async fn dispatch_sync_db_tool<R, W>(
    executor: &DbExecutor,
    name: &str,
    read: R,
    write: W,
) -> Result<String>
where
    R: FnOnce(&crate::owl::Connection) -> Result<String> + Send + 'static,
    W: FnOnce(&mut crate::owl::Connection) -> Result<String> + Send + 'static,
{
    if is_read_only_tool(name) {
        executor.read(read).await
    } else {
        executor.write(write).await
    }
}

const DEFAULT_MAX_TOKENS: u32 = 4096;
const DEFAULT_TEMPERATURE: f32 = 0.3;
const DEFAULT_MAX_ITERATIONS: usize = 100;

pub struct ToolLoopConfig {
    pub(crate) assignment: Option<super::task_manager::delegated_report::Assignment>,
    // @ac foundation:AcceptanceCriterion_1798601004105
    pub(crate) task_effects: Option<crate::commands::chat::task_return::evidence::Observer>,
    pub(crate) budget: crate::ai::context_budget::Budget,
    pub(crate) procedure: super::procedures::Advice,
    pub system: Option<String>,
    pub tools: Vec<ToolDefinition>,
    pub(crate) control_modeling: Option<crate::ai::functions::control_modeling::TaskControls>,
    pub max_iterations: usize,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    /// If set, the loop watches for this tool name and exits early when called.
    pub completion_tool: Option<CompletionToolConfig>,
    /// Emits confirmed AI/tool progress for long-running background work.
    pub progress_event: Option<ProgressEventConfig>,
    /// Offer one discovery hint after repeated empty searches in delegated tasks.
    pub task_search_recovery_hint: bool,
    /// A restricted child-task capability supplied only by the task executor.
    pub(crate) task_delegation: Option<crate::ai::functions::delegation::TaskDelegation>,
    /// Preserve the authoritative task instructions when replacing dynamic history.
    pub task_prompt_after_compaction: Option<String>,
    /// Enables durable idempotency for ontology write tools within one ingestion batch.
    pub idempotency_scope: Option<String>,
    /// Compact when input usage reaches this fraction of the loop budget.
    /// Set to 0.0 to disable. Defaults to 0.80.
    pub compaction_threshold: f32,
    /// Model context window size in tokens. Used for context-full detection.
    /// Defaults to 180_000 (conservative for Claude models).
    pub context_window: u32,
    /// If set, each new message is persisted to this conversation as it is generated.
    pub persist_to: Option<PersistConfig>,
    /// Maximum number of retries when the provider returns an empty response (blank
    /// stop_reason with no tool calls). Defaults to 3.
    pub empty_response_max_retries: u32,
    /// Initial backoff duration in milliseconds before the first retry of an empty
    /// response. Doubles on each retry up to `empty_response_backoff_ceiling_ms`.
    /// Defaults to 500 ms.
    pub empty_response_backoff_initial_ms: u64,
    /// Ceiling for the exponential backoff in milliseconds. Defaults to 4 000 ms.
    pub empty_response_backoff_ceiling_ms: u64,
    /// Ratio of input_tokens / context_window above which an empty response is
    /// treated as a context-full failure rather than a transient one. Defaults to 0.90.
    pub context_full_threshold: f32,
}

// @ac foundation:AcceptanceCriterion_1798510956797
fn compaction_budget(config: &ToolLoopConfig) -> u32 {
    // Already resolved at entry. Only a shared capacity pays the output reserve.
    config.context_window
}

fn compaction_ratio(input_tokens: u32, max_tokens: u32) -> Option<f32> {
    (max_tokens > 0).then(|| input_tokens as f32 / max_tokens as f32)
}

fn take_compaction_usage(
    before: &mut Option<u32>,
    after: Option<u32>,
) -> Option<(u32, Option<u32>)> {
    before.take().map(|before| (before, after))
}

pub struct PersistConfig {
    pub conv_iri: String,
    pub model_identifier: String,
}

impl Default for ToolLoopConfig {
    fn default() -> Self {
        Self {
            procedure: Default::default(),
            budget: Default::default(),
            system: None,
            tools: Vec::new(),
            control_modeling: None,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            max_tokens: DEFAULT_MAX_TOKENS,
            temperature: Some(DEFAULT_TEMPERATURE),
            completion_tool: None,
            progress_event: None,
            task_search_recovery_hint: false,
            task_delegation: None,
            task_prompt_after_compaction: None,
            idempotency_scope: None,
            compaction_threshold: 0.80,
            context_window: 180_000,
            persist_to: None,
            task_effects: None,
            assignment: None,
            empty_response_max_retries: 3,
            empty_response_backoff_initial_ms: 500,
            empty_response_backoff_ceiling_ms: 4_000,
            context_full_threshold: 0.90,
        }
    }
}

#[derive(Clone)]
pub struct ProgressEventConfig {
    pub event_name: String,
    pub session_iri: String,
    pub batch_iri: String,
    pub source_conversation_iri: Option<String>,
    pub conversation_label: Option<String>,
    pub source_iri: Option<String>,
    pub source_type: Option<String>,
    pub source_key: Option<String>,
    pub source_label: Option<String>,
}

pub struct CompletionToolConfig {
    /// Tool name that signals explicit task completion (e.g. "task_complete").
    pub tool_name: String,
    /// If set, the output_iri argument is validated to be an instance of this class.
    pub output_class: Option<String>,
}

pub struct ToolLoopOutput {
    pub(crate) report: Option<super::task_manager::TaskReport>,
    /// All messages in order: initial + every assistant/tool-result turn.
    pub messages: Vec<ChatMessage>,
    /// Text of the last assistant response.
    pub last_text: String,
    /// Set when the completion tool was called successfully.
    pub completion: Option<CompletionResult>,
}

pub struct CompletionResult {
    pub output_iri: String,
    pub output_value: String,
    pub message: String,
}

/// Pure tool execution loop — no streaming, no persistence, no side effects beyond tool calls.
/// The caller is responsible for persisting messages and emitting events.
// @story foundation:UserStory_1773804133994
// @ac foundation:AcceptanceCriterion_1780672186359
// @ac foundation:AcceptanceCriterion_1780672186393
// @ac foundation:AcceptanceCriterion_1780672186428
// @story foundation:UserStory_1773806491976
// @ac foundation:AcceptanceCriterion_1780672186537
// @ac foundation:AcceptanceCriterion_1780672186571
#[derive(Default)]
struct SearchRecoveryHint {
    consecutive_empty: usize,
    sent: bool,
}

impl SearchRecoveryHint {
    fn observe(&mut self, name: &str, success: bool, result: Option<&serde_json::Value>) -> bool {
        let empty = name == "search"
            && success
            && result.and_then(|r| r.get("entities")).and_then(|v| v.as_array()).is_some_and(|v| v.is_empty());
        self.consecutive_empty = if empty { self.consecutive_empty.saturating_add(1) } else { 0 };
        if !self.sent && self.consecutive_empty >= 2 {
            self.sent = true;
            return true;
        }
        false
    }
}

// @story foundation:UserStory_1780416429218
// @ac foundation:AcceptanceCriterion_1780782291878
// @ac foundation:AcceptanceCriterion_1780782291910
// @ac foundation:AcceptanceCriterion_1780782291942
// @ac foundation:AcceptanceCriterion_1780782291974
// @ac foundation:AcceptanceCriterion_1780782292004
pub async fn run_tool_loop(
    executor: &DbExecutor,
    app: Option<&tauri::AppHandle>,
    provider: &AiProvider,
    initial_messages: Vec<ChatMessage>,
    config: ToolLoopConfig,
) -> Result<ToolLoopOutput> {
    run_with_generator(executor, app, provider, provider, initial_messages, config).await
}

pub(crate) async fn run_with_generator(
    executor: &DbExecutor,
    app: Option<&tauri::AppHandle>,
    provider: &AiProvider,
    generator: &impl GenerateOnce,
    initial_messages: Vec<ChatMessage>,
    mut config: ToolLoopConfig,
) -> Result<ToolLoopOutput> {
    let (mut budget, reserve) = config.budget.for_provider(provider, config.max_tokens)?;
    budget.preference = budget.preference.or(Some(config.context_window as usize));
    config.max_tokens = reserve;
    config.context_window = budget.input(reserve)?.0.min(u32::MAX as usize) as u32;
    let _replay_scope = crate::ai::openai_responses::enter_generation(provider);
    let mut messages = initial_messages;
    let mut generation = crate::ai::context_budget::Generation::default();
    let mut last_text = String::new();
    let mut report = None;
    let mut reminded = false;
    let mut completion: Option<CompletionResult> = None;
    let mut pending_compaction_before = None;
    let mut search_hint = SearchRecoveryHint::default();
    // @ac foundation:AcceptanceCriterion_1798643381157
    // Review a proposed rejection once, before any write. Never replay a tool,
    // split a report/status batch, or spend the last available turn on review.
    let mut reviewed = false;
    let mut review_available = config.assignment.is_none() && config.task_effects.is_some()
        && config.tools.iter().any(|t| is_read_only_tool(&t.name) && t.name != "unzip_file");

    let conv_label = config
        .persist_to
        .as_ref()
        .map(|p| p.conv_iri.as_str())
        .unwrap_or("-");
    crate::commands::log_backend(
        "info",
        &format!(
            "[tool_loop] start conv={} max_iter={}",
            conv_label, config.max_iterations
        ),
    );

    // @story foundation:UserStory_1798067532359
    // @ac foundation:AcceptanceCriterion_1798544685644
    'outer: for iteration in 0..config.max_iterations {
        if let Some(assignment) = &config.assignment {
            assignment.ensure_active(executor).await?;
        }
        super::task_activity::advance(app, conv_label, "thinking", None);
        emit_progress(
            executor,
            app,
            config.progress_event.as_ref(),
            "awaiting_model",
            None,
        )
        .await?;
        let mut request = GenerateRequest {
            messages: messages.clone(),
            max_tokens: Some(config.max_tokens),
            temperature: config.temperature,
            system: config.system.clone(),
            blackboard_context: None,
            tools: Some(config.tools.clone()),
            supports_web_tools: false,
            thinking: None,
            tool_choice: None,
        };

        crate::commands::log_backend(
            "debug",
            &format!(
                "[tool_loop] iter={} calling provider (msgs={})",
                iteration,
                messages.len()
            ),
        );
        // One snapshot across iterations. Discard optional hints before the
        // normal compaction watermark, without ever compacting for an example.
        let watermark = if config.compaction_threshold > 0.0 {
            ((compaction_budget(&config) as f32 * config.compaction_threshold) as usize)
                .saturating_add(config.max_tokens as usize)
        } else { config.context_window as usize };
        let source = crate::ai::context_budget::Source::capture(&messages, &[]);
        let locked = generation.resume(provider, &source, &mut request);
        if let Some(assignment) = &mut config.assignment {
            working_set::prepare(assignment, &mut request.messages, &config.tools, locked);
        }
        if locked == 0 {
            config.procedure.apply(&mut request, watermark);
        }
        generation.admit(provider, &mut request, budget, false, source, messages.len(), None)?;
        if let Some(assignment) = &mut config.assignment {
            working_set::observe_admitted(assignment, &request.messages);
        }
        let response = call_with_empty_retry(generator, request, iteration, &config).await?;
        if let Some((before, after)) = take_compaction_usage(
            &mut pending_compaction_before,
            response.usage.as_ref().map(|usage| usage.input_tokens),
        ) {
            crate::commands::log_backend(
                "info",
                &format!(
                    "[TASK COMPACTION] input_tokens_before={before} input_tokens_after={after:?}"
                ),
            );
        }
        crate::commands::log_backend(
            "debug",
            &format!(
                "[tool_loop] iter={} provider responded stop_reason={} input_tokens={}",
                iteration,
                response.stop_reason.as_deref().unwrap_or("none"),
                response.usage.as_ref().map(|u| u.input_tokens).unwrap_or(0)
            ),
        );

        if config.compaction_threshold > 0.0 {
            let input_tokens = response.usage.as_ref().map(|u| u.input_tokens).unwrap_or(0);
            let input_budget = compaction_budget(&config);
            let ratio = compaction_ratio(input_tokens, input_budget).unwrap_or(0.0);
            if ratio >= config.compaction_threshold && messages.len() > 2 {
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[TASK COMPACTION] input_tokens={} budget={} ratio={:.2} — compacting {} messages",
                        input_tokens, input_budget,
                        ratio,
                        messages.len()
                    ),
                );
                if let Some(compacted) = compact_messages(
                    provider,
                    &messages,
                    config.max_tokens,
                    config.task_prompt_after_compaction.as_deref(),
                    budget,
                )
                .await
                {
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[TASK COMPACTION] input_tokens_before={} input_tokens_after=unknown (awaiting next request)",
                            input_tokens
                        ),
                    );
                    pending_compaction_before = Some(input_tokens);
                    generation.reset(provider, "compaction");
                    messages = compacted;
                }
            }
        }

        let stop_reason = response.stop_reason.clone().unwrap_or_default();
        last_text = response.content.clone();

        let mut assistant_blocks: Vec<ContentBlock> = Vec::new();
        if !response.content.is_empty() {
            assistant_blocks.push(ContentBlock::Text {
                text: response.content.clone(),
            });
        }
        for tc in &response.tool_calls {
            assistant_blocks.push(ContentBlock::ToolUse {
                id: tc.id.clone(),
                name: tc.name.clone(),
                input: tc.input.clone(),
            });
        }
        let assistant_msg = ChatMessage {
            tool_result_refs: Vec::new(),
            is_context_summary: false,
            is_context_continuation: false,
            role: "assistant".to_string(),
            content: MessageContent::ContentBlocks(assistant_blocks),
        };
        if let Some(ref p) = config.persist_to {
            if persist_message(
                executor,
                &p.conv_iri,
                &assistant_msg,
                Some(&p.model_identifier),
            ).await.is_err() && config.assignment.is_some() {
                return Err("Could not record the delegated action before dispatch.".into());
            }
        }
        messages.push(assistant_msg);

        let wants_tools = stop_reason == "tool_use" || stop_reason == "tool_calls";

        // A blank or unrecognised stop_reason is an anomalous provider response.
        // If the model accumulated tool calls regardless (inferred by providers.rs),
        // continue executing them. Otherwise surface the anomaly as an error so the
        // task_manager records a real failure instead of masking it as "Completed.".
        // Empty responses (blank stop_reason + no tool_calls) are handled inside
        // call_with_empty_retry before reaching this point; if we arrive here with
        // a blank stop_reason it means tool calls were present (inferred path).
        if !wants_tools {
            // A text-only answer is not a receipt. A single reminder keeps the
            // specialist and the original tool history together. No replay.
            if config.assignment.is_some() && !reminded && response.tool_calls.is_empty()
                && matches!(stop_reason.as_str(), "stop" | "completed" | "end_turn" | "stop_sequence")
                && iteration + 1 < config.max_iterations
            {
                reminded = true;
                let mut reminder = ChatMessage::text("user", super::task_manager::delegated_report::INSTRUCTIONS);
                reminder.is_context_continuation = true;
                messages.push(reminder);
                continue;
            }
            if stop_reason.is_empty() && !response.tool_calls.is_empty() {
                crate::commands::log_backend("warn", &format!(
                    "[tool_loop] iter={} blank stop_reason but {} tool call(s) present — continuing",
                    iteration, response.tool_calls.len()
                ));
            } else {
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[tool_loop] iter={} stop_reason={} — loop ended",
                        iteration, stop_reason
                    ),
                );
                break;
            }
        }

        let mut collect_report = false;
        let mut result_blocks: Vec<ContentBlock> = Vec::new();

        let submission = config.assignment.as_mut()
            .filter(|a| a.report_batch(&response.tool_calls))
            .map(|a| a.submit(&response.tool_calls, &config.tools, config.control_modeling.is_some(),
                iteration + 1 < config.max_iterations));
        if let Some(Ok(_)) = &submission {
            super::task_activity::advance(app, conv_label, "report", None);
        }
        for tc in &response.tool_calls {
            // The provider can return a tool that was not advertised. Reject it
            // before completion handling or any tool dispatch.
            if !config.tools.iter().any(|tool| tool.name == tc.name) {
                result_blocks.push(ContentBlock::ToolResult {
                    tool_use_id: tc.id.clone(),
                    content: serde_json::Value::String("Tool is not available in this scope.".into()),
                    is_error: Some(true),
                });
                continue;
            }
            if let Some(outcome) = &submission {
                result_blocks.push(ContentBlock::ToolResult {
                    tool_use_id: tc.id.clone(),
                    content: serde_json::Value::String(match outcome {
                        Ok(_) => "Report received for final verification.".into(),
                        Err(feedback) => feedback.clone(),
                    }),
                    is_error: Some(outcome.is_err()),
                });
                continue;
            }
            if let Some(ref ct) = config.completion_tool {
                if tc.name == ct.tool_name {
                    let output_iri = tc
                        .input
                        .get("output_iri")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let output_value = completion_output_value(&tc.input);
                    let msg = tc
                        .input
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();

                    if let Some(ref expected_class) = ct.output_class {
                        if let Some(error) =
                            validate_output_iri(executor, &output_iri, expected_class).await
                        {
                            result_blocks.push(ContentBlock::ToolResult {
                                tool_use_id: tc.id.clone(),
                                content: serde_json::Value::String(error),
                                is_error: Some(true),
                            });
                            break;
                        }
                    }

                    result_blocks.push(ContentBlock::ToolResult {
                        tool_use_id: tc.id.clone(),
                        content: serde_json::Value::String(
                            "Task completion acknowledged.".to_string(),
                        ),
                        is_error: Some(false),
                    });
                    messages.push(ChatMessage {
                        tool_result_refs: Vec::new(),
                        is_context_summary: false,
                        is_context_continuation: false,
                        role: "user".to_string(),
                        content: MessageContent::ContentBlocks(result_blocks),
                    });
                    completion = Some(CompletionResult {
                        output_iri,
                        output_value,
                        message: msg,
                    });
                    break 'outer;
                }
            }

            crate::commands::log_backend(
                "debug",
                &format!("[tool_loop] iter={} tool={}", iteration, tc.name),
            );
            // A bare result normally implies success. After a provisional refusal,
            // route ambiguous reports to the existing typed, read-only finalizer.
            if reviewed && config.task_effects.as_ref().is_some_and(|o| o.defer_result(&tc.name, &tc.input)) {
                collect_report = response.tool_calls.len() == 1;
                result_blocks.push(ContentBlock::ToolResult {
                    tool_use_id: tc.id.clone(),
                    content: serde_json::Value::String(
                        "No report saved. No operation in this batch ran. The executor collects the final outcome separately.".into(),
                    ),
                    is_error: Some(true),
                });
                continue;
            }
            if review_available && (!is_read_only_tool(&tc.name) || tc.name == "unzip_file") {
                review_available = false;
                if response.tool_calls.len() == 1
                    && iteration + 1 < config.max_iterations
                    && config.task_effects.as_ref().is_some_and(|o| o.needs_review(&tc.name, &tc.input))
                {
                    reviewed = true;
                    result_blocks.push(ContentBlock::ToolResult {
                        tool_use_id: tc.id.clone(),
                        content: serde_json::Value::String(
                            crate::ai::functions::specialist_review::review(
                                &config.tools, config.control_modeling.is_some(),
                            ),
                        ),
                        is_error: Some(true),
                    });
                    continue;
                }
            }
            let call = FunctionToolCall {
                name: tc.name.clone(),
                arguments: tc.input.clone(),
            };
            super::task_activity::advance(
                app, conv_label, "tool", Some((&tc.name, tc.input.get("reason").and_then(|s| s.as_str()))),
            );
            let tool_name = call.name.clone();
            let tool_arguments = call.arguments.clone();
            emit_progress(
                executor,
                app,
                config.progress_event.as_ref(),
                "executing_tool",
                None,
            )
            .await?;
            let tc_id = tc.id.clone();
            if let Some(assignment) = &config.assignment {
                if !is_read_only_tool(&tc.name) || tc.name == "unzip_file" {
                    assignment.ensure_active(executor).await?;
                }
            }
            if let Some(observer) = &config.task_effects {
                observer.start(&tc.name, &tc.input);
            }
            let mut rolled_back = false;
            let result_json = if call.name == super::task_delegation::TOOL_NAME {
                let delegation = config.task_delegation.as_ref().ok_or(
                    "Specialist delegation is unavailable in this task."
                )?;
                let result = super::task_delegation::execute(delegation, executor, app, &call.arguments).await;
                serde_json::to_string(&result).map_err(|error| error.to_string())?
            } else if is_async_tool(&call.name) {
                let idempotency_scope = config.idempotency_scope.as_deref();
                let r = Box::pin(crate::ai::functions::execute_async_tool_with_idempotency(
                    &call,
                    app,
                    idempotency_scope,
                ))
                .await;
                serde_json::to_string(&r).unwrap_or_else(|e| format!("\"{}\"", e))
            } else {
                let idempotency_context = config
                    .idempotency_scope
                    .as_deref()
                    .filter(|_| crate::ai::functions::is_ontology_write_tool(&call.name))
                    .map(|batch_iri| {
                        crate::ai::functions::batch::ingestion_action_context(
                            batch_iri,
                            &call.name,
                            &call.arguments,
                        )
                    });
                let control_modeling = config.control_modeling.clone();
                let app_handle = app.cloned();
                let read_call = call.clone();
                let can_describe = config.tools.iter().any(|tool| tool.name == "describe_individual");
                // Keep the transaction proof outside the model and MCP tool wire.
                let (proof, mut received) = tokio::sync::oneshot::channel();
                let run = config.assignment.as_ref().map(|a| (a.task.clone(), a.start_tx, a.assignee.clone()));
                let dispatched = dispatch_sync_db_tool(
                    executor,
                    &tool_name,
                    move |conn| {
                        let result = crate::ai::functions::execute_agent_read(conn, &read_call, can_describe);
                        serde_json::to_string(&result).map_err(|e| e.to_string())
                    },
                    move |conn| {
                        if let Some((task, start, agent)) = run {
                            super::task_manager::delegated_report::authorized(conn, &task, start, &agent, &call.name, control_modeling.is_some())?;
                        }
                        let mut rollback = false;
                        let mut execute = || match &control_modeling {
                            Some(scope) if scope.handles(&call.name) => {
                                scope.execute_observed(conn, &call, app_handle.as_ref(), &mut rollback)
                            }
                            _ => execute_tool_observed(conn, &call, app_handle.as_ref(), None, &mut rollback),
                        };
                        let r = match idempotency_context {
                            Some(context) => {
                                crate::ai::functions::batch::with_ingestion_idempotency(
                                    context, execute,
                                )
                            }
                            None => execute(),
                        };
                        let encoded = serde_json::to_string(&r).map_err(|e| e.to_string())?;
                        let _ = proof.send(rollback);
                        Ok(encoded)
                    },
                ).await;
                rolled_back = dispatched.is_ok() && received.try_recv().unwrap_or(false);
                dispatched.unwrap_or_else(|e| format!("\"{}\"", e))
            };

            let tool_result: crate::ai::functions::ToolResult = serde_json::from_str(&result_json)
                .unwrap_or_else(|_| {
                    rolled_back = false;
                    crate::ai::functions::ToolResult {
                        success: false,
                        result: None,
                        error: Some(result_json.clone()),
                        concept: None,
                    }
                });
            if let Some(observer) = &config.task_effects {
                observer.finish_observed(&tc.name, &tc.input, &tool_result, rolled_back);
            }
            if let Some(assignment) = &mut config.assignment {
                assignment.observe(&tc.name, &tc.input, &tool_result);
            }
            emit_progress(
                executor,
                app,
                config.progress_event.as_ref(),
                "tool_result_received",
                tool_result.error.as_deref(),
            )
            .await?;

            if !tool_result.success {
                super::task_activity::advance(app, conv_label, "stepError", None);
            }
            let hint = config.task_search_recovery_hint
                && search_hint.observe(&tool_name, tool_result.success, tool_result.result.as_ref());
            let mut content = format_tool_result_content(
                provider,
                &tool_name,
                &tool_arguments,
                tool_result.success,
                tool_result.result,
                tool_result.error,
            );

            if hint {
                if let Some(text) = content.as_str() {
                    content = serde_json::Value::String(format!(
                        "{text}\nDiscovery hint: Empty searches do not prove absence. Check a known IRI, schema or relationship with the available read tools. Correct the class, terms or filters and test a different authorized approach. Do not repeat the same search."
                    ));
                }
            }
            result_blocks.push(ContentBlock::ToolResult {
                tool_use_id: tc_id,
                content,
                is_error: Some(!tool_result.success),
            });
        }

        if completion.is_none() {
            let mut tool_result_msg = ChatMessage {
                tool_result_refs: Vec::new(),
                is_context_summary: false,
                is_context_continuation: false,
                role: "user".to_string(),
                content: MessageContent::ContentBlocks(result_blocks),
            };
            if let Some(ref p) = config.persist_to {
                let saved = compact_multimodal_tool_results(&tool_result_msg.content);
                let blocks = super::agent_task::to_storage_blocks(&saved);
                let (_, refs) = crate::commands::chat_storage::create_message_with_result_refs(
                    executor, &p.conv_iri, "user", blocks,
                ).await?;
                tool_result_msg.tool_result_refs = refs;
            }
            messages.push(tool_result_msg);
            if let Some(Ok(accepted)) = submission {
                report = Some(accepted);
                break;
            }
            if collect_report {
                break;
            }
        }
    }

    Ok(ToolLoopOutput {
        report,
        messages,
        last_text,
        completion,
    })
}

fn completion_output_value(input: &serde_json::Value) -> String {
    input
        .get("output_value")
        .map(|value| match value {
            serde_json::Value::String(text) => text.clone(),
            structured => serde_json::to_string(structured).unwrap_or_default(),
        })
        .unwrap_or_default()
}

fn format_tool_result_content(
    provider: &AiProvider,
    tool_name: &str,
    arguments: &serde_json::Value,
    success: bool,
    result: Option<serde_json::Value>,
    error: Option<String>,
) -> serde_json::Value {
    if !success {
        return serde_json::Value::String(error.unwrap_or_default());
    }

    let Some(result) = result else {
        return serde_json::Value::String(String::new());
    };

    if !matches!(provider, AiProvider::OpenAIResponses(_)) || tool_name != "read_binary_file" {
        return serde_json::Value::String(
            serde_json::to_string(&result).unwrap_or_else(|_| result.to_string()),
        );
    }

    let Some(media_type) = result.get("media_type").and_then(serde_json::Value::as_str) else {
        return serde_json::Value::String(result.to_string());
    };
    let Some(data) = result.get("data").and_then(serde_json::Value::as_str) else {
        return serde_json::Value::String(result.to_string());
    };
    let file_iri = arguments
        .get("file_iri")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("attachment");
    let filename = file_iri
        .rsplit(['/', '#', ':'])
        .next()
        .unwrap_or("attachment");
    let filename = if filename.contains('.') {
        filename.to_string()
    } else if media_type == "application/pdf" {
        format!("{filename}.pdf")
    } else {
        filename.to_string()
    };
    let source = format!("data:{media_type};base64,{data}");

    if media_type.starts_with("image/") {
        serde_json::json!([
            {"type":"input_text", "text":format!("Ontology attachment: {file_iri} ({media_type}).")},
            {"type":"input_image", "image_url":source, "detail":"auto"}
        ])
    } else if media_type == "application/pdf" {
        serde_json::json!([
            {"type":"input_text", "text":format!("Ontology attachment: {file_iri} ({media_type}).")},
            {"type":"input_file", "filename":filename, "file_data":source, "detail":"auto"}
        ])
    } else {
        serde_json::Value::String(format!(
            "Attachment {file_iri} has unsupported direct-inspection media type {media_type}; do not treat its encoded bytes as text. Use a content-extraction tool for this media type or report it as unavailable."
        ))
    }
}

async fn emit_progress(
    executor: &DbExecutor,
    app: Option<&tauri::AppHandle>,
    config: Option<&ProgressEventConfig>,
    stage: &str,
    error: Option<&str>,
) -> Result<()> {
    let (Some(app), Some(config)) = (app, config) else {
        return Ok(());
    };
    let session = config.session_iri.clone();
    let batch = config.batch_iri.clone();
    let stage_value = stage.to_string();
    let error = error.map(|value| value.chars().take(1000).collect::<String>());
    let stage_detail = match stage {
        "awaiting_model" => "A IA está analisando o conteúdo recebido".to_string(),
        "executing_tool" => "Registrando informações na ontologia".to_string(),
        "tool_result_received" if error.is_some() => format!(
            "Uma ação na ontologia retornou um erro: {}",
            error.as_deref().unwrap_or_default()
        ),
        "tool_result_received" => "Uma ação na ontologia foi concluída".to_string(),
        _ => stage.to_string(),
    };
    let session_iri = config.session_iri.clone();
    let batch_iri = config.batch_iri.clone();
    let progress = executor
        .read(move |conn| {
            let Some(session) = crate::owl::Individual::get(conn, &session_iri)
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            let literal = |predicate: &str| {
                session
                    .properties
                    .iter()
                    .find(|(property, _)| property == predicate)
                    .and_then(|(_, value)| value.as_literal())
            };
            let cursor =
                literal("foundation:ingestionCursor").and_then(|value| value.parse::<i64>().ok());
            let total = literal("foundation:ingestionNextSequence")
                .and_then(|value| value.parse::<i64>().ok())
                .map(|next| next.saturating_sub(1));
            let batch =
                crate::owl::Individual::get(conn, &batch_iri).map_err(|error| error.to_string())?;
            let upper_bound = batch.and_then(|individual| {
                individual
                    .properties
                    .iter()
                    .find(|(property, _)| property == "foundation:ingestionBatchUpperBound")
                    .and_then(|(_, value)| value.as_literal())
                    .and_then(|value| value.parse::<i64>().ok())
            });
            Ok(cursor
                .zip(total)
                .map(|(cursor, total)| (cursor, total, upper_bound)))
        })
        .await?;
    let detail = match progress {
        Some((cursor, total, Some(upper_bound))) if total > 0 => format!(
            "{stage_detail}. {cursor} de {total} itens confirmados nesta origem; lote atual: {}–{upper_bound}.",
            cursor.saturating_add(1)
        ),
        Some((cursor, total, _)) if total > 0 => format!(
            "{stage_detail}. {cursor} de {total} itens confirmados nesta origem."
        ),
        _ => stage_detail,
    };
    let stored_stage = stage_value.clone();
    let stored_detail = detail.clone();
    let updated_at = chrono::Utc::now().to_rfc3339();
    let updated_at_for_write = updated_at.clone();
    executor
        .write(move |conn| {
            let timestamp = crate::owl::Object::Literal {
                value: updated_at_for_write,
                datatype: Some("xsd:dateTime".into()),
                language: None,
            };
            for (iri, stage_predicate, detail_predicate, updated_predicate) in [
                (
                    session.as_str(),
                    "foundation:ingestionProgressStage",
                    "foundation:ingestionProgressDetail",
                    "foundation:ingestionProgressUpdatedAt",
                ),
                (
                    batch.as_str(),
                    "foundation:ingestionBatchProgressStage",
                    "foundation:ingestionBatchProgressDetail",
                    "foundation:ingestionBatchProgressUpdatedAt",
                ),
            ] {
                crate::owl::Individual::new(iri)
                    .add_property(
                        conn,
                        stage_predicate,
                        vec![crate::owl::Object::Literal {
                            value: stored_stage.clone(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "ingestion_progress",
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(iri)
                    .add_property(
                        conn,
                        detail_predicate,
                        vec![crate::owl::Object::Literal {
                            value: stored_detail.clone(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "ingestion_progress",
                    )
                    .map_err(|error| error.to_string())?;
                crate::owl::Individual::new(iri)
                    .add_property(
                        conn,
                        updated_predicate,
                        vec![timestamp.clone()],
                        "ingestion_progress",
                    )
                    .map_err(|error| error.to_string())?;
            }
            Ok(String::new())
        })
        .await?;
    let _ = app.emit(
        &config.event_name,
        serde_json::json!({
            "sessionIri": config.session_iri,
            "batchIri": config.batch_iri,
            "sourceConversationIri": config.source_conversation_iri,
            "conversationLabel": config.conversation_label,
            "sourceIri": config.source_iri,
            "sourceType": config.source_type,
            "sourceKey": config.source_key,
            "sourceLabel": config.source_label,
            "stage": stage,
            "status": "running",
            "detail": detail,
            "updatedAt": updated_at,
            "attempt": serde_json::Value::Null,
            "error": error,
        }),
    );
    Ok(())
}

async fn persist_message(
    executor: &DbExecutor,
    conv_iri: &str,
    msg: &ChatMessage,
    model: Option<&str>,
) -> Result<()> {
    let persisted_content = compact_multimodal_tool_results(&msg.content);
    let blocks = super::agent_task::to_storage_blocks(&persisted_content);
    if let Err(e) = crate::commands::chat_storage::create_message(
        executor, conv_iri, &msg.role, blocks, model, None, None,
    )
    .await
    {
        crate::commands::log_backend(
            "warn",
            &format!("[tool_loop] persist_message failed for {}: {}", conv_iri, e),
        );
        return Err(e);
    }
    Ok(())
}

pub(crate) fn compact_multimodal_tool_results(content: &MessageContent) -> MessageContent {
    let MessageContent::ContentBlocks(blocks) = content else {
        return content.clone();
    };
    MessageContent::ContentBlocks(
        blocks
            .iter()
            .map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } if compact_tool_result_content(content).is_some() => ContentBlock::ToolResult {
                    tool_use_id: tool_use_id.clone(),
                    content: serde_json::Value::String(
                        compact_tool_result_content(content).unwrap_or_default(),
                    ),
                    is_error: *is_error,
                },
                other => other.clone(),
            })
            .collect(),
    )
}

fn compact_tool_result_content(content: &serde_json::Value) -> Option<String> {
    let parsed;
    let content = if let Some(raw) = content.as_str() {
        parsed = serde_json::from_str::<serde_json::Value>(raw).ok()?;
        &parsed
    } else {
        content
    };
    if let Some(object) = content.as_object() {
        let media_type = object.get("media_type")?.as_str()?;
        object.get("data")?.as_str()?;
        return Some(format!(
            "Attachment content ({media_type}) was made available for inspection; encoded bytes omitted from stored history. The original file remains in the ontology."
        ));
    }
    let parts = content.as_array()?;
    let descriptions = parts
        .iter()
        .filter_map(|part| match part["type"].as_str() {
            Some("input_text") => part["text"].as_str().map(str::to_string),
            Some("input_image") => Some("Image content was sent to the model for inspection; encoded bytes omitted from stored history.".to_string()),
            Some("input_file") => {
                let filename = part["filename"].as_str().unwrap_or("attachment");
                Some(format!("File {filename} was sent to the model for inspection; encoded bytes omitted from stored history."))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    (!descriptions.is_empty()).then(|| descriptions.join(" "))
}

// @ac foundation:AcceptanceCriterion_1798665136865
fn compaction_history(messages: &[ChatMessage]) -> Option<crate::ai::summary::History> {
    let mut history = crate::ai::summary::History::default();
    let mut pending = std::collections::BTreeMap::new();
    let mut calls = Vec::new();
    let mut group = String::new();
    for (index, m) in messages.iter().enumerate() {
        let mut parts = Vec::new();
        match &m.content {
            MessageContent::Text(t) => parts.push(t.clone()),
            MessageContent::ContentBlocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::Text { text } => parts.push(text.clone()),
                        ContentBlock::ToolUse { id, name, input } => {
                            if pending.insert(id, name.as_str()).is_some() {
                                return None;
                            }
                            calls.push(id.as_str());
                            parts.push(format!("Call {id} {name} {input}"));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => {
                            let tool = pending.remove(tool_use_id)?;
                            let reference = m
                                .tool_result_refs
                                .iter()
                                .find(|(id, _)| id == tool_use_id)
                                .map(|(_, iri)| iri.as_str())
                                .unwrap_or("not persisted");
                            let data = summary_result(content, tool);
                            parts.push(format!("Result {tool_use_id} error={is_error:?} original={reference}\n{data}"));
                        }
                        ContentBlock::Image { source } => {
                            parts.push(format!("Image {} at message {index}", source.media_type))
                        }
                        ContentBlock::Document { source } => {
                            parts.push(format!("Document {} at message {index}", source.media_type))
                        }
                        ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {}
                    }
                }
            }
        }
        if !parts.is_empty() {
            group.push_str(&format!("[{}] {}\n", m.role, parts.join("\n")));
        }
        if pending.is_empty() && !group.is_empty() {
            history.push(
                format!("message {index} calls {}", calls.join(",")),
                std::mem::take(&mut group),
            );
            calls.clear();
        }
    }
    pending.is_empty().then_some(history)
}

// Encode native attachments by reference. Preserve non-media objects, including
// unknown fields and text blocks in a mixed result.
fn summary_result(content: &serde_json::Value, tool: &str) -> String {
    use serde_json::Value;
    let original = || content.as_str().map(str::to_owned).unwrap_or_else(|| content.to_string());
    if !matches!(tool, "read_binary_file" | "read_pdf_page") {
        return original();
    }
    let mut parts = match content.as_str() {
        Some(text) => match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => return original(),
        },
        None => content.clone(),
    };
    let mut changed = false;
    let items = match &mut parts {
        Value::Array(items) => items.as_mut_slice(),
        part => std::slice::from_mut(part),
    };
    for item in items {
        let field = match item["type"].as_str() {
            Some("input_file" | "input_image") => {
                let key = if item["type"] == "input_file" { "file_data" } else { "image_url" };
                if !item[key].as_str().is_some_and(|v| v.starts_with("data:") && v.contains(";base64,")) {
                    continue;
                }
                &mut item[key]
            }
            Some("image" | "document") if item["source"]["type"] == "base64"
                && item["source"]["data"].is_string() => &mut item["source"]["data"],
            _ if item["media_type"].as_str().is_some_and(|m| m == "application/pdf" || m.starts_with("image/"))
                && item["data"].is_string() => &mut item["data"],
            _ => continue,
        };
        *field = Value::String("[binary in original file]".into());
        changed = true;
    }
    if changed { parts.to_string() } else { original() }
}

fn compacted_progress(summary: &str, task_prompt: Option<&str>) -> String {
    let mut progress = format!("[Resumo do progresso anterior]\n{summary}");
    if let Some(task_prompt) = task_prompt {
        progress.push_str("\n\n[Instruções originais da tarefa]\n");
        progress.push_str(task_prompt);
    }
    progress
}

/// Summarise the message history into a single user message so the loop can continue
/// without hitting the context limit. Returns None if the compaction call itself fails,
/// leaving the original messages intact so the loop can still attempt one more iteration.
async fn compact_messages(
    provider: &AiProvider,
    messages: &[ChatMessage],
    max_tokens: u32,
    task_prompt: Option<&str>,
    budget: crate::ai::context_budget::Budget,
) -> Option<Vec<ChatMessage>> {
    let history = compaction_history(messages)?;
    let summary = history.summarize(provider, budget, (max_tokens / 4).clamp(512, 2048)).await.ok()?;

    Some(vec![ChatMessage {
        tool_result_refs: Vec::new(),
        is_context_summary: false,
        is_context_continuation: false,
        role: "user".to_string(),
        content: MessageContent::Text(compacted_progress(&summary, task_prompt)),
    }])
}

/// Issue one `provider.generate` call for the given `request`, retrying transparently
/// when the provider returns a blank stop_reason with no tool calls (transient empty
/// response). Uses exponential backoff seeded by `config.empty_response_backoff_initial_ms`,
/// doubling up to `config.empty_response_backoff_ceiling_ms`, for up to
/// `config.empty_response_max_retries` additional attempts.
///
/// Returns `Err` immediately (without spending retries) when the response is empty
/// AND `input_tokens >= context_window * context_full_threshold` — the model is out
/// of space, not merely glitching.
async fn call_with_empty_retry(
    provider: &impl GenerateOnce,
    request: GenerateRequest,
    iteration: usize,
    config: &ToolLoopConfig,
) -> Result<GenerateResponse> {
    let mut backoff_ms = config.empty_response_backoff_initial_ms;

    let mut attempt: u32 = 0;
    loop {
        let resp = provider.generate_once(request.clone()).await.map_err(|e| {
            crate::commands::log_backend(
                "error",
                &format!("[tool_loop] iter={} provider error: {}", iteration, e),
            );
            format!("tool loop: {}", e)
        })?;

        let is_empty_response =
            resp.stop_reason.as_deref().unwrap_or("").is_empty() && resp.tool_calls.is_empty();

        if !is_empty_response {
            return Ok(resp);
        }

        let input_tokens = resp.usage.as_ref().map(|u| u.input_tokens).unwrap_or(0);
        let context_full = input_tokens > 0
            && (input_tokens as f32 / config.context_window as f32)
                >= config.context_full_threshold;

        if context_full {
            crate::commands::log_backend(
                "error",
                &format!(
                    "[tool_loop] iter={} empty response with context near full \
                 (input_tokens={} >= {:.0}% of context_window={}) — failing immediately",
                    iteration,
                    input_tokens,
                    config.context_full_threshold * 100.0,
                    config.context_window,
                ),
            );
            return Err(format!(
                "O provedor retornou resposta vazia na iteração {} porque o contexto está quase \
                 cheio (input_tokens={}, limiar={:.0}% de {}). Reduza o histórico ou aumente o \
                 context_window.",
                iteration,
                input_tokens,
                config.context_full_threshold * 100.0,
                config.context_window,
            ));
        }

        attempt += 1;
        if attempt > config.empty_response_max_retries {
            crate::commands::log_backend(
                "error",
                &format!(
                    "[tool_loop] iter={} provider retornou respostas vazias repetidamente \
                 ({} tentativas) — abortando item",
                    iteration, attempt,
                ),
            );
            return Err(format!(
                "O provedor retornou respostas vazias repetidamente na iteração {} \
                 ({} tentativas no total). Isso indica problema transitório persistente \
                 do lado do provedor. O item não foi concluído.",
                iteration, attempt,
            ));
        }

        crate::commands::log_backend("warn", &format!(
            "[tool_loop] iter={} resposta vazia (tentativa {} de {}) — aguardando {}ms antes de retentar",
            iteration, attempt, config.empty_response_max_retries, backoff_ms,
        ));
        tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
        backoff_ms = (backoff_ms * 2).min(config.empty_response_backoff_ceiling_ms);
    }
}

async fn validate_output_iri(
    executor: &DbExecutor,
    iri: &str,
    expected_class: &str,
) -> Option<String> {
    if iri.is_empty() || !iri.contains(':') || iri.contains(' ') {
        return Some(format!(
            "output_iri '{}' is not a valid IRI. Create the {} individual first, then call the completion tool with its IRI.",
            iri, expected_class
        ));
    }
    let iri = iri.to_string();
    let class = expected_class.to_string();
    executor
        .read(move |conn| match crate::owl::Individual::get(conn, &iri) {
            Ok(Some(ind)) => {
                if ind.types.iter().any(|t| t.iri == class) {
                    Ok(None)
                } else {
                    let actual: Vec<String> = ind.types.iter().map(|t| t.iri.clone()).collect();
                    Ok(Some(format!(
                        "IRI '{}' is of type {:?}, not {}. Create a {} individual and retry.",
                        iri, actual, class, class
                    )))
                }
            }
            Ok(None) => Ok(Some(format!(
                "IRI '{}' does not exist. Create the {} individual first.",
                iri, class
            ))),
            Err(e) => Ok(Some(format!("Failed to validate '{}': {}", iri, e))),
        })
        .await
        .unwrap_or(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::providers::UsageInfo;
    use crate::ai::{GenerateOnce, GenerateRequest, GenerateResponse};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn search_recovery_hint_is_bounded_and_resets_on_other_calls() {
        let empty = serde_json::json!({"entities": []});
        let found = serde_json::json!({"entities": ["test"]});
        let mut hint = SearchRecoveryHint::default();
        assert!(!hint.observe("search", true, Some(&empty)));
        assert!(!hint.observe("search", true, Some(&found)));
        assert!(!hint.observe("search", true, Some(&empty)));
        assert!(!hint.observe("describe_class", true, Some(&empty)));
        assert!(!hint.observe("search", true, Some(&empty)));
        assert!(hint.observe("search", true, Some(&empty)));
        assert!(!hint.observe("search", true, Some(&empty)));
        assert!(!hint.observe("search", false, Some(&empty)));
        assert!(!hint.observe("search", true, Some(&empty)));
        assert!(!hint.observe("search", true, Some(&empty)));
    }

    #[test]
    fn real_tantivy_writer_lock_does_not_block_agent_search_or_writes() {
        const CHILD: &str = "FOUNDATION_TANTIVY_LOCK_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "process_automation::tool_loop::tests::real_tantivy_writer_lock_does_not_block_agent_search_or_writes",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .expect("start isolated search test");
            assert!(
                output.status.success(),
                "isolated search test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("tantivy-lock.sqlite");
                let mut conn = foundation_core::eavto::initialize_db(&path).unwrap();
                crate::owl::assert_raw_triples_with_tx(
                    &mut conn,
                    &[crate::owl::Triple::new(
                        "test:published-result",
                        "rdfs:label",
                        crate::owl::Object::Literal {
                            value: "saffron".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        },
                    )],
                    "tantivy-lock-test",
                )
                .unwrap();
                foundation_core::search::init(&dir.path().join("index"), &conn);
                assert_eq!(
                    foundation_core::search::search("saffron", None, 5),
                    ["test:published-result"]
                );
                let executor = DbExecutor::new(conn, path);
                let guard = foundation_core::search::test_helpers::lock_search_index();
                // Coverage queries use the published view directly, without
                // calling is_initialized(). Verify the real view under the
                // writer lock, then require the async tool to return its hit.
                assert_eq!(
                    crate::search::search_published("saffron",5).unwrap(),
                    ["test:published-result"]
                );
                let search = FunctionToolCall {
                    name: "search".to_string(),
                    arguments: serde_json::json!({"query": "saffron", "limit": 5}),
                };
                let read_call = search.clone();
                let reader_executor = executor.clone();
                let reader = tokio::spawn(async move {
                    dispatch_sync_db_tool(
                        &reader_executor,
                        "search",
                        move |conn| {
                            serde_json::to_string(&execute_read_only_tool(conn, &read_call))
                                .map_err(|error| error.to_string())
                        },
                        |_| Err("search reached writer".to_string()),
                    )
                    .await
                });

                let result = tokio::time::timeout(std::time::Duration::from_secs(15), reader)
                    .await
                    .expect("search waited for the Tantivy writer lock")
                    .unwrap()
                    .unwrap();
                assert!(result.contains("test:published-result"));

                for (priority, iri) in [
                    (crate::write_priority::USER_ACTION, "test:priority-zero"),
                    (crate::write_priority::BACKGROUND, "test:priority-two"),
                ] {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(15),
                        executor.write_with_priority(priority, move |conn| {
                            crate::owl::assert_raw_triples_with_tx(
                                conn,
                                &[crate::owl::Triple::new(
                                    iri,
                                    "test:value",
                                    crate::owl::Object::Integer(1),
                                )],
                                "tantivy-lock-test",
                            )
                            .map_err(|error| error.to_string())?;
                            Ok(String::new())
                        }),
                    )
                    .await
                    .expect("write waited for the Tantivy mutex")
                    .unwrap();
                }
                drop(guard);
                let expected = executor
                    .read(move |conn| {
                        serde_json::to_string(&execute_read_only_tool(conn, &search))
                            .map_err(|error| error.to_string())
                    })
                    .await
                    .unwrap();
                let result: serde_json::Value = serde_json::from_str(&result).unwrap();
                assert_eq!(
                    result["success"], true,
                    "search must succeed before writer lock release"
                );
                assert_eq!(
                    result,
                    serde_json::from_str::<serde_json::Value>(&expected).unwrap()
                );
                for iri in ["test:priority-zero", "test:priority-two"] {
                    let value = executor
                        .read(move |conn| {
                            crate::owl::get_literal_property(conn, iri, "test:value")
                                .map_err(|error| error.to_string())
                        })
                        .await
                        .unwrap();
                    assert_eq!(value.as_deref(), Some("1"));
                }
            });
    }

    #[tokio::test]
    async fn blocked_read_tool_does_not_hold_write_queue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool-read-concurrency.sqlite");
        let conn = foundation_core::eavto::initialize_db(&path).unwrap();
        let executor = DbExecutor::new(conn, path);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let reader_executor = executor.clone();
        let reader = tokio::spawn(async move {
            dispatch_sync_db_tool(
                &reader_executor,
                "search",
                move |_| {
                    entered_tx
                        .send(())
                        .map_err(|_| "read start lost".to_string())?;
                    release_rx.recv().map_err(|e| e.to_string())?;
                    Ok("search result".to_string())
                },
                |_| Err("search reached writer".to_string()),
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), entered_rx)
            .await
            .unwrap()
            .unwrap();
        for priority in [
            crate::write_priority::USER_ACTION,
            crate::write_priority::BACKGROUND,
        ] {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                executor.write_with_priority(priority, |_| Ok("committed".to_string())),
            )
            .await
            .expect("write must not wait for blocked read")
            .unwrap();
        }
        release_tx.send(()).unwrap();
        assert_eq!(reader.await.unwrap().unwrap(), "search result");

        assert_eq!(
            dispatch_sync_db_tool(
                &executor,
                "replace_property_values",
                |_| Err("mutation reached read pool".to_string()),
                |_| Ok("mutation writer".to_string()),
            )
            .await
            .unwrap(),
            "mutation writer"
        );
        assert_eq!(
            dispatch_sync_db_tool(
                &executor,
                "unknown_tool",
                |_| Ok("unexpected read".to_string()),
                |_| Err("writer error".to_string()),
            )
            .await
            .unwrap_err(),
            "writer error"
        );
    }

    #[test]
    fn read_tools_keep_results_and_do_not_track_inspection() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        conn.execute_batch("CREATE TABLE IF NOT EXISTS entity_access_count (iri TEXT PRIMARY KEY, count INTEGER NOT NULL DEFAULT 0)")
            .unwrap();
        let search = FunctionToolCall {
            name: "search".to_string(),
            arguments: serde_json::json!({"query": "", "limit": 5}),
        };
        let read_result = execute_read_only_tool(&conn, &search);
        let write_result = execute_fn(&mut conn, &search, None, None);
        assert_eq!(
            serde_json::to_value(read_result).unwrap(),
            serde_json::to_value(write_result).unwrap()
        );

        let describe = FunctionToolCall {
            name: "describe_individual".to_string(),
            arguments: serde_json::json!({"iris": ["test:not_present"]}),
        };
        let _ = execute_read_only_tool(&conn, &describe);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM entity_access_count", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }

    fn empty_response(input_tokens: u32) -> GenerateResponse {
        GenerateResponse {
            content: String::new(),
            tool_calls: vec![],
            thinking_blocks: vec![],
            stop_reason: None,
            usage: Some(UsageInfo {
                input_tokens,
                output_tokens: 0,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
            }),
            model_used: None,
        }
    }

    fn config_with_retries(max_retries: u32, context_window: u32) -> ToolLoopConfig {
        ToolLoopConfig {
            empty_response_max_retries: max_retries,
            empty_response_backoff_initial_ms: 1,
            empty_response_backoff_ceiling_ms: 4,
            context_full_threshold: 0.90,
            context_window,
            ..ToolLoopConfig::default()
        }
    }

    #[test]
    fn completion_output_preserves_text_and_serializes_structured_json() {
        assert_eq!(
            completion_output_value(&serde_json::json!({"output_value":"summary"})),
            "summary"
        );
        let serialized = completion_output_value(&serde_json::json!({
            "output_value": {"reviewed_sequences":[1,2],"items_with_facts":[1,2]}
        }));
        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({"reviewed_sequences":[1,2],"items_with_facts":[1,2]})
        );
    }

    #[test]
    fn openai_binary_image_result_is_sent_as_image_content_not_base64_text() {
        let provider =
            AiProvider::OpenAIResponses(crate::ai::openai_responses::OpenAIResponsesProvider::new(
                "token".into(),
                "model".into(),
                30,
            ));
        let content = format_tool_result_content(
            &provider,
            "read_binary_file",
            &serde_json::json!({"file_iri":"foundation:File_photo"}),
            true,
            Some(serde_json::json!({"media_type":"image/jpeg","data":"aGVsbG8="})),
            None,
        );

        assert_eq!(content[1]["type"], "input_image");
        assert_eq!(content[1]["image_url"], "data:image/jpeg;base64,aGVsbG8=");
        assert!(!content[0]["text"].as_str().unwrap().contains("aGVsbG8="));
    }

    #[test]
    fn openai_binary_pdf_result_uses_file_input_content() {
        let provider =
            AiProvider::OpenAIResponses(crate::ai::openai_responses::OpenAIResponsesProvider::new(
                "token".into(),
                "model".into(),
                30,
            ));
        let content = format_tool_result_content(
            &provider,
            "read_binary_file",
            &serde_json::json!({"file_iri":"foundation:File_report"}),
            true,
            Some(serde_json::json!({"media_type":"application/pdf","data":"JVBERi0="})),
            None,
        );

        assert_eq!(content[1]["type"], "input_file");
        assert_eq!(content[1]["filename"], "File_report.pdf");
        assert_eq!(
            content[1]["file_data"],
            "data:application/pdf;base64,JVBERi0="
        );
    }

    #[test]
    fn multimodal_tool_results_are_compacted_before_storage_or_history_replay() {
        for original in [
            serde_json::json!([
                {"type":"input_text", "text":"Ontology attachment: foundation:File_photo (image/jpeg)."},
                {"type":"input_image", "image_url":"data:image/jpeg;base64,large-payload"}
            ]),
            serde_json::Value::String(
                serde_json::json!({"media_type":"image/jpeg","data":"large-payload"}).to_string(),
            ),
        ] {
            let compacted = compact_multimodal_tool_results(&MessageContent::ContentBlocks(vec![
                ContentBlock::ToolResult {
                    tool_use_id: "call-read-file".into(),
                    content: original,
                    is_error: Some(false),
                },
            ]));
            let MessageContent::ContentBlocks(blocks) = compacted else {
                panic!("tool result should remain a content block");
            };
            let ContentBlock::ToolResult { content, .. } = &blocks[0] else {
                panic!("tool result should remain a tool result");
            };
            assert!(!content.to_string().contains("large-payload"));
            assert!(content.as_str().unwrap().contains("encoded bytes omitted"));
        }
    }

    fn make_request() -> GenerateRequest {
        GenerateRequest {
            messages: vec![],
            max_tokens: Some(100),
            temperature: Some(0.3),
            system: None,
            blackboard_context: None,
            tools: None,
            supports_web_tools: false,
            thinking: None,
            tool_choice: None,
        }
    }

    // Shared mock: returns empty_response(token_count) for the first `fail_for` calls,
    // then switches to `final_response()`. Used by all 4 tests.
    struct SequencedMock {
        call_count: Arc<AtomicUsize>,
        fail_for: usize,
        final_tokens: u32,
        final_stop_reason: Option<String>,
    }

    impl GenerateOnce for SequencedMock {
        async fn generate_once(
            &self,
            _req: GenerateRequest,
        ) -> std::result::Result<GenerateResponse, String> {
            let n = self.call_count.fetch_add(1, Ordering::SeqCst);
            if n < self.fail_for {
                Ok(empty_response(self.final_tokens))
            } else {
                Ok(GenerateResponse {
                    content: "resposta válida".to_string(),
                    tool_calls: vec![],
                    thinking_blocks: vec![],
                    stop_reason: self.final_stop_reason.clone(),
                    usage: Some(UsageInfo {
                        input_tokens: 100,
                        output_tokens: 10,
                        cache_creation_input_tokens: 0,
                        cache_read_input_tokens: 0,
                    }),
                    model_used: None,
                })
            }
        }
    }

    /// (a) Retry transitório: vazio nas primeiras 2 tentativas, válida depois.
    /// Exercita `call_with_empty_retry` real — falha aqui significa regressão no algoritmo.
    #[tokio::test]
    async fn test_retry_succeeds_after_transient_empties() {
        let call_count = Arc::new(AtomicUsize::new(0));
        let mock = SequencedMock {
            call_count: call_count.clone(),
            fail_for: 2,
            final_tokens: 100,
            final_stop_reason: Some("end_turn".to_string()),
        };
        let config = config_with_retries(3, 180_000);

        let result = call_with_empty_retry(&mock, make_request(), 0, &config).await;

        assert!(
            result.is_ok(),
            "deve ter sucedido após retries: {:?}",
            result
        );
        assert_eq!(
            call_count.load(Ordering::SeqCst),
            3,
            "2 vazias + 1 válida = 3 chamadas"
        );
        assert_eq!(result.unwrap().stop_reason.as_deref(), Some("end_turn"));
    }

    /// (b) Esgotamento: sempre vazio — Err claro com "respostas vazias repetidamente".
    /// `fail_for = usize::MAX` faz o mock retornar sempre empty_response(100).
    #[tokio::test]
    async fn test_retry_exhaustion_returns_clear_error() {
        let call_count = Arc::new(AtomicUsize::new(0));
        let mock = SequencedMock {
            call_count: call_count.clone(),
            fail_for: usize::MAX,
            final_tokens: 100,
            final_stop_reason: None,
        };
        let config = config_with_retries(3, 180_000);

        let result = call_with_empty_retry(&mock, make_request(), 0, &config).await;

        assert!(result.is_err(), "deve ter falhado após esgotar retries");
        let msg = result.unwrap_err();
        assert!(
            msg.contains("respostas vazias repetidamente"),
            "mensagem deve mencionar respostas vazias: {}",
            msg
        );
        assert_eq!(
            call_count.load(Ordering::SeqCst),
            4,
            "1 inicial + 3 retries = 4 chamadas"
        );
    }

    /// (c) Contexto quase cheio: empty + input_tokens >= context_window * 0.90 — falha imediata sem gastar retries.
    /// `final_tokens = 162_001` fica acima de 90 % de 180_000.
    #[tokio::test]
    async fn test_context_full_fails_immediately_without_retries() {
        let call_count = Arc::new(AtomicUsize::new(0));
        let mock = SequencedMock {
            call_count: call_count.clone(),
            fail_for: usize::MAX,
            final_tokens: 162_001,
            final_stop_reason: None,
        };
        let config = config_with_retries(3, 180_000);

        let result = call_with_empty_retry(&mock, make_request(), 0, &config).await;

        assert!(result.is_err(), "deve ter falhado imediatamente");
        let msg = result.unwrap_err();
        assert!(
            msg.contains("contexto"),
            "mensagem deve mencionar contexto: {}",
            msg
        );
        assert_eq!(
            call_count.load(Ordering::SeqCst),
            1,
            "1 chamada — sem retries"
        );
    }

    /// (d) Caminho de sucesso: resposta válida na primeira — sem latência nem chamada extra.
    #[tokio::test]
    async fn test_success_path_no_extra_calls() {
        let call_count = Arc::new(AtomicUsize::new(0));
        let mock = SequencedMock {
            call_count: call_count.clone(),
            fail_for: 0,
            final_tokens: 100,
            final_stop_reason: Some("end_turn".to_string()),
        };
        let config = config_with_retries(3, 180_000);

        let result = call_with_empty_retry(&mock, make_request(), 0, &config).await;

        assert!(
            result.is_ok(),
            "deve ter retornado imediatamente: {:?}",
            result
        );
        assert_eq!(call_count.load(Ordering::SeqCst), 1, "exatamente 1 chamada");
    }
}

#[cfg(test)]
mod compaction_policy_tests {
    #[test]
    fn preserves_the_authoritative_task_across_repeated_compaction() {
        let instruction = "Pedido original: verificar novembro. Antes de encerrar, grave foundation:result.";
        let first = super::compacted_progress("Uma consulta concluída.", Some(instruction));
        assert!(first.ends_with(instruction));
        let second = super::compacted_progress("Duas consultas concluídas.", Some(instruction));
        assert!(second.ends_with(instruction));
        assert_eq!(second.matches(instruction).count(), 1);
        assert!(second.contains("Duas consultas concluídas."));
        assert!(!second.contains("Uma consulta concluída."));
    }

    #[test]
    fn native_pdf_summary_keeps_the_reference_and_text_only() {
        let result = super::summary_result(&serde_json::json!([
            {"type":"input_text","text":"test:file"},
            {"type":"input_file","filename":"sample.pdf","file_data":"data:application/pdf;base64,NOT_TEXT"},
            {"type":"other","extra":"other fact"}
        ]), "read_pdf_page");
        assert!(result.contains("test:file") && result.contains("sample.pdf") && result.contains("other fact"));
        assert!(!result.contains("NOT_TEXT"));
    }

    #[test]
    fn binary_detection_keeps_ordinary_data_and_native_text() {
        use serde_json::json;
        let text = json!({"media_type":"text/plain","data":"✓ final"});
        let file = json!([text, {"type":"document","source":{"type":"base64","data":"PRIVATE_BYTES"}}]);
        for value in [file.clone(), json!(file.to_string())] {
            let out = super::summary_result(&value, "read_pdf_page");
            assert!(out.contains("✓ final") && !out.contains("PRIVATE_BYTES"));
            assert_eq!(super::summary_result(&value, "search"), file.to_string());
        }
        for value in [text.clone(), json!(text.to_string())] {
            assert_eq!(super::summary_result(&value, "read_binary_file"), text.to_string());
        }
    }

    #[test]
    fn task_summary_preserves_utf8_and_tool_pairs() {
        use crate::ai::{ChatMessage, providers::ContentBlock};
        let mut result = ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
            tool_use_id: "fixture-tool".into(), content: serde_json::json!({"amount":0,"unknown":null,"cursor":"cursor42"}),
            is_error: Some(true),
        }]);
        result.tool_result_refs.push(("fixture-tool".into(), "test:full-result".into()));
        let messages = [
            ChatMessage::text("user", format!("before{}ó after", "a".repeat(493))),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "fixture-tool".into(), name: "read_demo".into(), input: serde_json::json!({"file":"demo:file"}),
            }]),
            result,
        ];
        let history = super::compaction_history(&messages).unwrap().text();
        for expected in ["before", "ó after", "read_demo", "fixture-tool", "demo:file", "cursor42",
                         "test:full-result", "true", "null", "0"] {
            assert!(history.contains(expected), "missing {expected}");
        }
    }

    #[test]
    fn pairs_next_input_usage_once_and_preserves_unknown() {
        let mut before = Some(120);
        assert_eq!(
            super::take_compaction_usage(&mut before, Some(42)),
            Some((120, Some(42)))
        );
        assert_eq!(super::take_compaction_usage(&mut before, Some(40)), None);
        before = Some(150);
        assert_eq!(
            super::take_compaction_usage(&mut before, None),
            Some((150, None))
        );
    }

    #[test]
    fn compaction_uses_resolved_input_for_all_loops() {
        let mut cfg = super::ToolLoopConfig { context_window: 32768, max_tokens: 4096, ..Default::default() };
        assert_eq!(super::compaction_budget(&cfg), 32768);
        cfg.task_prompt_after_compaction = Some("A".into());
        assert_eq!(super::compaction_budget(&cfg), 32768);
        cfg.context_window = 12_000;
        assert_eq!(super::compaction_budget(&cfg), 12000);
    }

    #[test]
    fn threshold_uses_max_tokens_and_handles_zero() {
        assert_eq!(super::compaction_ratio(80, 100), Some(0.8));
        assert!(super::compaction_ratio(79, 100).unwrap() < 0.8);
        assert!(super::compaction_ratio(81, 100).unwrap() >= 0.8);
        assert_eq!(super::compaction_ratio(80, 0), None);
    }
}
