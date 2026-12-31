use std::collections::HashSet;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

use crate::ai::providers::{ContentBlock, MessageContent};
use crate::ai::ChatMessage;
use crate::owl::{get_iri_property, get_literal_property, DbExecutor, Individual};

type Result<T> = std::result::Result<T, String>;

pub(crate) mod delegated_report;

const MAX_TOOL_LOOPS: usize = 50;

/// Statuses that permanently block execution — do not auto-start even if
/// description and assignee are present.
const CANCELLED: &str = "foundation:Status_1772570972069";
const HALTED_STATUSES: &[&str] = &["foundation:Blocked", "foundation:Rejected", CANCELLED];

/// Returns true if an execute_task failure is a configuration problem that
/// won't resolve on retry — API key missing, agent not wired up, model not
/// configured, etc. A result is written so the task won't be retried on
/// the next startup.
/// The instruction string the agent receives. Prefers `rdfs:comment` (rich
/// description) and falls back to `rdfs:label` so tasks that arrive with only
/// a title (e.g. derived from email subjects) still execute instead of being
/// silently skipped by `is_task_ready`.
fn task_instruction(conn: &rusqlite::Connection, entity_id: &str) -> Result<String> {
    let comment =
        get_literal_property(conn, entity_id, "rdfs:comment").map_err(|e| e.to_string())?;
    if let Some(c) = comment {
        if !c.trim().is_empty() {
            return Ok(c);
        }
    }
    let label = get_literal_property(conn, entity_id, "rdfs:label").map_err(|e| e.to_string())?;
    Ok(label.unwrap_or_default())
}

fn is_config_error(err: &str) -> bool {
    err.contains("API key not configured")
        || err.contains("API key has no value")
        || err.contains("has no usesService")
        || err.contains("has no usesModel")
        || err.contains("No AI service configured")
        || err.contains("No AI model configured")
        || err.contains("has no modelIdentifier")
        || err.contains("has no assignee")
}

pub struct TaskExecutionState {
    running: Mutex<HashSet<String>>,
    /// In-flight check_and_recur per task IRI. Prevents duplicate next tasks when
    /// two `entity-changed-internal` signals arrive back-to-back before the first
    /// recurrence transaction commits the `nextTask` pointer.
    recurring: Mutex<HashSet<String>>,
}

impl TaskExecutionState {
    pub fn new() -> Self {
        Self {
            running: Mutex::new(HashSet::new()),
            recurring: Mutex::new(HashSet::new()),
        }
    }

    fn try_claim(&self, task_iri: &str) -> bool {
        self.running.lock().unwrap_or_else(|e| e.into_inner()).insert(task_iri.to_string())
    }

    fn release(&self, task_iri: &str) {
        self.running.lock().unwrap_or_else(|e| e.into_inner()).remove(task_iri);
    }
}

/// Holds the same execution claim for automatic and explicit delegation.
pub(crate) struct TaskRunGuard {
    app: AppHandle,
    task_iri: String,
}

impl Drop for TaskRunGuard {
    fn drop(&mut self) {
        if let Some(live) = self.app.try_state::<super::task_activity::Live>() {
            live.finish(&self.app, &self.task_iri);
        }
        if let Some(state) = self.app.try_state::<TaskExecutionState>() {
            state.release(&self.task_iri);
        }
    }
}

pub(crate) fn claim_task(app: &AppHandle, task_iri: &str) -> Option<TaskRunGuard> {
    let state = app.try_state::<TaskExecutionState>()?;
    if !state.try_claim(task_iri) {
        return None;
    }
    Some(TaskRunGuard { app: app.clone(), task_iri: task_iri.to_string() })
}

