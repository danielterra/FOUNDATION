mod raw_limit;
use chrono::Utc;
use futures_util::FutureExt;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, Runtime};

use crate::commands::log_backend;
use crate::eavto::query;
use crate::owl::{DbExecutor, Individual, Object};

static ACTIVE_DATASYNC_RAWS: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();

pub(crate) const DATASYNC_RAW_BUSY_ERROR: &str = "datasync_raw_already_processing";

pub(crate) struct DataSyncRawGuard(String);

pub(crate) fn try_acquire_datasync_raw_guard(iri: &str) -> Result<Option<DataSyncRawGuard>> {
    let mut active = ACTIVE_DATASYNC_RAWS.get_or_init(Default::default).lock()
        .map_err(|_| "DataSync RAW gate unavailable".to_string())?;
    if !active.insert(iri.to_string()) { return Ok(None); }
    Ok(Some(DataSyncRawGuard(iri.to_string())))
}
impl Drop for DataSyncRawGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = ACTIVE_DATASYNC_RAWS.get_or_init(Default::default).lock() {
            active.remove(&self.0);
        }
    }
}

pub struct ActiveExecutions(Arc<Mutex<HashSet<String>>>);

impl ActiveExecutions {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(HashSet::new())))
    }

    fn insert(&self, iri: &str) {
        if let Ok(mut set) = self.0.lock() {
            set.insert(iri.to_string());
        }
    }

    fn remove(&self, iri: &str) {
        if let Ok(mut set) = self.0.lock() {
            set.remove(iri);
        }
    }

    fn contains(&self, iri: &str) -> bool {
        self.0.lock().map(|s| s.contains(iri)).unwrap_or(false)
    }
}

use super::context::reachable_from;
pub use super::context::{interpolate, ExecutionContext, FlowMap};
pub use super::template_render::interpolate_with_db;

type Result<T> = std::result::Result<T, String>;

/// Routing key injected into context when a SubProcess exits via a Segway.
/// The parent executor skips nodes until it reaches the one matching this IRI.
const SEGWAY_NEXT_KEY: &str = "__segwayNext";

fn load_flow_nodes(
    conn: &rusqlite::Connection,
    process_iri: &str,
) -> Result<(Vec<(String, String)>, FlowMap)> {
    let result = query::get_by_predicate_object(conn, "foundation:partOfProcess", process_iri)
        .map_err(|e| e.to_string())?;

    let mut node_meta: HashMap<String, String> = HashMap::new();
    let mut seq_flow_iris: Vec<String> = Vec::new();

    for triple in &result.triples {
        let node_iri = &triple.subject;
        let type_result = query::get_by_entity_predicate(conn, node_iri, "rdf:type")
            .map_err(|e| e.to_string())?;
        let node_type = type_result
            .triples
            .first()
            .and_then(|t| t.object.as_iri())
            .unwrap_or("foundation:automation_FlowNode")
            .to_string();

        if node_type == "foundation:automation_SequenceFlow" {
            seq_flow_iris.push(node_iri.to_string());
            continue;
        }

        node_meta.insert(node_iri.to_string(), node_type);
    }

    let mut adjacency: FlowMap = HashMap::new();
    for sf_iri in &seq_flow_iris {
        let source = query::get_by_entity_predicate(conn, sf_iri, "foundation:sourceRef")
            .map_err(|e| e.to_string())?
            .triples
            .first()
            .and_then(|t| t.object.as_iri())
            .map(|s| s.to_string());
        let target = query::get_by_entity_predicate(conn, sf_iri, "foundation:targetRef")
            .map_err(|e| e.to_string())?
            .triples
            .first()
            .and_then(|t| t.object.as_iri())
            .map(|s| s.to_string());
        let condition =
            query::get_by_entity_predicate(conn, sf_iri, "foundation:conditionExpression")
                .map_err(|e| e.to_string())?
                .triples
                .first()
                .and_then(|t| t.object.as_literal())
                .map(|s| s.to_string());
        if let (Some(src), Some(tgt)) = (source, target) {
            adjacency.entry(src).or_default().push((tgt, condition));
        }
    }

    let mut ordered: Vec<String> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();

    for iri in node_meta.keys() {
        if node_meta[iri].contains("StartEvent") {
            visited.insert(iri.clone());
            queue.push_back(iri.clone());
        }
    }

    while let Some(iri) = queue.pop_front() {
        ordered.push(iri.clone());
        if let Some(neighbors) = adjacency.get(&iri) {
            for (next, _) in neighbors {
                if node_meta.contains_key(next) && !visited.contains(next) {
                    visited.insert(next.clone());
                    queue.push_back(next.clone());
                }
            }
        }
    }

    for iri in node_meta.keys() {
        if !visited.contains(iri) {
            ordered.push(iri.clone());
        }
    }

    let ordered = topological_flow_node_order(ordered, &adjacency);
    let nodes = ordered
        .into_iter()
        .filter_map(|iri| node_meta.remove(&iri).map(|t| (iri, t)))
        .collect();

    Ok((nodes, adjacency))
}

/// Keep the start-event BFS order stable where nodes are independent, while
/// ensuring every predecessor runs before a merge/end node. A plain BFS can
/// put a default Gateway→End edge before a conditional Gateway→Task→End path;
/// execute_nodes would then return at End before reaching the selected task.
/// Cyclic graphs retain the original BFS order for the cyclic remainder.
fn topological_flow_node_order(node_order: Vec<String>, adjacency: &FlowMap) -> Vec<String> {
    let node_set: HashSet<String> = node_order.iter().cloned().collect();
    let mut indegree: HashMap<String, usize> =
        node_order.iter().map(|iri| (iri.clone(), 0)).collect();
    for source in &node_order {
        if let Some(outgoing) = adjacency.get(source) {
            for (target, _) in outgoing {
                if node_set.contains(target) {
                    *indegree.entry(target.clone()).or_default() += 1;
                }
            }
        }
    }

    let mut ready = VecDeque::new();
    for iri in &node_order {
        if indegree.get(iri).copied().unwrap_or_default() == 0 {
            ready.push_back(iri.clone());
        }
    }

    let mut ordered = Vec::with_capacity(node_order.len());
    let mut emitted = HashSet::new();
    while let Some(iri) = ready.pop_front() {
        if !emitted.insert(iri.clone()) {
            continue;
        }
        ordered.push(iri.clone());
        if let Some(outgoing) = adjacency.get(&iri) {
            for (target, _) in outgoing {
                if !node_set.contains(target) {
                    continue;
                }
                if let Some(degree) = indegree.get_mut(target) {
                    *degree = degree.saturating_sub(1);
                    if *degree == 0 {
                        ready.push_back(target.clone());
                    }
                }
            }
        }
    }

    if ordered.len() < node_order.len() {
        for iri in node_order {
            if emitted.insert(iri.clone()) {
                ordered.push(iri);
            }
        }
    }
    ordered
}

/// Returns the `segwayToNode` IRI for the Segway whose `segwayFromEndEvent` matches `end_event_iri`,
/// or None if no matching Segway exists on the SubProcess node.
fn resolve_segway(
    conn: &rusqlite::Connection,
    subprocess_iri: &str,
    end_event_iri: &str,
) -> Result<Option<String>> {
    let segway_result =
        query::get_by_entity_predicate(conn, subprocess_iri, "foundation:hasSegway")
            .map_err(|e| e.to_string())?;

    for triple in &segway_result.triples {
        let Some(segway_iri) = triple.object.as_iri() else {
            continue;
        };

        let from_event =
            query::get_by_entity_predicate(conn, segway_iri, "foundation:segwayFromEndEvent")
                .map_err(|e| e.to_string())?;
        let matches = from_event
            .triples
            .first()
            .and_then(|t| t.object.as_iri())
            .map(|iri| iri == end_event_iri)
            .unwrap_or(false);

        if matches {
            let to_node =
                query::get_by_entity_predicate(conn, segway_iri, "foundation:segwayToNode")
                    .map_err(|e| e.to_string())?;
            return Ok(to_node
                .triples
                .first()
                .and_then(|t| t.object.as_iri())
                .map(|s| s.to_string()));
        }
    }
    Ok(None)
}

/// Normalises a full type IRI to the bare task kind, stripping the `automation_` prefix.
fn normalize_node_type(full_type: &str) -> &str {
    let local = full_type
        .rsplit_once(':')
        .map(|(_, l)| l)
        .unwrap_or(full_type);
    local.strip_prefix("automation_").unwrap_or(local)
}

const STATUS_IN_PROGRESS: &str = "foundation:InProgress";
const STATUS_COMPLETED: &str = "foundation:Completed";
const STATUS_FAILED: &str = "foundation:Status_1772993026091";
const STATUS_CANCELLED: &str = "foundation:Status_1772570972069";

fn deterministic_execution_iri(idempotency_key: &str) -> String {
    format!(
        "foundation:WorkflowExecution_{}",
        crate::files::sha256_hex(idempotency_key.as_bytes()).trim_start_matches("sha256:")
    )
}

fn create_execution_record(
    conn: &mut rusqlite::Connection,
    process_iri: &str,
    execution_iri: Option<&str>,
) -> Result<String> {
    let now_ms = Utc::now().timestamp_millis();
    let exec_iri = execution_iri
        .map(str::to_string)
        .unwrap_or_else(|| format!("foundation:WorkflowExecution_{}", now_ms));
    let process_label = crate::owl::get_literal_property(conn, process_iri, "rdfs:label")
        .ok()
        .flatten()
        .unwrap_or_else(|| process_iri.to_string());
    let exec_label = format!("Execution: {}", process_label);
    let ind = Individual::new(&exec_iri);
    ind.assert(
        conn,
        "foundation:WorkflowExecution",
        &exec_label,
        "play_circle",
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:executesProcess",
        vec![Object::Iri(process_iri.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(STATUS_IN_PROGRESS.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:hasStartTime",
        vec![lit_datetime(now_ms)],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    Ok(exec_iri)
}

/// Creates the control instance for a new execution and links it to the WorkflowExecution.
///
/// `controlClass` MUST be set on the process. A new individual of that class is created with
/// `hasStatus=InProgress` and `executesProcess=process_iri`, and `controlInstance` is written
/// on the `exec_iri`. The IRI of the typed control instance is returned.
///
/// Returns a validation error if `controlClass` is absent — the automation cannot execute.
fn create_control_instance(
    conn: &mut rusqlite::Connection,
    exec_iri: &str,
    process_iri: &str,
) -> Result<String> {
    let class_iri = crate::owl::get_iri_property(conn, process_iri, "foundation:controlClass")
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!(
            "Automation {} has no controlClass defined and cannot execute. Configure controlClass before starting.",
            process_iri
        ))?;

    let now_ms = Utc::now().timestamp_millis();
    let class_local = class_iri
        .rsplit_once(':')
        .map(|(_, l)| l)
        .unwrap_or(&class_iri);
    // Millisecond-only identities can conflate two controls when multiple
    // RAWs start in a burst. Bind each new RAW control to its unique run.
    let instance_iri = match exec_iri.strip_prefix(crate::core_ontology::data_sync::attempts::RUN_PREFIX) {
        Some(id) => format!("foundation:{class_local}__{now_ms}_{id}"),
        None => format!("foundation:{}__{}", class_local, now_ms),
    };

    let process_label = crate::owl::get_literal_property(conn, process_iri, "rdfs:label")
        .ok()
        .flatten()
        .unwrap_or_else(|| process_iri.to_string());

    let ind = Individual::new(&instance_iri);
    ind.assert(
        conn,
        &class_iri,
        &process_label,
        "play_circle",
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    Individual::add_iri_value(
        conn,
        &instance_iri,
        "foundation:hasStatus",
        STATUS_IN_PROGRESS,
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:startedAt",
        vec![lit_datetime(now_ms)],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    Individual::add_iri_value(
        conn,
        &instance_iri,
        "foundation:executesProcess",
        process_iri,
        "process_automation",
    )
    .map_err(|e| e.to_string())?;

    Individual::new(exec_iri)
        .add_property(
            conn,
            "foundation:controlInstance",
            vec![Object::Iri(instance_iri.clone())],
            "process_automation",
        )
        .map_err(|e| e.to_string())?;

    Ok(instance_iri)
}

fn lit_datetime(ms: i64) -> Object {
    let dt = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_else(chrono::Utc::now);
    Object::Literal {
        value: dt.to_rfc3339(),
        datatype: Some("xsd:dateTime".to_string()),
        language: None,
    }
}

fn lit_str(v: &str) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

pub(super) fn looks_like_iri(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    let mut scheme_chars = scheme.chars();
    let Some(first) = scheme_chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic()
        || !scheme_chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        || rest.is_empty()
    {
        return false;
    }

    !s.chars().any(|ch| {
        ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '<' | '>' | '"' | '{' | '}' | '|' | '\\' | '^' | '`')
    })
}

/// Strips leading and trailing punctuation that prose or markdown can attach to
/// an IRI token (backticks, brackets, parentheses, quotes, commas, periods,
/// semicolons). The inner colon that separates namespace from local-name is
/// never removed: `strip_token_punctuation` only peels characters from the
/// edges, so `foundation:Task_123` is left intact while `` `foundation:Task_123` ``
/// becomes `foundation:Task_123`.
pub(super) fn strip_token_punctuation(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | '.' | ';' | ':'
        )
    })
}

/// Parses `controlInstanceDefaults` JSON from `start_event_iri` and writes each key→value
/// pair onto `instance_iri`. Values that look like IRIs are written as ObjectProperty triples;
/// all others are written as xsd:string literals.
///
/// A missing, empty, or malformed defaults JSON is non-fatal: the instance is left unseeded
/// and a warning is logged. Nothing is written for absent/null values.
fn seed_control_instance_defaults(
    conn: &mut rusqlite::Connection,
    instance_iri: &str,
    start_event_iri: &str,
) -> Result<()> {
    let defaults_json = match crate::owl::get_literal_property(
        conn,
        start_event_iri,
        "foundation:controlInstanceDefaults",
    )
    .map_err(|e| e.to_string())?
    {
        Some(v) if !v.trim().is_empty() => v,
        _ => return Ok(()),
    };

    let map: std::collections::HashMap<String, serde_json::Value> = match serde_json::from_str(
        &defaults_json,
    ) {
        Ok(m) => m,
        Err(e) => {
            log_backend("warn", &format!(
                    "[executor] invalid controlInstanceDefaults JSON in {}: {} — instance created without defaults",
                    start_event_iri, e
                ));
            return Ok(());
        }
    };

    for (prop_iri, val) in &map {
        let value_str = match val {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        if value_str.is_empty() {
            continue;
        }
        if looks_like_iri(&value_str) {
            crate::owl::replace_all_property_iris(
                conn,
                instance_iri,
                prop_iri,
                &[value_str.as_str()],
                "process_automation",
            )
            .map_err(|e| e.to_string())?;
        } else {
            crate::owl::replace_all_property_literals(
                conn,
                instance_iri,
                prop_iri,
                &[value_str.as_str()],
                "process_automation",
            )
            .map_err(|e| e.to_string())?;
        }
    }

    Ok(())
}

pub(super) fn split_iri_lines(s: &str) -> Option<Vec<String>> {
    let lines: Vec<String> = s
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    if lines.iter().all(|l| looks_like_iri(l)) {
        Some(lines)
    } else {
        None
    }
}

fn create_step_record(
    conn: &mut rusqlite::Connection,
    exec_iri: &str,
    node_iri: &str,
    node_label: &str,
    control_instance_iri: Option<&str>,
) -> Result<String> {
    let now_ms = Utc::now().timestamp_millis();
    let step_iri = format!("foundation:StepExecution_{}", now_ms);
    let ind = Individual::new(&step_iri);
    ind.assert(
        conn,
        "foundation:StepExecution",
        node_label,
        "check_circle",
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:executesStep",
        vec![Object::Iri(node_iri.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:belongsToExecution",
        vec![Object::Iri(exec_iri.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    if let Some(ci) = control_instance_iri {
        ind.add_property(
            conn,
            "foundation:controlInstance",
            vec![Object::Iri(ci.to_string())],
            "process_automation",
        )
        .map_err(|e| e.to_string())?;
    }
    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(STATUS_IN_PROGRESS.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:stepStartedAt",
        vec![lit_datetime(now_ms)],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:hasStartTime",
        vec![lit_datetime(now_ms)],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;

    Individual::new(exec_iri)
        .append_property(
            conn,
            "foundation:hasStepExecutions",
            vec![Object::Iri(step_iri.clone())],
            "process_automation",
        )
        .map_err(|e| e.to_string())?;

    Ok(step_iri)
}

fn finish_step_record(
    conn: &mut rusqlite::Connection,
    step_iri: &str,
    output: Option<&str>,
    error: Option<&str>,
) -> Result<String> {
    let ind = Individual::new(step_iri);
    let now_ms = Utc::now().timestamp_millis();
    let status = if error.is_some() {
        STATUS_FAILED
    } else {
        STATUS_COMPLETED
    };
    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(status.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:stepFinishedAt",
        vec![lit_datetime(now_ms)],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:hasEndTime",
        vec![lit_datetime(now_ms)],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    if let Some(val) = output.filter(|v| !v.is_empty()) {
        match split_iri_lines(val) {
            Some(iris) => {
                let iri_objects: Vec<Object> = iris.into_iter().map(Object::Iri).collect();
                ind.add_property(
                    conn,
                    "foundation:executionOutput",
                    iri_objects,
                    "process_automation",
                )
                .map_err(|e| e.to_string())?;
            }
            None => {
                ind.add_property(
                    conn,
                    "foundation:executionSummary",
                    vec![lit_str(val)],
                    "process_automation",
                )
                .map_err(|e| e.to_string())?;
                let embedded_iris: Vec<Object> = val
                    .split_whitespace()
                    .filter_map(|token| {
                        let clean = strip_token_punctuation(token);
                        if !looks_like_iri(clean) {
                            return None;
                        }
                        let exists = crate::owl::get_iri_property(conn, clean, "rdf:type")
                            .map(|opt| opt.is_some())
                            .unwrap_or(false);
                        if exists {
                            Some(Object::Iri(clean.to_string()))
                        } else {
                            None
                        }
                    })
                    .collect();
                if !embedded_iris.is_empty() {
                    ind.add_property(
                        conn,
                        "foundation:executionOutput",
                        embedded_iris,
                        "process_automation",
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
    }
    if let Some(msg) = error {
        ind.add_property(
            conn,
            "foundation:stepError",
            vec![lit_str(msg)],
            "process_automation",
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(step_iri.to_string())
}

fn finish_execution_record(
    conn: &mut rusqlite::Connection,
    exec_iri: &str,
    error: Option<&str>,
) -> Result<String> {
    let ind = Individual::new(exec_iri);
    let status = if error.is_some() {
        STATUS_FAILED
    } else {
        STATUS_COMPLETED
    };
    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(status.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:hasEndTime",
        vec![lit_datetime(Utc::now().timestamp_millis())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    if let Some(msg) = error {
        ind.add_property(
            conn,
            "foundation:errorMessage",
            vec![Object::Literal {
                value: msg.to_string(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            }],
            "process_automation",
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(exec_iri.to_string())
}

fn finish_execution_cancelled_record(
    conn: &mut rusqlite::Connection,
    exec_iri: &str,
    reason: &str,
) -> Result<String> {
    let ind = Individual::new(exec_iri);
    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(STATUS_CANCELLED.to_string())],
        "process_automation",
    )
    .map_err(|error| error.to_string())?;
    ind.add_property(
        conn,
        "foundation:hasEndTime",
        vec![lit_datetime(Utc::now().timestamp_millis())],
        "process_automation",
    )
    .map_err(|error| error.to_string())?;
    ind.add_property(
        conn,
        "foundation:errorMessage",
        vec![Object::Literal {
            value: reason.to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }],
        "process_automation",
    )
    .map_err(|error| error.to_string())?;
    Ok(exec_iri.to_string())
}

/// Runs a BPMN process from the start, threading outputs through an ExecutionContext.
/// Set `dry_run = true` to execute read operations normally but skip all writes in CodeTask scripts.
pub async fn run_process(
    app: &AppHandle,
    process_iri: &str,
    input_iri: Option<String>,
    dry_run: bool,
) -> Result<()> {
    let mut ctx = ExecutionContext::new();
    if let Some(iri) = input_iri {
        ctx.insert("inputIRIs".to_string(), iri);
    }
    if dry_run {
        ctx.insert("dryRun".to_string(), "true".to_string());
    }
    run_process_with_context(app, process_iri, &mut ctx)
        .await
        .map(|_| ())
}

/// Runs a process once for a durable caller-provided idempotency key.
/// Existing executions with the same key are not started again; in-progress ones are
/// recovered by the normal workflow-execution recovery path after an app restart.
pub async fn run_process_with_idempotency_key(
    app: &AppHandle,
    process_iri: &str,
    input_iri: Option<String>,
    dry_run: bool,
    idempotency_key: &str,
) -> Result<()> {
    let mut ctx = ExecutionContext::new();
    if let Some(iri) = input_iri {
        ctx.insert("inputIRIs".to_string(), iri);
    }
    if dry_run {
        ctx.insert("dryRun".to_string(), "true".to_string());
    }
    ctx.insert(
        "__executionIdempotencyKey".to_string(),
        idempotency_key.to_string(),
    );
    run_process_with_context(app, process_iri, &mut ctx)
        .await
        .map(|_| ())
}

pub async fn run_process_for_entity_update(
    app: &AppHandle,
    process_iri: &str,
    source_entity_iri: &str,
    source_tx: i64,
) -> Result<()> {
    let mut ctx = ExecutionContext::new();
    seed_source_update_context(&mut ctx, source_entity_iri, source_tx);
    run_process_with_context(app, process_iri, &mut ctx)
        .await
        .map(|_| ())
}

fn seed_source_update_context(ctx: &mut ExecutionContext, source_entity_iri: &str, source_tx: i64) {
    ctx.insert("inputIRIs".to_string(), source_entity_iri.to_string());
    ctx.insert(
        "__sourceEntityIri".to_string(),
        source_entity_iri.to_string(),
    );
    ctx.insert("__sourceUpdateTx".to_string(), source_tx.to_string());
    ctx.insert(
        "__sourceUpdateId".to_string(),
        crate::owl::materialization::source_update_id(source_entity_iri, source_tx),
    );
}

/// Runs a BPMN process triggered by a TimerStartEvent, seeding controlInstanceDefaults
/// onto the newly-created control instance before the first node executes.
/// Only timer-triggered dispatches go through this path; external/manual runs use run_process.
pub async fn run_process_from_timer(
    app: &AppHandle,
    process_iri: &str,
    start_event_iri: &str,
) -> Result<()> {
    let mut ctx = ExecutionContext::new();
    ctx.insert("__timerStartEvent".to_string(), start_event_iri.to_string());
    run_process_with_context(app, process_iri, &mut ctx)
        .await
        .map(|_| ())
}

/// Runs a BPMN process, propagating and updating the provided execution context.
/// Returns the IRI of the EndEvent that terminated the process, if any.
pub async fn run_process_with_context(
    app: &AppHandle,
    process_iri: &str,
    ctx: &mut ExecutionContext,
) -> Result<Option<String>> {
    run_process_with_context_inner(app, process_iri, ctx, None).await
}

pub(crate) async fn run_process_for_automatic_datasync(
    app: &AppHandle,
    process_iri: &str,
    raw: String,
    source: String,
) -> Result<()> {
    let mut ctx = ExecutionContext::new();
    ctx.insert("inputIRIs".to_string(), raw);
    run_process_with_context_inner(app, process_iri, &mut ctx, Some(source))
        .await
        .map(|_| ())
}

async fn run_process_with_context_inner(
    app: &AppHandle,
    process_iri: &str,
    ctx: &mut ExecutionContext,
    automatic_data_source: Option<String>,
) -> Result<Option<String>> {
    let process_iri = process_iri.to_string();
    let executor = app.state::<DbExecutor>();

    // Direct and driver invocations share the same per-RAW guard. Dry runs
    // are excluded because they do not modify domain records.
    let dry_run = ctx.get("dryRun").map(String::as_str) == Some("true");
    let transform = if let Some(source) = automatic_data_source.as_ref() {
        let raw = ctx.get("inputIRIs").cloned().ok_or("Automatic transform requires a RAW")?;
        // The transaction rechecks this admission. A changed binding must
        // never send an automatic RAW through the generic process path.
        Some((source.clone(), raw))
    } else if let Some(raw) = ctx.get("inputIRIs").cloned() {
        let input = raw.clone();
        let process = process_iri.clone();
        executor.read(move |conn| raw_limit::transform_source(conn, &input, &process))
            .await?.map(|source| (source, raw))
    } else { None };
    let live_transform = transform.clone().filter(|_| !dry_run);
    let _datasync_raw_guard = live_transform.as_ref().map(|(_, raw)|
        try_acquire_datasync_raw_guard(raw)?.ok_or_else(|| DATASYNC_RAW_BUSY_ERROR.to_string())
    ).transpose()?;

    let triggered_by = ctx.get("inputIRIs").cloned();
    let idempotency_key = ctx.get("__executionIdempotencyKey").cloned();
    let init_json = executor
        .write({
            let process_iri = process_iri.clone();
            move |conn| {
                if let Some((_, raw)) = transform.as_ref().filter(|_| !dry_run) {
                    let start = match automatic_data_source.as_deref() {
                        Some(source) => raw_limit::begin_automatic(conn, raw, &process_iri, source)?,
                        None => raw_limit::begin(conn, raw, &process_iri, idempotency_key.as_deref())?,
                    };
                    return serde_json::to_string(&start).map_err(|e| e.to_string());
                }
                let deterministic_exec_iri = if transform.is_some() {
                    let suffix = idempotency_key.as_deref().map(deterministic_execution_iri)
                        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
                    Some(format!("{}{suffix}", crate::core_ontology::data_sync::attempts::PREVIEW_PREFIX))
                } else {
                    idempotency_key.as_deref().map(deterministic_execution_iri)
                };
                if let Some(existing_iri) = deterministic_exec_iri.as_deref() {
                    if Individual::get(conn, existing_iri)
                        .map_err(|error| error.to_string())?
                        .is_some()
                    {
                        return serde_json::to_string(&(existing_iri, "", false))
                            .map_err(|e| e.to_string());
                    }
                }
                let exec_iri =
                    create_execution_record(conn, &process_iri, deterministic_exec_iri.as_deref())?;
                if let Some(iri) = triggered_by {
                    Individual::new(&exec_iri)
                        .add_property(
                            conn,
                            "foundation:triggeredBy",
                            vec![Object::Iri(iri)],
                            "process_automation",
                        )
                        .map_err(|e| e.to_string())?;
                }
                let control_instance_iri =
                    match create_control_instance(conn, &exec_iri, &process_iri) {
                        Ok(iri) => iri,
                        Err(e) => {
                            let _ = finish_execution_record(conn, &exec_iri, Some(&e));
                            return Err(e);
                        }
                    };
                serde_json::to_string(&(exec_iri, control_instance_iri, true))
                    .map_err(|e| e.to_string())
            }
        })
        .await?;
    let (exec_iri, control_instance_iri, started): (String, String, bool) =
        serde_json::from_str::<Option<_>>(&init_json).map_err(|e| e.to_string())?
            .ok_or(crate::core_ontology::data_sync::attempts::EXHAUSTED)?;
    if !started {
        wait_for_execution_terminal(&executor, &exec_iri).await?;
        return Ok(None);
    }
    ctx.entry("__sourceUpdateId".to_string())
        .or_insert_with(|| exec_iri.clone());

    ctx.insert("self".to_string(), control_instance_iri.clone());

    if let Some(start_event_iri) = ctx.get("__timerStartEvent").cloned() {
        let instance_iri_clone = control_instance_iri.clone();
        executor
            .write(move |conn| {
                seed_control_instance_defaults(conn, &instance_iri_clone, &start_event_iri)?;
                Ok(String::new())
            })
            .await?;
    }

    let mut started_payload = serde_json::json!({
        "processIri": process_iri,
        "executionIri": exec_iri,
    });
    add_source_update_fields(&mut started_payload, ctx);
    if let Err(e) = app.emit("automation-execution-started", started_payload) {
        log_backend(
            "warn",
            &format!(
                "[executor] Failed to emit automation-execution-started for {}: {}",
                process_iri, e
            ),
        );
    }

    if let Some(active) = app.try_state::<ActiveExecutions>() {
        active.insert(&exec_iri);
    }

    let flow = executor
        .read({
            let process_iri = process_iri.clone();
            move |conn| load_flow_nodes(conn, &process_iri)
        })
        .await;

    let run_result = match flow {
        Err(e) => Err(e),
        Ok((nodes, adjacency)) => execute_nodes(
            app, &process_iri, &exec_iri, nodes, adjacency, ctx, HashSet::new(), None,
        ).await,
    };
    let cancelled_reason = ctx.get("__executionCancelled").cloned();

    if let Some(active) = app.try_state::<ActiveExecutions>() {
        active.remove(&exec_iri);
    }

    executor
        .write({
            let exec_iri = exec_iri.clone();
            let control_instance_iri = control_instance_iri.clone();
            let error = run_result.as_ref().err().cloned();
            let cancelled_reason = cancelled_reason.clone();
            move |conn| {
                let finish = |conn: &mut rusqlite::Connection| {
                    if let Some(reason) = cancelled_reason.as_deref() {
                        finish_execution_cancelled_record(conn, &exec_iri, reason)?;
                    } else {
                        finish_execution_record(conn, &exec_iri, error.as_deref())?;
                    }
                    let terminal_status = if cancelled_reason.is_some() {
                        STATUS_CANCELLED
                    } else if error.is_none() {
                        STATUS_COMPLETED
                    } else {
                        STATUS_FAILED
                    };
                    crate::owl::replace_all_property_iris(
                        conn,
                        &control_instance_iri,
                        "foundation:hasStatus",
                        &[terminal_status],
                        "process_automation",
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some((source,raw)) = live_transform.as_ref() {
                        raw_limit::finalize(conn,source,raw,error.as_deref().or(cancelled_reason.as_deref()))?;
                    }
                    Ok(exec_iri)
                };
                if live_transform.is_some() {
                    crate::owl::with_transaction(conn, finish)
                } else {
                    finish(conn)
                }
            }
        })
        .await?;

    if let Some(error_msg) = run_result
        .as_ref()
        .err()
        .filter(|_| cancelled_reason.is_none())
    {
        let error_msg = error_msg.clone();
        let exec_iri_notif = exec_iri.clone();
        let process_iri_notif = process_iri.clone();
        executor
            .write(move |conn| {
                let label =
                    crate::owl::get_literal_property(conn, &process_iri_notif, "rdfs:label")
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| process_iri_notif.clone());
                create_failure_notification(conn, &exec_iri_notif, &label, &error_msg)
            })
            .await
            .ok();
    }

    let finished_status = if cancelled_reason.is_some() {
        "cancelled"
    } else if run_result.is_ok() {
        "completed"
    } else {
        "failed"
    };
    let mut finished_payload = serde_json::json!({
        "processIri": process_iri,
        "executionIri": exec_iri,
        "status": finished_status,
        "error": run_result.as_ref().err().map(|e| e.as_str()),
    });
    add_source_update_fields(&mut finished_payload, ctx);
    if let Err(e) = app.emit("automation-execution-finished", finished_payload) {
        log_backend(
            "warn",
            &format!(
                "[executor] Failed to emit automation-execution-finished for {}: {}",
                process_iri, e
            ),
        );
    }

    run_result
}

async fn wait_for_execution_terminal(executor: &DbExecutor, execution_iri: &str) -> Result<()> {
    loop {
        let iri = execution_iri.to_string();
        let status = executor
            .read(move |conn| {
                crate::owl::get_iri_property(conn, &iri, "foundation:hasStatus")
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("Execution {iri} has no status"))
            })
            .await?;
        match status.as_str() {
            STATUS_COMPLETED => return Ok(()),
            STATUS_FAILED | STATUS_CANCELLED => {
                return Err(format!(
                    "Execution {execution_iri} ended with status {status}"
                ));
            }
            STATUS_IN_PROGRESS => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
            other => {
                return Err(format!(
                    "Execution {execution_iri} has unexpected status {other}"
                ));
            }
        }
    }
}

fn create_failure_notification(
    conn: &mut rusqlite::Connection,
    exec_iri: &str,
    process_label: &str,
    error: &str,
) -> Result<String> {
    let notif_iri = format!(
        "foundation:AINotification_{}",
        chrono::Utc::now().timestamp_millis()
    );
    let title = format!("Automation failed: {}", process_label);
    let ind = Individual::new(&notif_iri);
    ind.assert(
        conn,
        "foundation:AINotification",
        &title,
        "notifications_active",
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:notificationType",
        vec![lit_str("error")],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "rdfs:comment",
        vec![lit_str(error)],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:notificationSource",
        vec![Object::Iri(exec_iri.to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri("foundation:Pending".to_string())],
        "process_automation",
    )
    .map_err(|e| e.to_string())?;
    Ok(notif_iri)
}

/// Looks up an ErrorHandler individual whose `foundation:appliesTo` points to `node_iri`.
/// Returns the `foundation:fallbackNode` IRI from that handler, if one exists.
fn resolve_error_handler(conn: &rusqlite::Connection, node_iri: &str) -> Result<Option<String>> {
    let handlers = query::get_by_predicate_object(conn, "foundation:appliesTo", node_iri)
        .map_err(|e| e.to_string())?;

    for triple in &handlers.triples {
        let handler_iri = &triple.subject;
        let type_result = query::get_by_entity_predicate(conn, handler_iri, "rdf:type")
            .map_err(|e| e.to_string())?;
        let is_error_handler = type_result
            .triples
            .first()
            .and_then(|t| t.object.as_iri())
            .map(|iri| iri == "foundation:ErrorHandler")
            .unwrap_or(false);

        if !is_error_handler {
            continue;
        }

        let fallback = query::get_by_entity_predicate(conn, handler_iri, "foundation:fallbackNode")
            .map_err(|e| e.to_string())?;
        if let Some(iri) = fallback.triples.first().and_then(|t| t.object.as_iri()) {
            return Ok(Some(iri.to_string()));
        }
    }

    Ok(None)
}

/// Returns `Ok(Some(end_event_iri))` when an EndEvent is reached (halting execution),
/// or `Ok(None)` when all nodes complete without hitting an EndEvent.
async fn execute_nodes(
    app: &AppHandle,
    process_iri: &str,
    exec_iri: &str,
    nodes: Vec<(String, String)>,
    adjacency: FlowMap,
    ctx: &mut ExecutionContext,
    initial_skip_set: HashSet<String>,
    resume_from: Option<String>,
) -> Result<Option<String>> {
    let executor = app.state::<DbExecutor>();
    let mut skip_set: HashSet<String> = initial_skip_set;
    let mut resuming = resume_from.is_some();

    for (node_iri, node_type) in nodes {
        let (node_iri, node_type) = with_execution_gate(ctx, || (node_iri, node_type))?;

        if resuming {
            if resume_from.as_deref() == Some(node_iri.as_str()) {
                resuming = false;
            } else {
                continue;
            }
        }

        // Segway routing: skip nodes until we reach the one a SubProcess routed to.
        if !accept_route_node(ctx, &node_iri) {
            continue;
        }

        if skip_set.contains(&node_iri) {
            log_backend("info", &format!("[executor] Gateway skip: {}", node_iri));
            continue;
        }

        let kind = normalize_node_type(&node_type);

        if kind == "StartEvent" {
            continue;
        }

        if kind == "EndEvent" {
            log_backend(
                "info",
                &format!(
                    "[executor] Process {} reached EndEvent {}",
                    process_iri, node_iri
                ),
            );
            return Ok(Some(node_iri));
        }

        let node_label = executor
            .read({
                let node_iri = node_iri.clone();
                move |conn| {
                    Ok(
                        query::get_by_entity_predicate(conn, &node_iri, "rdfs:label")
                            .ok()
                            .and_then(|r| r.triples.into_iter().next())
                            .and_then(|t| t.object.as_literal().map(|s| s.to_string()))
                            .unwrap_or_else(|| node_iri.clone()),
                    )
                }
            })
            .await
            .unwrap_or_else(|_| node_iri.clone());

        let control_instance_iri = ctx.get("self").cloned();
        let iteration_of = ctx.get("__iterationOf").cloned();
        let iteration_index: Option<usize> =
            ctx.get("__iterationIndex").and_then(|v| v.parse().ok());
        let iteration_total: Option<usize> =
            ctx.get("__iterationTotal").and_then(|v| v.parse().ok());
        let step_iri = executor
            .write({
                let exec_iri = exec_iri.to_string();
                let node_iri = node_iri.clone();
                let node_label = node_label.clone();
                move |conn| {
                    create_step_record(
                        conn,
                        &exec_iri,
                        &node_iri,
                        &node_label,
                        control_instance_iri.as_deref(),
                    )
                }
            })
            .await?;

        {
            let mut payload = serde_json::json!({
                "executionIri": exec_iri,
                "stepIri": step_iri,
                "nodeIri": node_iri,
                "nodeLabel": node_label,
                "status": "started",
            });
            add_source_update_fields(&mut payload, ctx);
            if let Some(ref iri) = iteration_of {
                payload["iterationOf"] = serde_json::Value::String(iri.clone());
                if let Some(idx) = iteration_index {
                    payload["iterationIndex"] = serde_json::Value::Number(idx.into());
                }
                if let Some(total) = iteration_total {
                    payload["iterationTotal"] = serde_json::Value::Number(total.into());
                }
            }
            app.emit("automation-step-progress", payload).ok();
        }

        {
            let step = step_iri.clone();
            let ctx_json = serde_json::to_string(ctx).unwrap_or_default();
            let skip_json =
                serde_json::to_string(&skip_set.iter().collect::<Vec<_>>()).unwrap_or_default();
            executor
                .write(move |conn| {
                    let triples = vec![
                        crate::eavto::Triple::new(
                            &step,
                            "foundation:inputContext",
                            Object::Literal {
                                value: ctx_json,
                                datatype: Some("xsd:string".to_string()),
                                language: None,
                            },
                        ),
                        crate::eavto::Triple::new(
                            &step,
                            "foundation:inputSkipSet",
                            Object::Literal {
                                value: skip_json,
                                datatype: Some("xsd:string".to_string()),
                                language: None,
                            },
                        ),
                    ];
                    crate::eavto::store::assert_triples(conn, &triples, "process_automation")
                        .map(|_| String::new())
                        .map_err(|e| e.to_string())
                })
                .await
                .ok();
        }

        let step_result = match kind {
            "RequestTask" => super::request_task::execute_request_task(app, &node_iri, ctx).await,
            "CodeTask" => super::code_task::execute_code_task(app, &node_iri, ctx).await,
            "ServiceTask" | "ScriptTask" => {
                dispatch_ai_task(app, process_iri, &node_iri, &node_type, ctx).await
            }
            "AgentTask" => {
                super::agent_task::execute_agent_task(app, &node_iri, ctx, &step_iri, exec_iri)
                    .await
            }
            "NOVAMessageTask" => {
                super::nova_message_task::execute_nova_message_task(app, &node_iri, ctx)
                    .await
                    .map(|_| String::new())
            }
            "TemplateTask" => super::template_task::execute_template_task(app, &node_iri, ctx)
                .await
                .map(|_| String::new()),
            "SubProcess" => run_sub_process(app, process_iri, &node_iri, ctx)
                .await
                .map(|_| String::new()),
            // @story foundation:UserStory_1773785262881
            // @ac foundation:AcceptanceCriterion_1797091134845
            // @ac foundation:AcceptanceCriterion_1797091134880
            "Gateway" => {
                let outgoing = adjacency.get(&node_iri).cloned().unwrap_or_default();
                let taken = super::context::choose_gateway_target(&outgoing, ctx, &executor).await;

                if let Some(ref taken_target) = taken {
                    skip_set.extend(gateway_skip_set(taken_target, &outgoing, &adjacency));
                    log_backend(
                        "info",
                        &format!(
                            "[executor] Gateway {} → {} (skipping {} nodes)",
                            node_iri,
                            taken_target,
                            skip_set.len()
                        ),
                    );
                } else {
                    log_backend(
                        "warn",
                        &format!(
                            "[executor] Gateway {} — no condition matched, executing all branches",
                            node_iri
                        ),
                    );
                }
                Ok(String::new())
            }
            _ => {
                log_backend(
                    "warn",
                    &format!(
                        "[executor] Skipping unhandled node type {} ({})",
                        node_type, node_iri
                    ),
                );
                Ok(String::new())
            }
        };

        let (output, step_error) = match step_result {
            Ok(val) => (Some(val), None),
            Err(e) => (None, Some(e)),
        };

        if step_error.is_some() {
            executor
                .write({
                    let step_iri = step_iri.clone();
                    let out = output.clone();
                    let err = step_error.clone();
                    move |conn| finish_step_record(conn, &step_iri, out.as_deref(), err.as_deref())
                })
                .await?;
        }

        // Wait for the QueryWorker to recompute all query/formula-derived properties
        // on the control instance before advancing to the next node. Without this
        // barrier, a headless execution would read stale (empty) query-property values
        // because `entity-changed-internal` is async and the worker may not have
        // finished materialising when the next node reads `ctx["self"]`.
        if step_error.is_none() {
            if let Some(ref ci_iri) = ctx.get("self").cloned() {
                let materialization_correlation =
                    crate::owl::materialization::MaterializationCorrelation {
                        execution_iri: exec_iri.to_string(),
                        step_iri: step_iri.to_string(),
                        node_iri: node_iri.to_string(),
                        source_entity_iri: ctx.get("__sourceEntityIri").cloned(),
                        source_update_id: ctx.get("__sourceUpdateId").cloned(),
                        source_tx: ctx.get("__sourceUpdateTx").and_then(|tx| tx.parse().ok()),
                    };
                emit_materialization_progress(
                    app,
                    &materialization_correlation,
                    ci_iri,
                    "query-properties",
                    "waiting",
                    None,
                );
                let query_worker = app
                    .try_state::<crate::commands::query_worker::QueryWorker>()
                    .ok_or_else(|| {
                        "query worker is unavailable during materialization barrier".to_string()
                    })?;
                let drain_started = std::time::Instant::now();
                match query_worker
                    .await_drained(
                        &executor,
                        ci_iri,
                        exec_iri,
                        &step_iri,
                        &node_iri,
                        materialization_correlation.source_entity_iri.as_deref(),
                        materialization_correlation.source_update_id.as_deref(),
                    )
                    .await
                {
                    Ok(()) => log_backend(
                        "debug",
                        &format!(
                            "[executor] query materialization barrier completed execution={} step={} entity={} duration_ms={}",
                            exec_iri,
                            step_iri,
                            ci_iri,
                            drain_started.elapsed().as_millis()
                        ),
                    ),
                    Err(error) => {
                        log_backend(
                            "error",
                            &format!(
                                "[executor] query materialization barrier failed execution={} step={} entity={} duration_ms={} error={}",
                                exec_iri,
                                step_iri,
                                ci_iri,
                                drain_started.elapsed().as_millis(),
                                error
                            ),
                        );
                        persist_materialization_failure(&executor, &step_iri, &error).await?;
                        emit_materialization_progress(
                            app,
                            &materialization_correlation,
                            ci_iri,
                            "query-properties",
                            "failed",
                            Some(&error),
                        );
                        ctx.insert("__executionFailed".to_string(), error);
                        continue;
                    }
            }
                emit_materialization_progress(
                    app,
                    &materialization_correlation,
                    ci_iri,
                    "query-properties",
                    "completed",
                    None,
                );
                // Then the same for formula/aggregation properties. Query properties go
                // first because a resolved query set is what several aggregates count
                // over — draining formulas first would total an empty set.
                //
                // Without this second barrier, a node that writes a value and a next node
                // that reads a total derived from it disagree: the total is one step
                // behind, and nothing in the read says so.
                if let Err(terminal) = await_formula_materialization_barrier(
                    app,
                    &executor,
                    ci_iri,
                    materialization_correlation,
                )
                .await
                {
                    record_materialization_terminal(ctx, &terminal);
                    continue;
                }
            }
        }

        if step_error.is_none() {
            executor
                .write({
                    let step_iri = step_iri.clone();
                    let out = output.clone();
                    move |conn| finish_step_record(conn, &step_iri, out.as_deref(), None)
                })
                .await?;
        }

        if let Some(ref e) = step_error {
            {
                let mut payload = serde_json::json!({
                    "executionIri": exec_iri,
                    "stepIri": step_iri,
                    "nodeIri": node_iri,
                    "nodeLabel": node_label,
                    "status": "failed",
                    "error": e,
                });
                add_source_update_fields(&mut payload, ctx);
                if let Some(ref iri) = iteration_of {
                    payload["iterationOf"] = serde_json::Value::String(iri.clone());
                    if let Some(idx) = iteration_index {
                        payload["iterationIndex"] = serde_json::Value::Number(idx.into());
                    }
                    if let Some(total) = iteration_total {
                        payload["iterationTotal"] = serde_json::Value::Number(total.into());
                    }
                }
                app.emit("automation-step-progress", payload).ok();
            }

            let fallback = executor
                .read({
                    let node_iri = node_iri.clone();
                    move |conn| resolve_error_handler(conn, &node_iri)
                })
                .await?;

            if let Some(fallback_iri) = fallback {
                log_backend(
                    "info",
                    &format!(
                        "[executor] Node {} failed — ErrorHandler routing to {}",
                        node_iri, fallback_iri
                    ),
                );
                ctx.insert(SEGWAY_NEXT_KEY.to_string(), fallback_iri);
                continue;
            }

            return Err(e.clone());
        }

        {
            let mut payload = serde_json::json!({
                "executionIri": exec_iri,
                "stepIri": step_iri,
                "nodeIri": node_iri,
                "nodeLabel": node_label,
                "status": "completed",
            });
            add_source_update_fields(&mut payload, ctx);
            if let Some(ref iri) = iteration_of {
                payload["iterationOf"] = serde_json::Value::String(iri.clone());
                if let Some(idx) = iteration_index {
                    payload["iterationIndex"] = serde_json::Value::Number(idx.into());
                }
                if let Some(total) = iteration_total {
                    payload["iterationTotal"] = serde_json::Value::Number(total.into());
                }
            }
            app.emit("automation-step-progress", payload).ok();
        }

        if let Some(value) = output.filter(|v| !v.is_empty()) {
            ctx.insert("inputIRIs".to_string(), value);
        }

        // If the node wrote foundation:outputIRIs directly (e.g. an AgentTask that
        // calls replace_property_values on itself), inject it into the context so
        // downstream gateways can evaluate conditions against it.
        // Tries IRI first (ObjectProperty), then literal (DatatypeProperty).
        let node_iri_read = node_iri.clone();
        if let Ok(Some(val)) = executor
            .read(move |conn| {
                if let Ok(Some(v)) =
                    crate::owl::get_iri_property(conn, &node_iri_read, "foundation:outputIRIs")
                {
                    return Ok(Some(v));
                }
                crate::owl::get_literal_property(conn, &node_iri_read, "foundation:outputIRIs")
                    .map_err(|e| e.to_string())
            })
            .await
        {
            ctx.insert("outputIRIs".to_string(), val);
        }
    }

    ensure_route_resolved(ctx)?;
    ensure_execution_can_advance(ctx)?;
    Ok(None)
}

fn gateway_skip_set(
    taken_target: &str,
    outgoing: &[(String, Option<String>)],
    adjacency: &FlowMap,
) -> HashSet<String> {
    let taken_reachable = reachable_from(taken_target, adjacency);
    let mut skipped = HashSet::new();
    for (other_target, _) in outgoing {
        if other_target == taken_target {
            continue;
        }
        for node in reachable_from(other_target, adjacency) {
            if !taken_reachable.contains(&node) {
                skipped.insert(node);
            }
        }
    }
    skipped
}

fn ensure_route_resolved(ctx: &mut ExecutionContext) -> Result<()> {
    match ctx.remove(SEGWAY_NEXT_KEY) {
        Some(target) => Err(format!("Execution route target was not reached: {target}")),
        None => Ok(()),
    }
}

fn accept_route_node(ctx: &mut ExecutionContext, node: &str) -> bool {
    match ctx.get(SEGWAY_NEXT_KEY) {
        Some(target) if target != node => false,
        Some(_) => {
            ctx.remove(SEGWAY_NEXT_KEY);
            true
        }
        None => true,
    }
}

#[cfg(test)]
mod route_completion_tests {
    use super::*;

    #[test]
    fn unresolved_route_cannot_complete() {
        let mut ctx = ExecutionContext::new();
        assert!(ensure_route_resolved(&mut ctx).is_ok());
        ctx.insert(SEGWAY_NEXT_KEY.into(), "test:earlier".into());
        assert!(ensure_route_resolved(&mut ctx)
            .unwrap_err()
            .contains("test:earlier"));
    }

    #[test]
    fn forward_route_resolves_but_earlier_and_missing_targets_fail() {
        let nodes = ["earlier", "failure", "middle", "forward"];
        for (target, expected) in [("forward", true), ("earlier", false), ("missing", false)] {
            let mut ctx = ExecutionContext::new();
            ctx.insert(SEGWAY_NEXT_KEY.into(), target.into());
            for node in &nodes[2..] {
                accept_route_node(&mut ctx, node);
            }
            assert_eq!(ensure_route_resolved(&mut ctx).is_ok(), expected);
        }
    }
}

fn record_materialization_terminal(
    ctx: &mut ExecutionContext,
    terminal: &crate::owl::materialization::MaterializationTerminal,
) {
    match terminal {
        crate::owl::materialization::MaterializationTerminal::Cancelled(reason) => {
            ctx.insert("__executionCancelled".to_string(), reason.clone());
        }
        crate::owl::materialization::MaterializationTerminal::Failed(reason) => {
            ctx.insert("__executionFailed".to_string(), reason.clone());
        }
    }
}

fn ensure_execution_can_advance(ctx: &ExecutionContext) -> Result<()> {
    if let Some(reason) = ctx.get("__executionCancelled") {
        return Err(reason.clone());
    }
    if let Some(reason) = ctx.get("__executionFailed") {
        return Err(reason.clone());
    }
    Ok(())
}

fn with_execution_gate<T>(ctx: &ExecutionContext, start_node: impl FnOnce() -> T) -> Result<T> {
    ensure_execution_can_advance(ctx)?;
    Ok(start_node())
}

async fn persist_materialization_failure(
    executor: &DbExecutor,
    step_iri: &str,
    error: &str,
) -> Result<()> {
    let step = step_iri.to_string();
    let reason = error.to_string();
    executor
        .write(move |conn| finish_step_record(conn, &step, None, Some(&reason)))
        .await
        .map(|_| ())
}

async fn persist_materialization_cancellation(
    executor: &DbExecutor,
    step_iri: &str,
    reason: &str,
) -> Result<()> {
    let step_id = step_iri.to_string();
    let step = step_id.clone();
    let message = reason.to_string();
    executor
        .write(move |conn| {
            let step = Individual::new(&step);
            step.add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri(STATUS_CANCELLED.to_string())],
                "process_automation",
            )
            .map_err(|error| error.to_string())?;
            step.add_property(
                conn,
                "foundation:stepFinishedAt",
                vec![lit_datetime(Utc::now().timestamp_millis())],
                "process_automation",
            )
            .map_err(|error| error.to_string())?;
            step.add_property(
                conn,
                "foundation:hasEndTime",
                vec![lit_datetime(Utc::now().timestamp_millis())],
                "process_automation",
            )
            .map_err(|error| error.to_string())?;
            step.add_property(
                conn,
                "foundation:stepError",
                vec![lit_str(&message)],
                "process_automation",
            )
            .map_err(|error| error.to_string())?;
            Ok(step_id)
        })
        .await
        .map(|_| ())
}

pub(super) async fn await_formula_materialization_barrier<R: Runtime>(
    app: &AppHandle<R>,
    executor: &DbExecutor,
    entity_iri: &str,
    correlation: crate::owl::materialization::MaterializationCorrelation,
) -> std::result::Result<(), crate::owl::materialization::MaterializationTerminal> {
    let started = std::time::Instant::now();
    emit_materialization_progress(
        app,
        &correlation,
        entity_iri,
        "calculated-properties",
        "waiting",
        None,
    );
    match crate::commands::formula_worker::FormulaWorker::await_drained(
        app,
        executor,
        entity_iri,
        correlation.clone(),
    )
    .await
    {
        Ok(()) => {
            emit_materialization_progress(
                app,
                &correlation,
                entity_iri,
                "calculated-properties",
                "completed",
                None,
            );
            log_backend(
                "debug",
                &format!(
                    "[executor] formula materialization barrier completed execution={} step={} entity={} duration_ms={}",
                    correlation.execution_iri,
                    correlation.step_iri,
                    entity_iri,
                    started.elapsed().as_millis()
                ),
            );
            Ok(())
        }
        Err(terminal) => {
            let reason = terminal.to_string();
            log_backend(
                "error",
                &format!(
                    "[executor] formula materialization barrier failed execution={} step={} entity={} duration_ms={} error={}",
                    correlation.execution_iri,
                    correlation.step_iri,
                    entity_iri,
                    started.elapsed().as_millis(),
                    reason
                ),
            );
            match &terminal {
                crate::owl::materialization::MaterializationTerminal::Cancelled(reason) => {
                    persist_materialization_cancellation(executor, &correlation.step_iri, reason)
                        .await
                        .map_err(|error| {
                            crate::owl::materialization::MaterializationTerminal::Failed(error)
                        })?;
                }
                crate::owl::materialization::MaterializationTerminal::Failed(reason) => {
                    persist_materialization_failure(executor, &correlation.step_iri, reason)
                        .await
                        .map_err(|error| {
                            crate::owl::materialization::MaterializationTerminal::Failed(error)
                        })?;
                }
            }
            let status = match terminal {
                crate::owl::materialization::MaterializationTerminal::Cancelled(_) => "cancelled",
                crate::owl::materialization::MaterializationTerminal::Failed(_) => "failed",
            };
            emit_materialization_progress(
                app,
                &correlation,
                entity_iri,
                "calculated-properties",
                status,
                Some(&reason),
            );
            Err(terminal)
        }
    }
}

fn emit_materialization_progress<R: Runtime>(
    app: &AppHandle<R>,
    correlation: &crate::owl::materialization::MaterializationCorrelation,
    entity_iri: &str,
    phase: &str,
    status: &str,
    error: Option<&str>,
) {
    let mut payload = serde_json::json!({
        "executionIri": correlation.execution_iri,
        "stepIri": correlation.step_iri,
        "nodeIri": correlation.node_iri,
        "status": status,
        "phase": phase,
        "entityIri": entity_iri,
    });
    if let Some(source_entity_iri) = correlation.source_entity_iri.as_deref() {
        payload["sourceEntityIri"] = serde_json::Value::String(source_entity_iri.to_string());
    }
    if let Some(source_update_id) = correlation.source_update_id.as_deref() {
        payload["sourceUpdateId"] = serde_json::Value::String(source_update_id.to_string());
    }
    if let Some(source_tx) = correlation.source_tx {
        payload["sourceTx"] = serde_json::Value::Number(source_tx.into());
    }
    if let Some(reason) = error {
        payload["error"] = serde_json::Value::String(reason.to_string());
    }
    app.emit("automation-step-progress", payload).ok();
}

fn add_source_update_fields(payload: &mut serde_json::Value, ctx: &ExecutionContext) {
    if let Some(source_entity_iri) = ctx.get("__sourceEntityIri") {
        payload["sourceEntityIri"] = serde_json::Value::String(source_entity_iri.clone());
    }
    if let Some(source_update_id) = ctx.get("__sourceUpdateId") {
        payload["sourceUpdateId"] = serde_json::Value::String(source_update_id.clone());
    }
}

async fn run_sub_process(
    app: &AppHandle,
    parent_process_iri: &str,
    node_iri: &str,
    ctx: &mut ExecutionContext,
) -> Result<()> {
    let executor = app.state::<DbExecutor>();

    let (called_iri, loop_collection, is_sequential, max_concurrency) = executor
        .read({
            let node_iri = node_iri.to_string();
            move |conn| {
                let called =
                    crate::owl::get_iri_property(conn, &node_iri, "foundation:calledElement")
                        .map_err(|e| e.to_string())?;
                let loop_collection =
                    crate::owl::get_literal_property(conn, &node_iri, "foundation:loopCollection")
                        .map_err(|e| e.to_string())?;
                let is_sequential =
                    crate::owl::get_literal_property(conn, &node_iri, "foundation:isSequential")
                        .map_err(|e| e.to_string())?
                        .map(|v| v != "false")
                        .unwrap_or(true);
                let max_concurrency =
                    crate::owl::get_literal_property(conn, &node_iri, "foundation:maxConcurrency")
                        .map_err(|e| e.to_string())?
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(4);
                Ok((called, loop_collection, is_sequential, max_concurrency))
            }
        })
        .await?;

    let Some(called) = called_iri else {
        log_backend(
            "warn",
            &format!(
                "[executor] SubProcess {} has no calledElement — skipping (parent: {})",
                node_iri, parent_process_iri
            ),
        );
        return Ok(());
    };

    let Some(collection_predicate) = loop_collection else {
        // Single-instance path: unchanged behaviour.
        log_backend(
            "info",
            &format!("[executor] SubProcess {} calling {}", node_iri, called),
        );
        let end_event_iri = Box::pin(run_process_with_context(app, &called, ctx)).await?;

        if let Some(ref end_iri) = end_event_iri {
            let next_node = executor
                .read({
                    let subprocess_iri = node_iri.to_string();
                    let end_iri = end_iri.clone();
                    move |conn| resolve_segway(conn, &subprocess_iri, &end_iri)
                })
                .await?;

            if let Some(next_iri) = next_node {
                log_backend(
                    "info",
                    &format!(
                        "[executor] SubProcess {} routed via EndEvent {} → {}",
                        node_iri, end_iri, next_iri
                    ),
                );
                ctx.insert(SEGWAY_NEXT_KEY.to_string(), next_iri);
            } else {
                log_backend(
                    "warn",
                    &format!(
                    "[executor] SubProcess {} has no Segway for EndEvent {} — continuing linearly",
                    node_iri, end_iri
                ),
                );
            }
        }

        return Ok(());
    };

    // Loop path: iterate over the collection stored in the parent control instance.
    let parent_self_iri = ctx.get("self").cloned().unwrap_or_default();
    let items = super::context::resolve_collection_property_values(
        ctx,
        &parent_self_iri,
        &collection_predicate,
        &executor,
    )
    .await?;

    if items.is_empty() {
        log_backend(
            "info",
            &format!(
            "[executor] SubProcess {} loop on '{}': collection empty — 0 iterations, continuing",
            node_iri, collection_predicate
        ),
        );
        return Ok(());
    }

    log_backend(
        "info",
        &format!(
            "[executor] SubProcess {} loop on '{}': {} items, sequential={}, max_concurrency={}",
            node_iri,
            collection_predicate,
            items.len(),
            is_sequential,
            max_concurrency
        ),
    );

    // Each iteration result: (child_control_instance_iri_or_empty, optional_error).
    let mut iteration_results: Vec<(String, Option<String>)> = Vec::with_capacity(items.len());

    if is_sequential {
        for (idx, item) in items.iter().enumerate() {
            let mut child_ctx = ctx.clone();
            child_ctx.insert("inputIRIs".to_string(), item.clone());
            child_ctx.insert("__iterationOf".to_string(), parent_self_iri.clone());
            child_ctx.insert("__iterationIndex".to_string(), idx.to_string());
            child_ctx.insert("__iterationTotal".to_string(), items.len().to_string());

            log_backend(
                "info",
                &format!(
                    "[executor] SubProcess {} loop iteration {}/{}: item={}",
                    node_iri,
                    idx + 1,
                    items.len(),
                    item
                ),
            );

            let outcome = Box::pin(run_process_with_context(app, &called, &mut child_ctx)).await;
            let child_self = child_ctx.get("self").cloned().unwrap_or_default();

            match outcome {
                Ok(_) => iteration_results.push((child_self, None)),
                Err(e) => {
                    log_backend(
                        "warn",
                        &format!(
                            "[executor] SubProcess {} loop iteration {} failed: {}",
                            node_iri,
                            idx + 1,
                            e
                        ),
                    );
                    iteration_results.push((child_self, Some(e)));
                }
            }
        }
    } else {
        // Parallel path: run up to max_concurrency iterations concurrently per window.
        // Uses chunked join_all (no Send required) instead of tokio::spawn.
        let total = items.len();
        for (chunk_start, chunk) in items.chunks(max_concurrency).enumerate() {
            let base_idx = chunk_start * max_concurrency;
            let mut child_ctxs: Vec<ExecutionContext> = chunk
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let mut c = ctx.clone();
                    c.insert("inputIRIs".to_string(), item.clone());
                    c.insert("__iterationOf".to_string(), parent_self_iri.clone());
                    c.insert("__iterationIndex".to_string(), (base_idx + i).to_string());
                    c.insert("__iterationTotal".to_string(), total.to_string());
                    c
                })
                .collect();

            for (i, ctx_ref) in child_ctxs.iter().enumerate() {
                log_backend(
                    "info",
                    &format!(
                        "[executor] SubProcess {} loop iteration {}/{}: item={}",
                        node_iri,
                        base_idx + i + 1,
                        total,
                        ctx_ref.get("inputIRIs").cloned().unwrap_or_default()
                    ),
                );
            }

            // Drive all futures in this window concurrently on the current task.
            // Each future has its own child_ctx so there is no shared mutable state.
            // AssertUnwindSafe + catch_unwind isolates panics inside a single iteration:
            // a panic is mapped to Err for that slot and the join_all continues normally.
            let futures: Vec<_> = child_ctxs
                .iter_mut()
                .map(|c| {
                    let fut = Box::pin(run_process_with_context(app, &called, c));
                    std::panic::AssertUnwindSafe(fut).catch_unwind()
                })
                .collect();

            let chunk_results = futures_util::future::join_all(futures).await;

            for (i, unwind_result) in chunk_results.into_iter().enumerate() {
                let child_self = child_ctxs[i].get("self").cloned().unwrap_or_default();
                let outcome: Result<Option<String>> = match unwind_result {
                    Ok(r) => r,
                    Err(panic_payload) => {
                        let msg = panic_payload
                            .downcast_ref::<&str>()
                            .copied()
                            .or_else(|| panic_payload.downcast_ref::<String>().map(|s| s.as_str()))
                            .unwrap_or("unknown panic");
                        Err(format!("iteration panicked: {}", msg))
                    }
                };
                match outcome {
                    Ok(_) => iteration_results.push((child_self, None)),
                    Err(e) => {
                        log_backend(
                            "warn",
                            &format!(
                                "[executor] SubProcess {} loop iteration {} failed: {}",
                                node_iri,
                                base_idx + i + 1,
                                e
                            ),
                        );
                        iteration_results.push((child_self, Some(e)));
                    }
                }
            }
        }
    }

    // Link each child control instance back to the parent via foundation:iterationOf.
    let parent_self_for_link = parent_self_iri.clone();
    let children_for_link: Vec<String> = iteration_results
        .iter()
        .filter(|(iri, _)| !iri.is_empty())
        .map(|(iri, _)| iri.clone())
        .collect();

    if !children_for_link.is_empty() {
        let children_for_write = children_for_link.clone();
        let _ = executor
            .write({
                let parent_self_for_link = parent_self_for_link.clone();
                move |conn| {
                    for child_iri in &children_for_write {
                        Individual::add_iri_value(
                            conn,
                            child_iri,
                            "foundation:iterationOf",
                            &parent_self_for_link,
                            "process_automation",
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    Ok(String::new())
                }
            })
            .await?;

        if let Some(worker) = app.try_state::<crate::commands::formula_worker::FormulaWorker>() {
            for child_iri in children_for_link {
                let jobs = crate::commands::formula_worker::create_instance_recalc_jobs(
                    executor.inner(),
                    &child_iri,
                    "foundation:iterationOf",
                )
                .await?;
                for job in jobs {
                    if let Err(error) = worker.enqueue(job, vec![], vec![]) {
                        log_backend(
                            "error",
                            &format!(
                                "formula job enqueue failed for iteration {child_iri}: {error}"
                            ),
                        );
                    }
                }
            }
        }
    }

    let failure_count = iteration_results
        .iter()
        .filter(|(_, e)| e.is_some())
        .count();
    if failure_count > 0 {
        log_backend("warn", &format!(
            "[executor] SubProcess {} loop completed: {}/{} iterations failed (errors captured for US3 aggregation)",
            node_iri, failure_count, iteration_results.len()
        ));
    } else {
        log_backend(
            "info",
            &format!(
                "[executor] SubProcess {} loop completed: all {} iterations succeeded",
                node_iri,
                iteration_results.len()
            ),
        );
    }

    Ok(())
}

/// Dispatches an AI task (ServiceTask or ScriptTask) and returns its output string.
async fn dispatch_ai_task(
    app: &AppHandle,
    process_iri: &str,
    node_iri: &str,
    node_type: &str,
    ctx: &ExecutionContext,
) -> Result<String> {
    let executor = app.state::<DbExecutor>();

    let (label, description) = executor
        .read({
            let node_iri = node_iri.to_string();
            move |conn| {
                let label = query::get_by_entity_predicate(conn, &node_iri, "rdfs:label")
                    .map_err(|e| e.to_string())?
                    .triples
                    .first()
                    .and_then(|t| t.object.as_literal())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| node_iri.clone());

                let description = query::get_by_entity_predicate(conn, &node_iri, "rdfs:comment")
                    .map_err(|e| e.to_string())?
                    .triples
                    .first()
                    .and_then(|t| t.object.as_literal())
                    .map(|s| s.to_string())
                    .unwrap_or_default();

                Ok((label, description))
            }
        })
        .await?;

    let resolved_description = interpolate(&description, ctx);

    log_backend(
        "info",
        &format!(
            "[executor] Dispatching {} '{}' ({}) in process {} — description: {}",
            node_type, label, node_iri, process_iri, resolved_description
        ),
    );

    Ok(format!("output_of_{}", node_iri))
}

async fn resume_workflow_execution(app: &AppHandle, exec_iri: &str) -> Result<()> {
    let executor = app.state::<DbExecutor>();

    if raw_limit::recover(&executor, exec_iri).await? {
        return Ok(());
    }

    let result = executor
        .read({
            let exec_iri = exec_iri.to_string();
            move |conn| {
                let process_iri =
                    crate::owl::get_iri_property(conn, &exec_iri, "foundation:executesProcess")
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("Execution {} has no executesProcess", exec_iri))?;

                let step_iris = crate::owl::get_all_iri_properties(
                    conn,
                    &exec_iri,
                    "foundation:hasStepExecutions",
                )
                .unwrap_or_default();

                for step_iri in step_iris {
                    let status =
                        crate::owl::get_iri_property(conn, &step_iri, "foundation:hasStatus")
                            .map_err(|e| e.to_string())?;
                    if status.as_deref() != Some("foundation:InProgress") {
                        continue;
                    }
                    let node_iri =
                        crate::owl::get_iri_property(conn, &step_iri, "foundation:executesStep")
                            .map_err(|e| e.to_string())?
                            .ok_or_else(|| format!("Step {} has no executesStep", step_iri))?;
                    let ctx_json = crate::owl::get_literal_property(
                        conn,
                        &step_iri,
                        "foundation:inputContext",
                    )
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| "{}".to_string());
                    let skip_json = crate::owl::get_literal_property(
                        conn,
                        &step_iri,
                        "foundation:inputSkipSet",
                    )
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| "[]".to_string());
                    return Ok(Some((process_iri, step_iri, node_iri, ctx_json, skip_json)));
                }
                Ok(None)
            }
        })
        .await?;

    let Some((process_iri, step_iri, node_iri, ctx_json, skip_json)) = result else {
        executor
            .write({
                let exec_iri = exec_iri.to_string();
                move |conn| {
                    finish_execution_record(
                        conn,
                        &exec_iri,
                        Some("Interrupted: no recoverable step found"),
                    )
                }
            })
            .await?;
        return Ok(());
    };

    executor
        .write({
            let step_iri = step_iri.clone();
            move |conn| {
                finish_step_record(conn, &step_iri, None, Some("Interrupted: app was closed"))
            }
        })
        .await?;

    let mut ctx: ExecutionContext = serde_json::from_str(&ctx_json).unwrap_or_default();
    let skip_vec: Vec<String> = serde_json::from_str(&skip_json).unwrap_or_default();
    let skip_set: HashSet<String> = skip_vec.into_iter().collect();

    let control_self = executor
        .read({
            let exec_iri = exec_iri.to_string();
            move |conn| {
                crate::owl::get_iri_property(conn, &exec_iri, "foundation:controlInstance")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!(
                        "Execution {} has no controlInstance — cannot resume without a typed instance.",
                        exec_iri
                    ))
            }
        })
        .await?;
    ctx.insert("self".to_string(), control_self);

    log_backend(
        "info",
        &format!(
            "[executor] Resuming execution {} from node {} (skip_set: {} nodes)",
            exec_iri,
            node_iri,
            skip_set.len()
        ),
    );

    let mut started_payload = serde_json::json!({
        "processIri": process_iri,
        "executionIri": exec_iri,
        "resumed": true,
    });
    add_source_update_fields(&mut started_payload, &ctx);
    app.emit("automation-execution-started", started_payload)
        .ok();

    if let Some(active) = app.try_state::<ActiveExecutions>() {
        active.insert(exec_iri);
    }

    let (nodes, adjacency) = executor
        .read({
            let process_iri = process_iri.clone();
            move |conn| load_flow_nodes(conn, &process_iri)
        })
        .await?;

    let run_result = execute_nodes(
        app,
        &process_iri,
        exec_iri,
        nodes,
        adjacency,
        &mut ctx,
        skip_set,
        Some(node_iri),
    )
    .await;
    let cancelled_reason = ctx.get("__executionCancelled").cloned();

    if let Some(active) = app.try_state::<ActiveExecutions>() {
        active.remove(exec_iri);
    }

    executor
        .write({
            let exec_iri = exec_iri.to_string();
            let error = run_result.as_ref().err().cloned();
            let cancelled_reason = cancelled_reason.clone();
            move |conn| {
                if let Some(reason) = cancelled_reason.as_deref() {
                    finish_execution_cancelled_record(conn, &exec_iri, reason)?;
                } else {
                    finish_execution_record(conn, &exec_iri, error.as_deref())?;
                }
                let terminal_status = if cancelled_reason.is_some() {
                    STATUS_CANCELLED
                } else if error.is_none() {
                    STATUS_COMPLETED
                } else {
                    STATUS_FAILED
                };
                if let Ok(Some(ci_iri)) =
                    crate::owl::get_iri_property(conn, &exec_iri, "foundation:controlInstance")
                {
                    crate::owl::replace_all_property_iris(
                        conn,
                        &ci_iri,
                        "foundation:hasStatus",
                        &[terminal_status],
                        "process_automation",
                    )
                    .map_err(|e| e.to_string())?;
                }
                Ok(exec_iri)
            }
        })
        .await?;

    let finished_status = if cancelled_reason.is_some() {
        "cancelled"
    } else if run_result.is_ok() {
        "completed"
    } else {
        "failed"
    };
    let mut finished_payload = serde_json::json!({
        "processIri": process_iri,
        "executionIri": exec_iri,
        "status": finished_status,
        "error": run_result.as_ref().err().map(|e| e.as_str()),
    });
    add_source_update_fields(&mut finished_payload, &ctx);
    app.emit("automation-execution-finished", finished_payload)
        .ok();

    run_result.map(|_| ())
}

pub async fn recover_interrupted_executions(app: &AppHandle) {
    let executor = match app.try_state::<DbExecutor>() {
        Some(e) => e,
        None => return,
    };

    let exec_iris: Vec<String> = executor
        .read(|conn| {
            let all = crate::owl::find_entities_with_property(
                conn,
                "rdf:type",
                "foundation:WorkflowExecution",
            )
            .map_err(|e| e.to_string())?;
            let mut in_progress = Vec::new();
            for iri in all {
                if let Ok(Some(status)) =
                    crate::owl::get_iri_property(conn, &iri, "foundation:hasStatus")
                {
                    if status == "foundation:InProgress" {
                        in_progress.push(iri);
                    }
                }
            }
            Ok(in_progress)
        })
        .await
        .unwrap_or_default();

    let exec_iris: Vec<String> = exec_iris
        .into_iter()
        .filter(|iri| {
            app.try_state::<ActiveExecutions>()
                .map(|a| !a.contains(iri))
                .unwrap_or(true)
        })
        .collect();

    if exec_iris.is_empty() {
        return;
    }

    log_backend(
        "info",
        &format!(
            "[executor] Recovering {} interrupted execution(s)",
            exec_iris.len()
        ),
    );

    for exec_iri in exec_iris {
        if let Err(e) = resume_workflow_execution(app, &exec_iri).await {
            log_backend(
                "error",
                &format!("[executor] Failed to resume execution {}: {}", exec_iri, e),
            );
        }
    }
}

#[cfg(test)]
#[path = "executor_tests.rs"]
mod executor_tests;

#[cfg(test)]
#[test]
fn datasync_raw_guard_releases_after_scope_and_excludes_concurrent_owner() {
    let raw = "foundation:RawDataRecord_test_guard_exclusion";
    let first = try_acquire_datasync_raw_guard(raw).unwrap().expect("first owner");
    assert!(try_acquire_datasync_raw_guard(raw).unwrap().is_none());
    drop(first);
    assert!(try_acquire_datasync_raw_guard(raw).unwrap().is_some());
}