/// Returns true when a task is ready for automatic execution:
/// has a non-empty instruction (rdfs:comment OR rdfs:label as fallback),
/// is assigned to a SoftwareAgent, has not yet started (no startedAt),
/// has no result, is not in a halted status, and is not scheduled for
/// a future time.
fn is_task_ready(conn: &rusqlite::Connection, entity_id: &str) -> Result<bool> {
    if !crate::owl::is_instance_of(conn, entity_id, "foundation:Task") {
        return Ok(false);
    }
    let instruction = task_instruction(conn, entity_id).map_err(|e| e.to_string())?;
    if instruction.trim().is_empty() {
        return Ok(false);
    }
    let assignee =
        get_iri_property(conn, entity_id, "foundation:assignee").map_err(|e| e.to_string())?;
    let has_agent = assignee
        .map(|a| crate::owl::is_instance_of(conn, &a, "foundation:SoftwareAgent"))
        .unwrap_or(false);
    if !has_agent {
        return Ok(false);
    }
    if get_literal_property(conn, entity_id, "foundation:startedAt")
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Ok(false);
    }
    if get_literal_property(conn, entity_id, "foundation:result")
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Ok(false);
    }
    let status =
        get_iri_property(conn, entity_id, "foundation:hasStatus").map_err(|e| e.to_string())?;
    if let Some(ref s) = status {
        if HALTED_STATUSES.iter().any(|h| s == h) {
            return Ok(false);
        }
    }
    let scheduled_at = get_literal_property(conn, entity_id, "foundation:scheduledAt")
        .map_err(|e| e.to_string())?;
    if let Some(ref dt) = scheduled_at {
        if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(dt) {
            if parsed.with_timezone(&chrono::Utc) > chrono::Utc::now() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn maybe_execute_task_for_entity(app: AppHandle, entity_id: String) {
    tauri::async_runtime::spawn(async move {
        let executor = match app.try_state::<DbExecutor>() {
            Some(e) => e,
            None => return,
        };
        let entity = entity_id.clone();
        let ready = executor
            .read(move |conn| is_task_ready(conn, &entity))
            .await
            .unwrap_or(false);

        if !ready {
            return;
        }

        let Some(guard) = claim_task(&app, &entity_id) else { return };
        // A previous execution may have finished after the first readiness read.
        let entity = entity_id.clone();
        if !executor.read(move |conn| is_task_ready(conn, &entity)).await.unwrap_or(false) {
            return;
        }
        execute_claimed_task(&app, &entity_id, guard).await;
    });
}

pub(crate) async fn execute_claimed_task(app: &AppHandle, task_iri: &str, _guard: TaskRunGuard) {
    let app2 = app.clone();
    let task_iri = task_iri.to_string();
    if let Err(e) = execute_task(&app2, &task_iri).await {
        crate::commands::log_backend(
            "error",
            &format!("[task_manager] execute_task failed for {}: {}", task_iri, e),
        );

        // Any failure leaves startedAt set without a result, which means the
        // task would be recovered and re-run on every startup. Write result to
        // prevent re-execution — the user can clear it manually to retry.
        if let Some(executor) = app2.try_state::<DbExecutor>() {
            let task_for_write = task_iri.clone();
            let err_for_write = e.clone();
            let prefix = if is_config_error(&e) {
                "Configuration error"
            } else {
                "Execution error"
            };
            let result_write = executor
                .write(move |conn| -> Result<String> {
                    crate::owl::with_transaction(conn, |conn| {
                        let run = crate::owl::current_snapshot_tx(conn)?;
                        let cancelled = get_iri_property(conn, &task_for_write, "foundation:hasStatus")
                            .map_err(|e| e.to_string())?.as_deref() == Some(CANCELLED);
                        if !cancelled {
                            set_result(conn, &task_for_write, &format!("{}: {}", prefix, err_for_write))?;
                            set_status(conn, &task_for_write, "foundation:Rejected")?;
                        }
                        let origin = get_iri_property(conn, &task_for_write, "foundation:delegatedFromConversation")
                            .map_err(|e| e.to_string())?.unwrap_or_default();
                        if !origin.is_empty() {
                            crate::commands::chat::task_return::enqueue(
                                conn, &origin, &task_for_write, run, if cancelled { CANCELLED } else { "foundation:Rejected" }
                            )?;
                        }
                        Ok(origin)
                    })
                })
                .await;
            if let Err(set_err) = result_write {
                crate::commands::log_backend(
                    "error",
                    &format!(
                        "[task_manager] failed to write error result for {}: {}",
                        task_iri, set_err,
                    ),
                );
            } else if let Ok(origin) = result_write {
                crate::realtime::emit_entity_updated(&app2, &task_iri);
                if !origin.is_empty() {
                    crate::commands::chat::task_return::wake(&app2, origin);
                }
            }
        }
    }
}

pub fn listen_for_in_progress(app: AppHandle) {
    use tauri::Listener;

    // is_task_ready checks: rdf:type, rdfs:comment, rdfs:label (instruction),
    // foundation:assignee, foundation:startedAt, foundation:result,
    // foundation:hasStatus, foundation:scheduledAt. A write that touches none of
    // these cannot change a task's readiness, so skip the executor.read() entirely.
    const READINESS_PREDICATES: &[&str] = &[
        "rdf:type",
        "rdfs:comment",
        "rdfs:label",
        "foundation:assignee",
        "foundation:startedAt",
        "foundation:result",
        "foundation:hasStatus",
        "foundation:scheduledAt",
    ];

    // React to the non-gated internal signal so a task executes as soon as it is ready,
    // regardless of whether the frontend is currently displaying it.
    app.clone().listen("entity-changed-internal", move |event| {
        let Some((entity_id, written_predicates)) = parse_payload(event.payload()) else {
            return;
        };
        if !written_predicates
            .iter()
            .any(|p| READINESS_PREDICATES.contains(&p.as_str()))
        {
            return;
        }
        maybe_execute_task_for_entity(app.clone(), entity_id);
    });
}

fn parse_payload(payload: &str) -> Option<(String, Vec<String>)> {
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    let entity_id = v["entityId"].as_str().map(String::from)?;
    let written_predicates = v["writtenPredicates"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some((entity_id, written_predicates))
}

fn set_started_at(conn: &mut rusqlite::Connection, task_iri: &str) -> Result<()> {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    Individual::new(task_iri)
        .add_property(
            conn,
            "foundation:startedAt",
            vec![crate::owl::Object::Literal {
                value: now,
                datatype: Some("xsd:dateTime".to_string()),
                language: None,
            }],
            "task_manager",
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn set_status(conn: &mut rusqlite::Connection, task_iri: &str, status_iri: &str) -> Result<()> {
    crate::owl::replace_all_property_iris(
        conn,
        task_iri,
        "foundation:hasStatus",
        &[status_iri],
        "task_manager",
    )
    .map_err(|e| e.to_string())
}

fn set_result(conn: &mut rusqlite::Connection, task_iri: &str, value: &str) -> Result<()> {
    Individual::clear_property(conn, task_iri, "foundation:result", "task_manager")
        .map_err(|e| e.to_string())?;
    Individual::new(task_iri)
        .replace_property_literals(
            conn,
            "foundation:result",
            vec![crate::owl::Object::Literal {
                value: value.to_string(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            }],
            "task_manager",
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

// @story foundation:UserStory_1775854032702
// @ac foundation:AcceptanceCriterion_1780780478973
// @ac foundation:AcceptanceCriterion_1780780479006
// @ac foundation:AcceptanceCriterion_1780780479044
// @ac foundation:AcceptanceCriterion_1780780479080
// A result must be a nonblank literal asserted on this task after this run started.
// A prior result, or a result written to a different task, cannot complete this run.
fn finalize_task_result(
    conn: &mut rusqlite::Connection,
    task_iri: &str,
    start_tx: i64,
    last_text: &str,
    loop_error: Option<&str>,
) -> Result<(String, String)> {
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    let result = crate::eavto::query::first_by_entity_predicate_as_of(
        conn, task_iri, "foundation:result", snapshot,
    ).map_err(|e| e.to_string())?
        .filter(|triple| triple.tx > start_tx)
        .and_then(|triple| triple.object.as_literal())
        .filter(|value| !value.trim().is_empty());

    let previous_status = get_iri_property(conn, task_iri, "foundation:hasStatus")
        .map_err(|e| e.to_string())?;
    if previous_status.as_deref() == Some(CANCELLED) {
        return Ok((String::new(), CANCELLED.into()));
    }
    let (result, status) = match (result, loop_error) {
        (Some(result), None) => {
            // A delegated run can succeed only through the verified report
            // path. A stand-alone task retains its existing literal contract.
            let status = if previous_status.as_deref() == Some("foundation:Rejected")
                || get_iri_property(conn, task_iri, "foundation:delegatedFromConversation")
                    .map_err(|e| e.to_string())?.is_some()
            {
                "foundation:Rejected"
            } else {
                "foundation:Completed"
            };
            (result, status)
        }
        (result, error) => {
            let reason = error.filter(|s| !s.trim().is_empty())
                .or_else(|| (!last_text.trim().is_empty()).then_some(last_text))
                .unwrap_or("No final explanation was provided.");
            let diagnostic = match result {
                Some(result) => format!("Execution failed: {reason}\nRecorded result: {result}"),
                None => format!("Task ended without a new nonblank result. {reason}"),
            };
            set_result(conn, task_iri, &diagnostic)?;
            (diagnostic, "foundation:Rejected")
        }
    };
    set_status(conn, task_iri, status)?;
    Ok((result, status.to_string()))
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReportStatus {
    Completed,
    Rejected,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskReport {
    status: ReportStatus,
    result: String,
}

const SUBMIT_TASK_REPORT: &str = "submit_task_report";

fn task_report_tool() -> crate::ai::providers::ToolDefinition {
    crate::ai::providers::ToolDefinition {
        name: SUBMIT_TASK_REPORT.into(),
        description: "Submit the verified report and outcome for the current task. This tool cannot take any other action.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["status", "result"],
            "properties": {
                "status": {
                    "type": "string",
                    "enum": ["completed", "rejected"],
                    "description": "Use completed for a deliverable that satisfies the request, including a valid partial report when requested. Use rejected only for an essential gap with no remaining authorized path."
                },
                "result": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The report with verified findings, coverage and any remaining gaps."
                }
            }
        }),
    }
}

fn classify_report_error(error: serde_json::Error) -> &'static str {
    use serde_json::error::Category;
    match error.classify() {
        Category::Data => "invalid_report_fields",
        Category::Syntax => "malformed_report_json",
        Category::Eof => "incomplete_report_json",
        Category::Io => "report_read_error",
    }
}

fn validate_task_report(report: TaskReport) -> std::result::Result<TaskReport, &'static str> {
    if report.result.trim().is_empty() {
        return Err("empty_report_result");
    }
    Ok(report)
}

fn parse_task_report(text: &str) -> std::result::Result<TaskReport, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Err("empty_report_response");
    }
    let text = text.strip_prefix("```json").and_then(|text| text.strip_suffix("```"))
        .unwrap_or(text);
    validate_task_report(serde_json::from_str(text).map_err(classify_report_error)?)
}

fn task_report_from_response(response: crate::ai::GenerateResponse)
    -> std::result::Result<TaskReport, &'static str>
{
    let mut calls = response.tool_calls.into_iter();
    match (calls.next(), calls.next()) {
        (None, None) => parse_task_report(&response.content),
        (Some(call), None) if call.name == SUBMIT_TASK_REPORT => {
            validate_task_report(serde_json::from_value(call.input).map_err(classify_report_error)?)
        }
        _ => Err("unexpected_report_tool_calls"),
    }
}

fn store_task_report(
    conn: &mut rusqlite::Connection, task: &str, start_tx: i64, report: &TaskReport,
) -> Result<()> {
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    let is_newer = |predicate| {
        crate::eavto::query::first_by_entity_predicate_as_of(conn, task, predicate, snapshot)
            .map(|value| value.is_some_and(|triple| triple.tx > start_tx))
            .map_err(|error| error.to_string())
    };
    if is_newer("foundation:startedAt")? || is_newer("foundation:result")? {
        return Ok(());
    }
    set_result(conn, task, report.result.trim())?;
    if matches!(report.status, ReportStatus::Rejected) {
        set_status(conn, task, "foundation:Rejected")?;
    }
    Ok(())
}

// @ac foundation:AcceptanceCriterion_1798643381157
// Caller owns the same transaction as the durable return receipt.
fn commit_outcome(
    conn: &mut rusqlite::Connection, task: &str, start: i64, delegated: bool,
    report: Option<&TaskReport>, last_text: &str, error: Option<&str>,
) -> Result<Option<(String, String)>> {
    if delegated && delegated_report::superseded(conn, task, start)? {
        return Ok(None);
    }
    let status = get_iri_property(conn, task, "foundation:hasStatus").map_err(|e| e.to_string())?;
    if status.as_deref() == Some(CANCELLED) {
        return Ok(Some((String::new(), CANCELLED.into())));
    }
    if delegated {
        if status.as_deref() != Some("foundation:InProgress") {
            return Ok(None);
        }
        if let (Some(report), None) = (report, error) {
            let status = match report.status {
                ReportStatus::Completed => "foundation:Completed",
                ReportStatus::Rejected => "foundation:Rejected",
            };
            set_result(conn, task, &report.result)?;
            set_status(conn, task, status)?;
            return Ok(Some((report.result.clone(), status.into())));
        }
    } else if let Some(report) = report {
        store_task_report(conn, task, start, report)?;
    }
    finalize_task_result(conn, task, start, last_text, error).map(Some)
}

// @ac foundation:AcceptanceCriterion_1798510956797
fn task_context_window(provider: &crate::ai::AiProvider, configured: usize) -> u32 {
    let preference = u32::try_from(configured).unwrap_or(u32::MAX);
    let preference = if preference == 0 { 180_000 } else { preference };
    match provider {
        crate::ai::AiProvider::Local(local) => preference.min(local.context_ceiling()),
        _ => preference,
    }
}

// @ac foundation:AcceptanceCriterion_1798752741506
fn prepare_delegated_context(
    config: &mut super::tool_loop::ToolLoopConfig,
    provider: &crate::ai::AiProvider,
    requested_reserve: Option<u32>,
) -> Result<()> {
    if matches!(provider, crate::ai::AiProvider::Local(_)) {
        return Ok(());
    }
    let default = config.max_tokens;
    let reserve = requested_reserve.unwrap_or(default.min(config.budget.limits.output.unwrap_or(default)));
    let (target, hard_cap) = config.budget.input(reserve)?;
    config.max_tokens = reserve;
    if hard_cap.is_some() {
        config.context_window = u32::try_from(target).unwrap_or(u32::MAX);
    }
    Ok(())
}

#[test]
fn context_budget_delegation_respects_the_selected_model_and_reserve() {
    use crate::ai::{
        context_budget::{profile::Limits, Budget},
        openai_responses::OpenAIResponsesProvider,
        AiProvider,
    };

    let provider = AiProvider::OpenAIResponses(OpenAIResponsesProvider::new(
        String::new(), "fixture-luna".into(), 30,
    ));
    let mut config = super::tool_loop::ToolLoopConfig::default();
    prepare_delegated_context(&mut config, &provider, Some(64_000)).unwrap();
    assert_eq!(config.context_window, 180_000);
    assert_eq!(config.budget.input(config.max_tokens).unwrap().1, None);

    config.budget = Budget {
        limits: Limits {
            input: None,
            output: Some(128_000),
            shared: Some(1_050_000),
        },
        preference: None,
    };
    prepare_delegated_context(&mut config, &provider, Some(64_000)).unwrap();
    assert_eq!(config.max_tokens, 64_000);
    assert_eq!(config.context_window, 986_000);
    assert_eq!(config.budget.input(config.max_tokens).unwrap().1, Some(986_000));
    assert!(prepare_delegated_context(&mut config, &provider, Some(128_001)).is_err());

    config.budget.preference = Some(100_000);
    prepare_delegated_context(&mut config, &provider, Some(64_000)).unwrap();
    assert_eq!(config.context_window, 100_000);

    let mut default_config = super::tool_loop::ToolLoopConfig::default();
    default_config.budget.limits.output = Some(1_000);
    prepare_delegated_context(&mut default_config, &provider, None).unwrap();
    assert_eq!(default_config.max_tokens, 1_000);
}

// @ac foundation:AcceptanceCriterion_1798643381142
// @ac foundation:AcceptanceCriterion_1798643381157
pub(crate) fn execution_instructions(
    assignee: &str,
    task: &str,
    scope: &crate::ai::tool_scope::Scope,
    delegated: bool,
) -> String {
    let mut instructions = format!(concat!(
        "You are the assigned specialist ({0}). Own the requested outcome. ",
        "Use the relevant authorized tools in this turn. Do not refer your own work back to yourself. ",
        "A tool being available does not grant permission. Respect read-only requests. ",
        "Check the actual schema and working patterns. If a lookup or approach fails, identify why ",
        "and try a materially different authorized path when available. Never repeat an uncertain effect. ",
        "Verify the deliverable by reading it back. A plan, task status or report is not the requested change. "
    ), assignee);
    if scope.allows("define_property") {
        instructions.push_str(concat!(
            "For authorized schema work, apply the smallest valid missing definition once the ",
            "inputs are known. A missing direct operator does not rule out composition. Check ",
            "a keyed owner, filtered references, separate aggregate and derived formula. ",
            "Inspect the resulting definitions and materialized output. "
        ));
    }
    instructions.push_str(concat!(
        "Reject only if no safe authorized path remains. Report verified work, evidence, ",
        "alternatives tried or ruled out, the precise blocker and the smallest next action. "
    ));
    if delegated {
        instructions.push_str(delegated_report::INSTRUCTIONS);
    } else if scope.allows("replace_property_values") {
        instructions.push_str(&format!(concat!(
            "When ready, record foundation:result on {0} via replace_property_values. ",
            "For terminal inability include foundation:hasStatus = foundation:Rejected ",
            "in the same isolated operations batch on that task. Never mix the report with domain writes."
        ), task));
    } else {
        instructions.push_str("Present the verified report. The executor collects it in a separate read-only step.");
    }
    instructions
}

async fn execute_task(app: &AppHandle, task_iri: &str) -> Result<String> {
    let executor = app.state::<DbExecutor>();

    let (label, description, agent_iri, ai_behavior_rules, viewer, requested_reserve) = executor
        .read({
            let task_iri = task_iri.to_string();
            move |conn| {
                let label = get_literal_property(conn, &task_iri, "rdfs:label")
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| task_iri.clone());

                let description = task_instruction(conn, &task_iri)?;

                let agent_iri = get_iri_property(conn, &task_iri, "foundation:assignee")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("Task {} has no assignee", task_iri))?;

                let ai_behavior_rules =
                    get_literal_property(conn, &task_iri, "foundation:aiBehaviorRules")
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default();

                // @story foundation:UserStory_1798067532359
                // @ac foundation:AcceptanceCriterion_1798544685724
                // A missing presentation link must not make the task fail.
                let viewer = get_iri_property(conn, &task_iri, "foundation:delegatedFromConversation")
                    .map_err(|e| e.to_string())?.map(|parent| {
                        let name = get_literal_property(conn, &agent_iri, "rdfs:label")
                            .ok().flatten().unwrap_or_else(|| "Especialista".into());
                        (parent, name)
                    });
                let requested_reserve = if viewer.is_some() {
                    let snapshot = crate::owl::current_snapshot_tx(conn)?;
                    crate::commands::chat::settings::configured_output_reserve(conn, &agent_iri, snapshot)?
                } else {
                    None
                };
                Ok((label, description, agent_iri, ai_behavior_rules, viewer, requested_reserve))
            }
        })
        .await?;

    if let Some((parent, agent)) = &viewer {
        super::task_activity::preparing(app, task_iri, parent, agent);
    }
    let agent_config = super::agent_runner::resolve_task_agent_config(
        &executor, &agent_iri, requested_reserve,
        |identifier| crate::commands::local_model::resolve_model_path(app, identifier),
    ).await?;

    let mut context_config = super::tool_loop::ToolLoopConfig {
        budget: agent_config.budget,
        context_window: task_context_window(&agent_config.provider, agent_config.max_input_tokens),
        ..Default::default()
    };
    if viewer.is_some() {
        prepare_delegated_context(&mut context_config, &agent_config.provider, requested_reserve)?;
    }

    let conv_iri = super::agent_task::create_conversation(
        &executor,
        task_iri,
        "foundation:generatedByTask",
        &label,
        Some(&agent_iri),
    )
    .await;

    let task_iri_owned = task_iri.to_string();
    let start_tx = executor
        .write(move |conn| -> Result<String> {
            set_started_at(conn, &task_iri_owned)?;
            set_status(conn, &task_iri_owned, "foundation:InProgress")?;
            crate::owl::current_snapshot_tx(conn).map(|tx| tx.to_string())
        })
        .await?
        .parse::<i64>().map_err(|e| e.to_string())?;

    if let Some((parent, agent)) = &viewer {
        let purpose = crate::commands::chat::step_intent::delegated(&description);
        super::task_activity::begin(app, task_iri, parent.clone(), &conv_iri, agent.clone(), start_tx, purpose);
    }

    let current_datetime = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let behavior_section = if ai_behavior_rules.trim().is_empty() {
        String::new()
    } else {
        format!("\n\n## Behavior Rules\n{}", ai_behavior_rules)
    };

    let assignee = viewer.as_ref().map(|(_, name)| name.as_str()).unwrap_or(&agent_iri);
    let delegated = viewer.is_some();
    let instructions = execution_instructions(assignee, task_iri, &agent_config.tool_scope, delegated);
    let task_prompt = format!(
        "currentDateTime: {}\n\nYou are executing the task: **{}**\n\n## Task Description\n{}{}\n\n## Execution and final report\n{}\n\nPreserve the original task instructions.",
        current_datetime, label, description, behavior_section, instructions
    );

    let initial_messages = vec![ChatMessage {
        tool_result_refs: Vec::new(),
        is_context_summary: false,
        is_context_continuation: false,
        role: "user".to_string(),
        content: MessageContent::ContentBlocks(vec![ContentBlock::Text { text: task_prompt.clone() }]),
    }];

    let (mut task_mgr_tools, control_modeling) =
        crate::ai::functions::control_modeling::task_catalog(
            &agent_config.tool_scope, task_iri, &agent_iri,
        );
    let delegation = executor.read({
        let parent = task_iri.to_owned();
        let sender = agent_iri.clone();
        move |conn| crate::ai::functions::delegation::TaskDelegation::load(conn, &parent, &sender)
    }).await?;
    if let Some(delegation) = &delegation {
        task_mgr_tools.push(delegation.definition());
    }
    if delegated {
        task_mgr_tools.push(delegated_report::definition());
    }
    for tool in task_mgr_tools.iter_mut() {
        crate::commands::chat::loop_tools::inject_reason_into_schema(&mut tool.input_schema);
    }

    // This specialist has its own model, output reserve and context. Do
    // not inherit either the coordinator's usage or the generic loop default.
    let procedure = super::procedures::retrieve(
        &executor, super::procedures::Work::Task { task: task_iri.into() },
        &agent_iri, &label, &task_mgr_tools,
    ).await;
    // @ac foundation:AcceptanceCriterion_1798601004105
    let observer = crate::commands::chat::task_return::evidence::Observer::new(task_iri);
    let loop_config = super::tool_loop::ToolLoopConfig {
        task_effects: Some(observer.clone()),
        assignment: delegated.then(|| delegated_report::Assignment::new(task_iri, start_tx, &agent_iri)),
        procedure,
        system: Some(agent_config.system_prompt.clone()),
        tools: task_mgr_tools,
        control_modeling,
        max_iterations: MAX_TOOL_LOOPS,
        task_search_recovery_hint: true,
        task_delegation: delegation,
        task_prompt_after_compaction: Some(task_prompt),
        persist_to: Some(super::tool_loop::PersistConfig {
            conv_iri: conv_iri.clone(),
            model_identifier: agent_config.model_identifier.clone(),
        }),
        ..context_config
    };

    let output = super::tool_loop::run_tool_loop(
        &executor,
        Some(app),
        &agent_config.provider,
        initial_messages,
        loop_config,
    )
    .await;

    let (last_text, loop_error, report) = match output {
        Ok(output) if delegated => (output.last_text, None, output.report),
        Ok(output) => {
            let task = task_iri.to_string();
            let has_result = executor.read(move |conn| {
                let tx = crate::owl::current_snapshot_tx(conn)?;
                let result = crate::eavto::query::first_by_entity_predicate_as_of(
                    conn, &task, "foundation:result", tx,
                ).map_err(|e| e.to_string())?;
                Ok(result.filter(|t| t.tx > start_tx)
                    .and_then(|t| t.object.as_literal())
                    .is_some_and(|s| !s.trim().is_empty()).to_string())
            }).await?;
            let report = if has_result == "true" {
                None
            } else {
                super::task_activity::advance(Some(app), &conv_iri, "report", None);
                // Commit is a separate read-only model turn. Never rerun task actions or
                // interpret ordinary text as success. The executor writes the explicit report.
                let mut messages = output.messages;
                messages.push(ChatMessage::text("user",
                    concat!(
                        "Finalize the current task using verified observations in this conversation. ",
                        "Call submit_task_report exactly once to record your outcome. ",
                        "Use completed only when the requested deliverable is ready, including a partial report when the request allows one. ",
                        "Use rejected only for an essential gap with no remaining authorized path. State the attempts, precise blocker and next action. ",
                        "Write a useful report separating verified findings from missing evidence. ",
                        "Use the original request's language. Only submit the report; take no other action.",
                    )));
                let response = agent_config.provider.generate(crate::ai::GenerateRequest {
                    messages,
                    max_tokens: Some(2048),
                    temperature: Some(0.0),
                    system: Some(agent_config.system_prompt.clone()),
                    blackboard_context: None,
                    tools: Some(vec![task_report_tool()]),
                    supports_web_tools: false,
                    thinking: None,
                    tool_choice: None,
                }).await;
                let submission = response.map_err(|_| "report_provider_error")
                    .and_then(task_report_from_response);
                match submission {
                    Ok(report) => Some(report),
                    Err(reason) => {
                        crate::commands::log_backend(
                            "warn",
                            &format!("[task_manager] Task report submission failed: {reason}"),
                        );
                        None
                    }
                }
            };
            (output.last_text, None, report)
        }
        Err(error) => (String::new(), Some(error), None),
    };
    let execution = conv_iri.clone();
    let task_iri_done = task_iri.to_string();
    let outcome = executor
        .write(move |conn| -> Result<String> {
            let saved = crate::owl::with_transaction(conn, |conn| {
                let Some(outcome) = commit_outcome(conn, &task_iri_done, start_tx, delegated,
                    report.as_ref(), &last_text, loop_error.as_deref())? else {
                    return Ok(None);
                };
                if let Some(origin) = get_iri_property(conn, &task_iri_done, "foundation:delegatedFromConversation")
                    .map_err(|e| e.to_string())?
                {
                    let effects = observer.finish_run(conn, &execution);
                    // @ac foundation:AcceptanceCriterion_1798643381166
                    // Never infer a missing report from untrusted specialist text.
                    let unreported = delegated && report.is_none()
                        && loop_error.is_none() && last_text.trim().is_empty();
                    crate::commands::chat::task_return::enqueue_observed(
                        conn, &origin, &task_iri_done, start_tx, &outcome.1, Some(effects),
                        unreported.then_some(description.as_str()),
                    )?;
                }
                Ok(Some(outcome))
            })?;
            let Some((result_text, status)) = saved else { return Ok(String::new()); };
            if status == "foundation:Completed" {
                super::task_blocker::check_and_unblock(conn, &task_iri_done);
                // The result may have been written while this run was still active.
                // Schedule recurrence only after the final successful status.
                check_and_recur(conn, &task_iri_done);
            }
            let conv = get_iri_property(conn, &task_iri_done, "foundation:delegatedFromConversation")
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            serde_json::to_string(&(conv, result_text, status)).map_err(|e| e.to_string())
        })
        .await?;
    if outcome.is_empty() {
        // Another run or terminal writer owns the result and receipt.
        return Ok(String::new());
    }
    let (delegated_conv_iri, result_text, status): (String, String, String) =
        serde_json::from_str(&outcome).map_err(|e| e.to_string())?;

    crate::realtime::emit_entity_updated(&app, &task_iri);
    app.emit(
        "task-completed",
        serde_json::json!({
            "task_iri": task_iri,
            "label": label,
            "result_summary": result_text,
            "status": status,
        }),
    )
    .ok();

    if !delegated_conv_iri.is_empty() {
        deliver_task_receipt(app, &delegated_conv_iri, task_iri, start_tx, &status).await;
    }

    Ok(result_text)
}

fn legacy_task_link(task_iri: &str, status: &str) -> String {
    let outcome = match status {
        "foundation:Completed" => "Resultado disponível",
        CANCELLED => "A tarefa foi cancelada",
        _ => "A tarefa não foi concluída",
    };
    format!("{outcome}. Consulte a tarefa `{task_iri}`.")
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798466907156
async fn deliver_task_receipt(
    app: &AppHandle,
    conv_iri: &str,
    task_iri: &str,
    run: i64,
    status: &str,
) {
    let executor = app.state::<DbExecutor>();
    let conversation = conv_iri.to_owned();
    let id = task_iri.to_owned();
    let Ok(managed) = executor.read(move |db| {
        let state = crate::commands::chat::focus::load(db, &conversation)?;
        Ok(state.delegation_origins.contains_key(&id))
    }).await else {
        crate::commands::log_backend("warn", "[task_manager] Origin unavailable, preserving report");
        return;
    };
    if managed {
        crate::commands::chat::task_return::wake(app, conv_iri.to_owned());
        return;
    }
    // Older delegations have no attributable human request. Never use a
    // different turn for synthesis or expose a truncated report.
    let message = legacy_task_link(task_iri, status);
    match crate::commands::chat_storage::create_delegated_result_message(
        &executor, conv_iri, task_iri, run, status, &message
    ).await {
        Ok(Some(_)) => {
            app.emit("chat-message-added", serde_json::json!({ "conversationId": conv_iri })).ok();
        }
        Ok(None) => {}
        Err(error) => {
            crate::commands::log_backend("error", &format!("[task_manager] Failed to deliver result: {error}"));
        }
    }
}

// @story foundation:UserStory_1775854098404
// @ac foundation:AcceptanceCriterion_1780672136371
pub fn check_and_recur(conn: &mut rusqlite::Connection, task_iri: &str) {
    use crate::eavto::{store, Object, Triple};

    if get_iri_property(conn, task_iri, "foundation:hasStatus")
        .ok().flatten().as_deref() != Some("foundation:Completed") {
        return;
    }

    if get_iri_property(conn, task_iri, "foundation:nextTask")
        .unwrap_or(None)
        .is_some()
    {
        return;
    }

    let snapshot = match crate::owl::current_snapshot_tx(conn) { Ok(tx) => tx, Err(_) => return };
    let result = crate::eavto::query::first_by_entity_predicate_as_of(
        conn, task_iri, "foundation:result", snapshot,
    ).ok().flatten();
    let Some(result) = result.filter(|r| r.object.as_literal().is_some_and(|v| !v.trim().is_empty())) else {
        return;
    };
    // An explicitly rerun task may still have a result from an earlier run.
    let started = crate::eavto::query::first_by_entity_predicate_as_of(
        conn, task_iri, "foundation:startedAt", snapshot,
    ).ok().flatten();
    if started.is_some_and(|s| result.tx <= s.tx) { return; }

    let rrule_str =
        match get_literal_property(conn, task_iri, "foundation:recurrence").unwrap_or(None) {
            Some(r) => r,
            None => return,
        };

    let rrule = match super::recurrence::parse_rrule(&rrule_str) {
        Some(r) => r,
        None => {
            crate::commands::log_backend(
                "warn",
                &format!("[recurrence] invalid RRULE for {}: {}", task_iri, rrule_str),
            );
            return;
        }
    };

    let now = chrono::Utc::now().naive_utc();
    let next_dt = match super::recurrence::next_occurrence(&rrule, now) {
        Some(dt) => dt,
        None => {
            crate::commands::log_backend(
                "error",
                &format!("[recurrence] could not compute next date for {}", task_iri),
            );
            return;
        }
    };
    let next_iso = next_dt.format("%Y-%m-%dT%H:%M:%SZ").to_string();

    let label = get_literal_property(conn, task_iri, "rdfs:label")
        .unwrap_or(None)
        .unwrap_or_default();
    let comment = get_literal_property(conn, task_iri, "rdfs:comment")
        .unwrap_or(None)
        .unwrap_or_default();
    let assignee = get_iri_property(conn, task_iri, "foundation:assignee").unwrap_or(None);

    let new_iri = format!("foundation:Task_{}", chrono::Utc::now().timestamp_millis());

    let mut triples = vec![
        Triple::new(
            &new_iri,
            "rdf:type",
            Object::Iri("foundation:Task".to_string()),
        ),
        Triple::new(
            &new_iri,
            "rdfs:label",
            Object::Literal {
                value: label,
                datatype: Some("xsd:string".to_string()),
                language: None,
            },
        ),
        Triple::new(
            &new_iri,
            "foundation:recurrence",
            Object::Literal {
                value: rrule_str.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            },
        ),
        Triple::new(
            &new_iri,
            "foundation:scheduledAt",
            Object::Literal {
                value: next_iso.clone(),
                datatype: Some("xsd:dateTime".to_string()),
                language: None,
            },
        ),
    ];
    if !comment.is_empty() {
        triples.push(Triple::new(
            &new_iri,
            "rdfs:comment",
            Object::Literal {
                value: comment,
                datatype: Some("xsd:string".to_string()),
                language: None,
            },
        ));
    }
    if let Some(a) = assignee {
        triples.push(Triple::new(&new_iri, "foundation:assignee", Object::Iri(a)));
    }

    // Predicates already set above or that must NOT carry over (instance-specific state).
    const SKIP: &[&str] = &[
        "rdf:type",
        "rdfs:label",
        "rdfs:comment",
        "foundation:recurrence",
        "foundation:scheduledAt",
        "foundation:assignee",
        "foundation:result",
        "foundation:nextTask",
        "foundation:hasStatus",
        "foundation:lastUpdatedAt",
        "foundation:startedAt",
    ];
    // Copy all remaining properties so delegatedFromConversation, aiBehaviorRules,
    // dueDate, relatedTo, and any future task-level config survive every recurrence cycle.
    if let Ok(all) = crate::eavto::query::get_by_entity(conn, task_iri) {
        for t in all.triples {
            if !SKIP.contains(&t.predicate.as_str()) {
                triples.push(Triple::new(&new_iri, t.predicate, t.object));
            }
        }
    }

    // Create the successor and its link atomically. A failed link must not
    // leave an unlinked successor that the next event could create again.
    let create_next = |conn: &mut rusqlite::Connection| -> Result<()> {
        store::assert_triples(conn, &triples, "recurrence").map_err(|e| e.to_string())?;
        crate::owl::replace_all_property_iris(
            conn, task_iri, "foundation:nextTask", &[&new_iri], "recurrence",
        ).map_err(|e| e.to_string())
    };
    if let Err(e) = crate::owl::with_transaction(conn, create_next) {
        crate::commands::log_backend(
            "error",
            &format!("[recurrence] failed to create and link next task: {}", e),
        );
        return;
    }

    crate::commands::log_backend(
        "info",
        &format!(
            "[recurrence] created {} from {} ({})",
            new_iri, task_iri, next_iso
        ),
    );
}

pub fn listen_for_recurrence(app: AppHandle) {
    use tauri::Listener;

    app.clone().listen("entity-changed-internal", move |event| {
        let Some((entity_id, written_predicates)) = parse_payload(event.payload()) else {
            return;
        };
        // Either field may be written last. The check below requires both a
        // successful status and a fresh, nonblank result.
        if !written_predicates.iter().any(|p| p == "foundation:result" || p == "foundation:hasStatus") {
            return;
        }
        // The running task owns finalization. It schedules recurrence after
        // finishing, so an intermediate result or status cannot schedule it.
        if let Some(state) = app.try_state::<TaskExecutionState>() {
            if state.running.lock().unwrap_or_else(|e| e.into_inner()).contains(&entity_id) {
                return;
            }
        }
        // Per-task lock: at most one in-flight recurrence check per IRI. Without this,
        // back-to-back internal signals can race past the nextTask guard before the
        // first recurrence transaction commits, producing duplicate next tasks.
        if let Some(state) = app.try_state::<TaskExecutionState>() {
            let mut recurring = state.recurring.lock().unwrap_or_else(|e| e.into_inner());
            if !recurring.insert(entity_id.clone()) {
                return;
            }
        }
        let app2 = app.clone();
        let entity_for_cleanup = entity_id.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(executor) = app2.try_state::<DbExecutor>() {
                let entity = entity_id.clone();
                let should_recur = executor
                    .read(move |conn| {
                        if !crate::owl::is_instance_of(conn, &entity, "foundation:Task") {
                            return Ok(false);
                        }
                        if get_iri_property(conn, &entity, "foundation:hasStatus")
                            .map_err(|e| e.to_string())?.as_deref() != Some("foundation:Completed") {
                            return Ok(false);
                        }
                        Ok(get_literal_property(conn, &entity, "foundation:result")
                            .map_err(|e| e.to_string())?
                            .is_some())
                    })
                    .await
                    .unwrap_or(false);

                if should_recur {
                    let entity2 = entity_id.clone();
                    let _ = executor
                        .write(move |conn| {
                            check_and_recur(conn, &entity2);
                            Ok(String::new())
                        })
                        .await;
                }
            }
            if let Some(state) = app2.try_state::<TaskExecutionState>() {
                let mut r = state.recurring.lock().unwrap_or_else(|e| e.into_inner());
                r.remove(&entity_for_cleanup);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::eavto::{store, Object, Triple};

    fn insert(conn: &mut rusqlite::Connection, triples: &[Triple]) {
        store::assert_triples(conn, triples, "test").expect("Failed to insert triples");
    }

    fn task_triples(task_iri: &str, agent_iri: Option<&str>) -> Vec<Triple> {
        let mut t = vec![
            Triple::new(
                task_iri,
                "rdf:type",
                Object::Iri("foundation:Task".to_string()),
            ),
            Triple::new(
                task_iri,
                "rdfs:label",
                Object::Literal {
                    value: "Test Task".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            ),
            Triple::new(
                task_iri,
                "foundation:hasStatus",
                Object::Iri("foundation:Pending".to_string()),
            ),
        ];
        if let Some(a) = agent_iri {
            t.push(Triple::new(
                task_iri,
                "foundation:assignee",
                Object::Iri(a.to_string()),
            ));
        }
        t
    }

    pub(super) fn result_fixture() -> rusqlite::Connection {
        let mut conn = setup_test_db();
        let iri = |s: &str| Object::Iri(s.to_string());
        insert(&mut conn, &[
            Triple::new("foundation:result", "rdf:type", iri("owl:DatatypeProperty")),
            Triple::new("foundation:result", "rdfs:range", iri("xsd:string")),
            Triple::new("foundation:result", "rdfs:domain", iri("foundation:Task")),
            Triple::new("foundation:hasStatus", "rdf:type", iri("owl:ObjectProperty")),
            Triple::new("foundation:Completed", "rdf:type", iri("foundation:Status")),
            Triple::new("foundation:Rejected", "rdf:type", iri("foundation:Status")),
        ]);
        insert(&mut conn, &task_triples("test:task", None));
        conn
    }

    #[test]
    fn task_result_does_not_turn_cancelled_into_rejected_or_completed() {
        let mut db = result_fixture();
        let task = "test:task";
        let start = crate::owl::current_snapshot_tx(&db).unwrap();
        insert(&mut db, &[Triple::new(CANCELLED, "rdf:type", Object::Iri("foundation:Status".into()))]);
        set_status(&mut db, task, CANCELLED).unwrap();
        let (_, status) = finalize_task_result(&mut db,task,start,"unverified",Some("cancelled")).unwrap();
        assert_eq!(status, CANCELLED);
        assert!(get_literal_property(&db,task,"foundation:result").unwrap().is_none());
        assert!(!is_task_ready(&db,task).unwrap());
    }

    #[test]
    fn task_result_requires_a_fresh_nonblank_value_for_this_task() {
        let mut conn = result_fixture();
        set_result(&mut conn, "test:task", "old result").unwrap();
        let start = crate::owl::current_snapshot_tx(&conn).unwrap();
        set_result(&mut conn, "test:other", "other result").unwrap_err();
        let (reason, status) = finalize_task_result(&mut conn, "test:task", start, "No access", None).unwrap();
        assert_eq!(status, "foundation:Rejected");
        assert!(reason.contains("No access"));
        assert_eq!(get_literal_property(&conn, "test:task", "foundation:result").unwrap().as_deref(), Some(reason.as_str()));
    }

    // @bug foundation:Bug_1798643381066
    #[test]
    fn delegated_partial_literal_is_not_a_completion_receipt() {
        let mut db = result_fixture();
        let id = "test:task";
        insert(&mut db, &[Triple::new(id,"foundation:delegatedFromConversation", Object::Iri("test:origin".into()))]);
        let start = crate::owl::current_snapshot_tx(&db).unwrap();
        set_result(&mut db, id, "Definitions created. No instances or values verified.").unwrap();
        let (_, status) = finalize_task_result(&mut db, id, start, "", None).unwrap();
        assert_ne!(status, "foundation:Completed");
        assert!(get_literal_property(&db,id,"foundation:result").unwrap().unwrap().contains("Definitions created"));
    }

    #[test]
    fn delegated_cancel_or_newer_assignment_wins_over_the_terminal_report() {
        let task = "test:task";
        for cancelled in [true, false] {
            let mut db = result_fixture();
            insert(&mut db, &[
                Triple::new(CANCELLED, "rdf:type", Object::Iri("foundation:Status".into())),
                Triple::new("foundation:InProgress", "rdf:type", Object::Iri("foundation:Status".into())),
            ]);
            set_status(&mut db, task, "foundation:InProgress").unwrap();
            let start = crate::owl::current_snapshot_tx(&db).unwrap();
            let report = parse_task_report(r#"{"status":"completed","result":"Old work"}"#).unwrap();
            if cancelled {
                set_status(&mut db, task, CANCELLED).unwrap();
            } else {
                insert(&mut db, &[Triple::new(task, "foundation:startedAt", Object::Literal {
                    value: "2026-10-10T01:00:00Z".into(), datatype: Some("xsd:dateTime".into()), language: None,
                })]);
            }
            assert!(delegated_report::active(&db, task, start).is_err());
            let outcome = commit_outcome(&mut db, task, start, true, Some(&report), "", None).unwrap();
            assert_eq!(outcome.map(|(_, s)| s), cancelled.then(|| CANCELLED.to_owned()));
            assert!(get_literal_property(&db, task, "foundation:result").unwrap().is_none());
            let status = get_iri_property(&db, task, "foundation:hasStatus").unwrap().unwrap();
            assert_eq!(status, if cancelled { CANCELLED } else { "foundation:InProgress" });
        }
    }

    #[test]
    fn delegated_report_cannot_replace_a_concurrent_result() {
        let mut db = result_fixture();
        let task = "test:task";
        let start = crate::owl::current_snapshot_tx(&db).unwrap();
        set_result(&mut db, task, "New result").unwrap();
        let old = parse_task_report(r#"{"status":"completed","result":"Old result"}"#).unwrap();
        assert!(commit_outcome(&mut db, task, start, true, Some(&old), "", None).unwrap().is_none());
        assert_eq!(get_literal_property(&db, task, "foundation:result").unwrap().as_deref(), Some("New result"));
    }

    #[test]
    fn task_result_preserves_success_and_explicit_inability() {
        let mut conn = result_fixture();
        let start = crate::owl::current_snapshot_tx(&conn).unwrap();
        set_result(&mut conn, "test:task", "verified").unwrap();
        let (result, status) = finalize_task_result(&mut conn, "test:task", start, "", None).unwrap();
        assert_eq!((result.as_str(), status.as_str()), ("verified", "foundation:Completed"));

        let start = crate::owl::current_snapshot_tx(&conn).unwrap();
        set_result(&mut conn, "test:task", "Unavailable: missing evidence").unwrap();
        set_status(&mut conn, "test:task", "foundation:Rejected").unwrap();
        let (result, status) = finalize_task_result(&mut conn, "test:task", start, "", None).unwrap();
        assert_eq!((result.as_str(), status.as_str()), ("Unavailable: missing evidence", "foundation:Rejected"));
    }

    #[test]
    fn blank_result_and_provider_error_are_terminal() {
        let mut conn = result_fixture();
        let start = crate::owl::current_snapshot_tx(&conn).unwrap();
        set_result(&mut conn, "test:task", "  ").unwrap();
        let (_, status) = finalize_task_result(&mut conn, "test:task", start, "No evidence", None).unwrap();
        assert_eq!(status, "foundation:Rejected");
        let start = crate::owl::current_snapshot_tx(&conn).unwrap();
        let (result, status) = finalize_task_result(&mut conn, "test:task", start, "", Some("provider failed")).unwrap();
        assert!(result.contains("provider failed"));
        assert_eq!(status, "foundation:Rejected");
    }

    #[test]
    fn delegated_task_without_result_preserves_report_and_does_not_complete() {
        assert!(parse_task_report("  ").is_err());
        assert!(parse_task_report("Missing source").is_err());
        assert!(parse_task_report(r#"{"status":"completed","result":" "}"#).is_err());
        let mut conn = result_fixture();
        let start = crate::owl::current_snapshot_tx(&conn).unwrap();
        let (result, status) = finalize_task_result(
            &mut conn, "test:task", start,
            "The source schema is unavailable, so migration could not be verified.", None,
        ).unwrap();
        assert_eq!(status, "foundation:Rejected");
        assert!(result.contains("source schema is unavailable"));
        assert_eq!(get_literal_property(&conn, "test:task", "foundation:result").unwrap().as_deref(), Some(result.as_str()));
    }

    #[test]
    fn explicit_report_writes_the_current_attempt_once_and_preserves_later_results() {
        let mut conn = result_fixture();
        let run = crate::owl::current_snapshot_tx(&conn).unwrap();
        let report = parse_task_report(r#"{"status":"completed","result":"Verified report."}"#).unwrap();
        store_task_report(&mut conn, "test:task", run, &report).unwrap();
        assert_eq!(finalize_task_result(&mut conn, "test:task", run, "", None).unwrap(),
            ("Verified report.".into(), "foundation:Completed".into()));
        let late = parse_task_report(r#"{"status":"rejected","result":"Older failure."}"#).unwrap();
        store_task_report(&mut conn, "test:task", run, &late).unwrap();
        assert_eq!(get_literal_property(&conn, "test:task", "foundation:result").unwrap().as_deref(),
            Some("Verified report."));
        let retry = crate::owl::current_snapshot_tx(&conn).unwrap();
        store_task_report(&mut conn, "test:task", retry, &late).unwrap();
        assert_eq!(finalize_task_result(&mut conn, "test:task", retry, "", None).unwrap(),
            ("Older failure.".into(), "foundation:Rejected".into()));
    }

    #[test]
    fn finalizer_submits_one_typed_report_and_rejects_other_actions() {
        let response = |name: &str, args: serde_json::Value| crate::ai::GenerateResponse {
            content: String::new(),
            tool_calls: vec![crate::ai::ToolCall {
                id: "fixture-report".into(), name: name.into(), input: args,
            }],
            thinking_blocks: vec![], stop_reason: Some("tool_use".into()),
            usage: None, model_used: None,
        };
        let payload = serde_json::json!({"status":"completed","result":"Verified findings and gaps."});
        let tool = task_report_tool();
        assert_eq!(tool.name, SUBMIT_TASK_REPORT);
        assert_eq!(tool.input_schema["required"], serde_json::json!(["status","result"]));
        let submitted = task_report_from_response(response(SUBMIT_TASK_REPORT, payload.clone())).unwrap();
        assert!(matches!(submitted.status, ReportStatus::Completed));
        assert_eq!(submitted.result, "Verified findings and gaps.");
        assert_eq!(task_report_from_response(response("replace_property_values", payload.clone())).unwrap_err(),
            "unexpected_report_tool_calls");
        assert_eq!(task_report_from_response(response(SUBMIT_TASK_REPORT,
            serde_json::json!({"status":"completed","result":" "}))).unwrap_err(), "empty_report_result");
        let mut duplicate = response(SUBMIT_TASK_REPORT, payload);
        duplicate.tool_calls.push(duplicate.tool_calls[0].clone());
        assert_eq!(task_report_from_response(duplicate).unwrap_err(), "unexpected_report_tool_calls");
        assert!(matches!(parse_task_report(r#"```json
{"status":"rejected","result":"Missing source."}
```"#).unwrap().status, ReportStatus::Rejected));
        assert_eq!(parse_task_report("Unstructured report.").unwrap_err(), "malformed_report_json");
    }

    #[test]
    fn test_set_started_at_persists_datetime() {
        let mut conn = setup_test_db();
        insert(
            &mut conn,
            &[
                Triple::new(
                    "foundation:startedAt",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".to_string()),
                ),
                Triple::new(
                    "foundation:startedAt",
                    "rdfs:range",
                    Object::Iri("xsd:dateTime".to_string()),
                ),
                Triple::new(
                    "foundation:startedAt",
                    "rdfs:domain",
                    Object::Iri("foundation:Task".to_string()),
                ),
            ],
        );
        insert(
            &mut conn,
            &task_triples("foundation:Task_test1", Some("foundation:Agent1")),
        );

        set_started_at(&mut conn, "foundation:Task_test1").expect("set_started_at should succeed");

        let started =
            get_literal_property(&conn, "foundation:Task_test1", "foundation:startedAt").unwrap();
        assert!(
            started.is_some(),
            "must have startedAt after set_started_at"
        );
    }

    #[test]
    fn test_execute_task_requires_assignee() {
        let mut conn = setup_test_db();
        insert(&mut conn, &task_triples("foundation:Task_noagent", None));

        let result =
            get_iri_property(&conn, "foundation:Task_noagent", "foundation:assignee").unwrap();
        assert!(result.is_none(), "task without assignee must return None");
    }

    fn task_with_result(task_iri: &str) -> Vec<Triple> {
        vec![
            Triple::new(
                task_iri,
                "rdf:type",
                Object::Iri("foundation:Task".to_string()),
            ),
            Triple::new(
                task_iri,
                "rdfs:label",
                Object::Literal {
                    value: task_iri.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            ),
            Triple::new(
                task_iri,
                "foundation:result",
                Object::Literal {
                    value: "completed result".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            ),
        ]
    }

    #[test]
    fn task_without_recurrence_does_not_create_new_task() {
        let mut conn = setup_test_db();
        insert(&mut conn, &task_with_result("foundation:Task_norec"));

        check_and_recur(&mut conn, "foundation:Task_norec");

        let next = get_iri_property(&conn, "foundation:Task_norec", "foundation:nextTask").unwrap();
        assert!(
            next.is_none(),
            "without recurrence it must not create nextTask"
        );
    }

    #[test]
    fn completed_recurring_task_creates_new_pending_task() {
        let mut conn = setup_test_db();
        insert(
            &mut conn,
            &[
                Triple::new(
                    "foundation:Task_rec1",
                    "rdf:type",
                    Object::Iri("foundation:Task".to_string()),
                ),
                Triple::new(
                    "foundation:Task_rec1",
                    "rdfs:label",
                    Object::Literal {
                        value: "Weekly meeting".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_rec1",
                    "foundation:result",
                    Object::Literal {
                        value: "completed".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_rec1",
                    "foundation:hasStatus",
                    Object::Iri("foundation:Completed".into()),
                ),
                Triple::new(
                    "foundation:Task_rec1",
                    "foundation:recurrence",
                    Object::Literal {
                        value: "FREQ=DAILY;INTERVAL=1".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
            ],
        );

        check_and_recur(&mut conn, "foundation:Task_rec1");

        let next_iri =
            get_iri_property(&conn, "foundation:Task_rec1", "foundation:nextTask").unwrap();
        assert!(next_iri.is_some(), "must have created nextTask");
        let new_task = next_iri.unwrap();
        let result = get_literal_property(&conn, &new_task, "foundation:result").unwrap();
        assert!(result.is_none(), "new task must not have a result yet");
        let started = get_literal_property(&conn, &new_task, "foundation:startedAt").unwrap();
        assert!(started.is_none(), "new task must not have startedAt yet");
        let label = get_literal_property(&conn, &new_task, "rdfs:label").unwrap();
        assert_eq!(
            label.as_deref(),
            Some("Weekly meeting"),
            "must preserve the label"
        );
    }

    // @ac foundation:AcceptanceCriterion_1798510956797
    #[tokio::test]
    async fn coordination_child_returns_only_to_parent_and_parent_receipt_survives_topic_change() {
        use crate::ai::functions::delegation::{self, TaskDelegation};
        use crate::commands::{chat::focus, chat_storage::create_delegated_result_message};
        use serde_json::json;
        const C: &str = "test:conversation";
        let mut conn = delegation::fixture();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("foundation:result", "rdf:type", "owl:DatatypeProperty"),
                iri("foundation:result", "rdfs:range", "xsd:string"),
                iri("foundation:result", "rdfs:domain", "foundation:Task"),
                iri("foundation:Completed", "rdf:type", "foundation:Status"),
                iri("foundation:Task","foundation:allowedStatus","foundation:InProgress"),
                iri("foundation:Task","foundation:allowedStatus","foundation:Completed"),
                iri("foundation:relatedTo", "rdf:type", "owl:ObjectProperty"),
                iri("foundation:relatedTo", "rdfs:domain", "owl:Thing"),
                iri("foundation:relatedTo", "rdfs:range", "owl:Thing"),
                iri("test:b", "rdf:type", "foundation:Objective"),
                iri("test:b", "foundation:hasStatus", "foundation:InProgress"),
                iri("test:analyst", "rdf:type", "foundation:SoftwareAgent"),
                iri(
                    "test:analyst",
                    "foundation:hasStatus",
                    "foundation:Status_1773183515321",
                ),
                iri(
                    "test:analyst",
                    "foundation:delegates",
                    "test:widget-designer",
                ),
                iri(
                    "test:widget-designer",
                    "foundation:delegates",
                    "test:analyst",
                ),
            ],
            "test",
        ).unwrap();
        let dispatch = json!({"agent_iri":"test:analyst","objective_iri":"test:objective","instruction":"Review synthetic metrics","expected_result":"Coverage and sources"});
        let request = |db: &mut rusqlite::Connection| {
            let sent = delegation::create(db, C, "test:assistant", "test:user", &dispatch, None);
            assert!(sent.success, "{:?}", sent.error);
            sent.result
                .unwrap()["results"][0]["iri"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let parent = request(&mut conn);
        assert!(is_task_ready(&conn, &parent).unwrap());
        let capability = TaskDelegation::load(&conn, &parent, "test:analyst")
            .unwrap()
            .unwrap();
        let part = json!({"agent_iri":"test:widget-designer","instruction":"Show only metric test:coverage","expected_result":"Reference and gaps","reason":"Exibir cobertura"});
        let subtask = |db: &mut rusqlite::Connection| {
            let sent = capability.create(db, &part, None);
            assert!(sent.success, "{:?}", sent.error);
            sent.result.unwrap()["results"][0]["iri"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let child = subtask(&mut conn);
        assert!(is_task_ready(&conn, &child).unwrap());
        assert!(TaskDelegation::load(&conn, &child, "test:widget-designer")
            .unwrap()
            .is_none());
        let instruction = task_instruction(&conn, &child).unwrap();
        assert!(
            instruction.contains("test:coverage") && !instruction.contains("Review synthetic metrics")
        );
        let mut state = focus::load(&conn, C).unwrap();
        assert_eq!(state.delegation_origins[&parent].user_message, "test:user");
        state.objectives.push(focus::FocusObjective {
            id: "test:b".into(),
            title: "B".into(),
            status: "active".into(),
            summary: String::new(),
            parent_iri: None,
        });
        state.last_focus = vec!["test:b".into()];
        focus::save(&mut conn, C, &state).unwrap();
        assert_eq!(request(&mut conn), parent);
        assert_eq!(subtask(&mut conn), child);
        let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        let detail = format!(
            "test:widget • Cobertura parcial. Lacuna em B.\n{}",
            "á💡".repeat(800)
        );
        set_result(&mut conn, &child, &detail).unwrap();
        finalize_task_result(&mut conn, &child, tx, "", None).unwrap();
        assert!(!is_task_ready(&conn, &child).unwrap());
        let (status, Some(report)) = super::super::task_delegation::read_outcome(&conn, &child)
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(status, "foundation:Completed");
        capability
            .verify_return(&conn, &child, "test:widget-designer")
            .unwrap();
        let (preview, more) = delegation::result_preview(&report);
        assert!(more && preview.len() <= 2048 && detail.starts_with(preview));
        assert!(preview.contains("test:widget"));
        assert_eq!(report, detail);
        assert!(focus::load(&conn, C).unwrap().task_receipts.is_empty());
        let edge = iri(
            "test:analyst",
            "foundation:delegates",
            "test:widget-designer",
        );
        store::retract_triples(&mut conn, &[edge], "test").unwrap();
        assert!(capability
            .verify_return(&conn, &child, "test:widget-designer")
            .is_err());
        let start = crate::owl::current_snapshot_tx(&conn).unwrap();
        set_result(&mut conn, &parent, &detail).unwrap();
        let (result, status) = finalize_task_result(&mut conn, &parent, start, "", None).unwrap();
        let summary = legacy_task_link(&parent, &status);
        assert!(summary.contains(&parent) && !summary.contains("Trecho") && summary.len() < 200);
        assert_eq!(detail, result);
        let executor = DbExecutor::new_in_memory(conn);
        let receipt = create_delegated_result_message(&executor, C, &parent, start, &status, &summary)
            .await
            .unwrap()
            .unwrap();
        assert!(
            create_delegated_result_message(&executor, C, &parent, start, &status, &summary)
                .await
                .unwrap()
                .is_none()
        );
        // DbExecutor::new_in_memory has independent empty read connections.
        // Inspect the committed test state on its sole stateful connection.
        executor
            .write(move |conn| {
                let state = focus::load(conn, C).unwrap();
                assert_eq!(state.task_receipts.len(), 1);
                assert_eq!(state.links[&receipt], ["test:objective"]);
                assert_eq!(state.last_focus, ["test:b"]);
                assert_eq!(
                    get_literal_property(conn, &parent, "foundation:result")
                        .unwrap()
                        .unwrap(),
                    detail
                );
                Ok(String::new())
            })
            .await
            .unwrap();
    }

    #[test]
    fn coordination_task_uses_its_own_model_and_smaller_agent_preference() {
        use crate::ai::{AiProvider, local::{splash, LocalProvider}};
        let provider = AiProvider::Local(LocalProvider::new(format!("/fixture/{}", splash::QWEN)));
        assert_eq!(task_context_window(&provider, 80_000), 32_768);
        assert_eq!(task_context_window(&provider, 12_000), 12_000);
    }

    #[test]
    fn legacy_return_links_the_task_without_displaying_a_raw_report() {
        let msg = legacy_task_link("foundation:Task_123", "foundation:Completed");
        assert!(msg.contains("Resultado disponível"));
        assert!(!legacy_task_link("foundation:Task_123", "foundation:Rejected").contains("Resultado disponível"));
        assert!(msg.contains("foundation:Task_123"));
    }

    #[test]
    fn task_without_delegated_from_conversation_has_no_conv_iri() {
        let mut conn = setup_test_db();
        insert(
            &mut conn,
            &task_triples("foundation:Task_nodelegation", Some("foundation:Agent1")),
        );

        let conv_iri = get_iri_property(
            &conn,
            "foundation:Task_nodelegation",
            "foundation:delegatedFromConversation",
        )
        .unwrap();
        assert!(
            conv_iri.is_none(),
            "task without delegatedFromConversation must return None"
        );
    }

    #[test]
    fn task_with_delegated_from_conversation_has_conv_iri() {
        let mut conn = setup_test_db();
        let mut triples = task_triples("foundation:Task_delegated", Some("foundation:Agent1"));
        triples.push(Triple::new(
            "foundation:Task_delegated",
            "foundation:delegatedFromConversation",
            Object::Iri("foundation:AIConversation_test".to_string()),
        ));
        insert(&mut conn, &triples);

        let conv_iri = get_iri_property(
            &conn,
            "foundation:Task_delegated",
            "foundation:delegatedFromConversation",
        )
        .unwrap();
        assert_eq!(conv_iri.as_deref(), Some("foundation:AIConversation_test"));
    }

    #[test]
    fn idempotency_check_and_recur_twice() {
        let mut conn = setup_test_db();
        insert(
            &mut conn,
            &[
                Triple::new(
                    "foundation:Task_rec2",
                    "rdf:type",
                    Object::Iri("foundation:Task".to_string()),
                ),
                Triple::new(
                    "foundation:Task_rec2",
                    "rdfs:label",
                    Object::Literal {
                        value: "Recurring task".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_rec2",
                    "foundation:result",
                    Object::Literal {
                        value: "completed".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_rec2",
                    "foundation:hasStatus",
                    Object::Iri("foundation:Completed".into()),
                ),
                Triple::new(
                    "foundation:Task_rec2",
                    "foundation:recurrence",
                    Object::Literal {
                        value: "FREQ=DAILY;INTERVAL=1".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
            ],
        );

        check_and_recur(&mut conn, "foundation:Task_rec2");
        check_and_recur(&mut conn, "foundation:Task_rec2");

        let result = crate::eavto::query::get_by_entity_predicate(
            &conn,
            "foundation:Task_rec2",
            "foundation:nextTask",
        )
        .unwrap();
        let active: Vec<_> = result.triples.iter().filter(|t| !t.retracted).collect();
        assert_eq!(
            active.len(),
            1,
            "there must be exactly one nextTask, no duplicates"
        );
    }

    #[test]
    fn recurrence_copies_delegated_from_conversation_and_other_props() {
        let mut conn = setup_test_db();
        insert(
            &mut conn,
            &[
                Triple::new(
                    "foundation:Task_fullcopy",
                    "rdf:type",
                    Object::Iri("foundation:Task".to_string()),
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "rdfs:label",
                    Object::Literal {
                        value: "Email triage".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "foundation:result",
                    Object::Literal {
                        value: "completed".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "foundation:hasStatus",
                    Object::Iri("foundation:Completed".into()),
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "foundation:recurrence",
                    Object::Literal {
                        value: "FREQ=HOURLY;INTERVAL=1".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "foundation:delegatedFromConversation",
                    Object::Iri("foundation:Conv_test".to_string()),
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "foundation:aiBehaviorRules",
                    Object::Literal {
                        value: "Process only unread emails.".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "foundation:dueDate",
                    Object::Literal {
                        value: "2026-12-31T23:59:59Z".to_string(),
                        datatype: Some("xsd:dateTime".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Task_fullcopy",
                    "foundation:relatedTo",
                    Object::Iri("foundation:Process_email".to_string()),
                ),
            ],
        );

        check_and_recur(&mut conn, "foundation:Task_fullcopy");

        let next_iri = get_iri_property(&conn, "foundation:Task_fullcopy", "foundation:nextTask")
            .unwrap()
            .expect("must have created nextTask");

        let conv =
            get_iri_property(&conn, &next_iri, "foundation:delegatedFromConversation").unwrap();
        assert_eq!(
            conv.as_deref(),
            Some("foundation:Conv_test"),
            "delegatedFromConversation must be copied"
        );

        let rules = get_literal_property(&conn, &next_iri, "foundation:aiBehaviorRules").unwrap();
        assert!(rules.is_some(), "aiBehaviorRules must be copied");

        let due = get_literal_property(&conn, &next_iri, "foundation:dueDate").unwrap();
        assert!(due.is_some(), "dueDate must be copied");

        let related = get_iri_property(&conn, &next_iri, "foundation:relatedTo").unwrap();
        assert_eq!(
            related.as_deref(),
            Some("foundation:Process_email"),
            "relatedTo must be copied"
        );

        let result = get_literal_property(&conn, &next_iri, "foundation:result").unwrap();
        assert!(
            result.is_none(),
            "result must not be copied to the new task"
        );
    }
}

#[cfg(test)]
mod recurrence_contract_matrix {
    use super::*;
    use crate::eavto::{store, Object, Triple};

    fn literal(value: &str) -> Object {
        Object::Literal { value: value.into(), datatype: Some("xsd:string".into()), language: None }
    }

    #[test]
    fn execution_claim_is_exclusive_and_released() {
        use std::sync::{Arc, Barrier};
        let state = Arc::new(TaskExecutionState::new());
        let barrier = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8).map(|_| {
            let state = state.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                state.try_claim("test:task")
            })
        }).collect();
        let winners = workers.into_iter().map(|w| w.join().unwrap()).filter(|won| *won).count();
        assert_eq!(winners, 1);
        assert!(state.try_claim("test:other"));
        state.release("test:task");
        assert!(state.try_claim("test:task"));
    }

    #[test]
    fn diagnostic_and_old_results_never_schedule_recurrence() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let task = "test:FailedTask";
        let iri = |v: &str| Object::Iri(v.into());
        store::assert_triples(&mut conn, &[
            Triple::new(task, "rdf:type", iri("foundation:Task")),
            Triple::new(task, "foundation:hasStatus", iri("foundation:InProgress")),
            Triple::new(task, "foundation:result", literal("diagnostic")),
            Triple::new(task, "foundation:startedAt", literal("later start")),
            Triple::new(task, "foundation:recurrence", literal("FREQ=DAILY")),
        ], "fixture").unwrap();
        check_and_recur(&mut conn, task);
        assert!(get_iri_property(&conn, task, "foundation:nextTask").unwrap().is_none());
        set_status(&mut conn, task, "foundation:Rejected").unwrap();
        check_and_recur(&mut conn, task);
        assert!(get_iri_property(&conn, task, "foundation:nextTask").unwrap().is_none());
        set_status(&mut conn, task, "foundation:Completed").unwrap();
        check_and_recur(&mut conn, task);
        assert!(get_iri_property(&conn, task, "foundation:nextTask").unwrap().is_none());
    }

    #[test]
    fn recurrence_contract_matrix() {
        for cancelled in [false, true] {
            for result_first in [false, true] {
                let mut conn = crate::eavto::test_helpers::setup_test_db();
                let task = "test:WeeklyTask";
                store::assert_triples(&mut conn, &[
                    Triple::new(task, "rdf:type", Object::Iri("foundation:Task".into())),
                    Triple::new(task, "rdfs:label", literal("Weekly fixture")),
                    Triple::new(task, "foundation:recurrence", literal("FREQ=WEEKLY;BYDAY=MO,WE,FR")),
                    Triple::new(task, "foundation:hasStatus", Object::Iri("foundation:Pending".into())),
                    Triple::new(task, "foundation:relatedTo", Object::Iri("test:Goal".into())),
                ], "fixture").unwrap();
                if cancelled {
                    set_status(&mut conn, task, "foundation:Cancelled").unwrap();
                    check_and_recur(&mut conn, task);
                    assert!(get_iri_property(&conn, task, "foundation:nextTask").unwrap().is_none());
                }
                let add_result = |conn: &mut rusqlite::Connection| {
                    store::assert_triples(conn, &[Triple::new(task, "foundation:result", literal("completed"))], "fixture").unwrap();
                };
                if result_first { add_result(&mut conn); }
                set_status(&mut conn, task, "foundation:Completed").unwrap();
                if !result_first {
                    check_and_recur(&mut conn, task);
                    assert!(get_iri_property(&conn, task, "foundation:nextTask").unwrap().is_none());
                    add_result(&mut conn);
                }
                check_and_recur(&mut conn, task);
                let next = get_iri_property(&conn, task, "foundation:nextTask").unwrap().expect("next task");
                let date = get_literal_property(&conn, &next, "foundation:scheduledAt").unwrap().unwrap();
                use chrono::Datelike;
                let dt = chrono::DateTime::parse_from_rfc3339(&date).unwrap();
                assert!(matches!(dt.weekday(), chrono::Weekday::Mon | chrono::Weekday::Wed | chrono::Weekday::Fri));
                assert_eq!(get_iri_property(&conn, &next, "foundation:relatedTo").unwrap().as_deref(), Some("test:Goal"));
                assert!(get_literal_property(&conn, &next, "foundation:result").unwrap().is_none());
                assert_eq!(get_literal_property(&conn, task, "foundation:result").unwrap().as_deref(), Some("completed"));
                check_and_recur(&mut conn, task);
                assert_eq!(get_iri_property(&conn, task, "foundation:nextTask").unwrap().as_deref(), Some(next.as_str()));
                let links = crate::eavto::query::get_by_entity_predicate(&conn, task, "foundation:nextTask").unwrap();
                assert_eq!(links.triples.iter().filter(|t| !t.retracted).count(), 1);
            }
        }
    }
}
