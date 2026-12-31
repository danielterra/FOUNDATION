//! The ledger is the set of started transform workflows linked to the RAW.
//! Older retryCount values include queue operations and are never debited.
// @story foundation:UserStory_1780503992254
// @traceability-gap missing-ac Actual RAW starts and terminal limit (foundation:Solution_1798584099109).
use super::{
    optional_i64, optional_iri, optional_literal, required_iri, Connection, Individual, Object,
    SOURCE_PREDICATE, STATUS_PENDING, STATUS_PREDICATE,
};
use crate::owl;
use std::collections::HashMap;

pub(crate) const MAX_STARTS: u32 = 10;
pub(crate) const EXHAUSTED: &str = "datasync_raw_attempt_limit";
pub(crate) const RUN_PREFIX: &str = "foundation:WorkflowExecution_datasync_";
pub(crate) const PREVIEW_PREFIX: &str = "foundation:WorkflowExecution_preview_";

#[derive(Default)]
pub(crate) struct History {
    pub starts: u32,
    pub active: bool,
    pub completed: u32,
    pub unproven: bool,
    // Independent census for the operator. A link alone grants no retry.
    pub previews: u32,
    pub missing_start: u32,
    pub linked_starts: u32,
    pub linked_completed: u32,
}

#[derive(Default)]
struct Run {
    workflow: bool,
    processes: Vec<String>,
    started: bool,
    status: Option<String>,
    first_step: Option<String>,
}

enum Evidence {
    Transform,
    Other,
    Uncertain,
}

// The original process edge can disappear when an automation definition
// is replaced. Resolve it at the trigger transaction, without restoring or
// modifying any historical data. A retained typed transform control and a
// reciprocal RAW binding also survive retirement of a process identity.
fn transform_evidence(
    conn: &Connection,
    source: &str,
    process: Option<&str>,
    raw: &str,
    id: &str,
    run: &Run,
) -> Result<Evidence, String> {
    use Evidence::*;
    if run.processes.len() > 1 {
        return Ok(Uncertain);
    }
    if id.starts_with(RUN_PREFIX) {
        return Ok(Transform);
    }
    let Some(expected) = process else {
        return Ok(Uncertain);
    };
    if run.processes.first().map(String::as_str) == Some(expected) {
        return Ok(Transform);
    }
    let tx = owl::current_snapshot_tx(conn)?;
    let at = |predicate: &str, snapshot| {
        owl::entity_predicate_values_as_of(conn, id, predicate, snapshot).map_err(|e| e.to_string())
    };
    let trigger = at("foundation:triggeredBy", tx)?;
    let [edge] = trigger.as_slice() else {
        return Ok(Uncertain);
    };
    if edge.object.as_iri() != Some(raw) {
        return Ok(Uncertain);
    }
    // A source may have replaced the transform since this run. Use the
    // binding in force when it started. An unrelated process is not a debit.
    let binding =
        owl::entity_predicate_values_as_of(conn, source, "foundation:transformAutomation", edge.tx)
            .map_err(|e| e.to_string())?;
    let prior = match binding.as_slice() {
        [v] => v.object.as_iri(),
        [] => None,
        _ => return Ok(Uncertain),
    };
    let matches = |candidate: &str| candidate == expected || Some(candidate) == prior;
    let original = at("foundation:executesProcess", edge.tx)?;
    let original = match original.as_slice() {
        [triple] => triple.object.as_iri(),
        [] => None,
        _ => return Ok(Uncertain),
    };
    if original.is_some_and(matches) {
        return Ok(Transform);
    }
    let different = !run.processes.is_empty() || original.is_some();
    // Some earlier executions only recorded a step or typed control.
    // A step must point back to this run and belong to the selected process.
    let one = |subject: &str, predicate: &str| -> Result<Option<String>, String> {
        let mut links =
            owl::get_all_iri_properties(conn, subject, predicate).map_err(|e| e.to_string())?;
        Ok(if links.len() == 1 { links.pop() } else { None })
    };
    if let Some(control) = one(id, "foundation:controlInstance")? {
        let typed = owl::has_property_iri(
            conn,
            &control,
            "rdf:type",
            "foundation:DataSyncTransformExecution",
        );
        // A custom control class only disambiguates missing edges. An
        // arbitrary workflow of that same class may be a different process.
        let custom = !different
            && one(expected, "foundation:controlClass")?
                .is_some_and(|class| owl::has_property_iri(conn, &control, "rdf:type", &class));
        if typed || custom {
            let selected =
                owl::get_all_iri_properties(conn, &control, "foundation:selectedDataSyncRawRecord")
                    .map_err(|e| e.to_string())?;
            // An interrupted transform may have started before step one
            // could set selectedDataSyncRawRecord on its control.
            if selected == [raw]
                || (selected.is_empty()
                    && typed
                    && run.first_step.is_none()
                    && run.status.as_deref() == Some("foundation:Status_1772993026091"))
            {
                return Ok(Transform);
            }
            if typed {
                // A shared control or a replaced selection alone cannot
                // authorize another start. Check independent step evidence.
                return Ok(if reciprocal_step(conn, id, run, matches)? {
                    Transform
                } else {
                    Uncertain
                });
            }
        }
    }
    if different {
        return Ok(Other);
    }
    if reciprocal_step(conn, id, run, matches)? {
        return Ok(Transform);
    }
    Ok(Uncertain)
}

fn reciprocal_step(
    conn: &Connection,
    id: &str,
    run: &Run,
    matches: impl Fn(&str) -> bool,
) -> Result<bool, String> {
    let Some(step) = run.first_step.as_deref() else {
        return Ok(false);
    };
    let values = |subject: &str, predicate: &str| {
        owl::get_all_iri_properties(conn, subject, predicate).map_err(|e| e.to_string())
    };
    if values(step, "foundation:belongsToExecution")? != [id] {
        return Ok(false);
    }
    let nodes = values(step, "foundation:executesStep")?;
    let [node] = nodes.as_slice() else {
        return Ok(false);
    };
    Ok(matches!(values(node,"foundation:partOfProcess")?.as_slice(),[owner] if matches(owner)))
}

// A DataSource can change its transform. New dedicated execution identities
// remain chargeable across that change. For older records require evidence
// that the workflow ran the configured transform, not a different automation.
pub(crate) fn history(conn: &Connection, source: &str, raw: &str) -> Result<History, String> {
    let process = optional_iri(conn, source, "foundation:transformAutomation")?;
    let mut links = owl::find_entities_with_property(conn, "foundation:triggeredBy", raw)
        .map_err(|e| e.to_string())?;
    links.sort_unstable();
    links.dedup();
    let mut h = History::default();
    for ids in links.chunks(250) {
        let mut runs: HashMap<String, Run> = HashMap::new();
        for (id, p, v) in owl::get_predicates_for_subjects(
            conn,
            ids,
            &[
                "rdf:type",
                "foundation:executesProcess",
                "foundation:hasStartTime",
                "foundation:hasStepExecutions",
                "foundation:hasStatus",
            ],
        )
        .map_err(|e| e.to_string())?
        {
            let run = runs.entry(id).or_default();
            match p.as_str() {
                "rdf:type" => run.workflow |= v.as_iri() == Some("foundation:WorkflowExecution"),
                "foundation:executesProcess" => {
                    if let Object::Iri(x) = v {
                        run.processes.push(x)
                    }
                }
                "foundation:hasStartTime" => run.started = true,
                // The projection is newest-first per subject and predicate.
                "foundation:hasStepExecutions" => run.first_step = v.as_iri().map(str::to_owned),
                "foundation:hasStatus" => run.status = v.as_iri().map(str::to_owned),
                _ => {}
            }
        }
        // Older previews shared the same identity format as real runs. Read
        // only their initial dryRun flag. Never log or retain the context.
        let legacy: Vec<_> = runs
            .iter()
            .filter(|(id, run)| {
                run.workflow && !id.starts_with(RUN_PREFIX) && !id.starts_with(PREVIEW_PREFIX)
            })
            .filter_map(|(_, run)| run.first_step.clone())
            .collect();
        let mut dry_steps = std::collections::HashSet::new();
        for (step, _, object) in
            owl::get_predicates_for_subjects(conn, &legacy, &["foundation:inputContext"])
                .map_err(|e| e.to_string())?
        {
            #[derive(serde::Deserialize)]
            struct Flags {
                #[serde(rename = "dryRun")]
                dry: Option<String>,
            }
            if let Object::Literal { value, .. } = object {
                if serde_json::from_str::<Flags>(&value)
                    .ok()
                    .and_then(|f| f.dry)
                    .as_deref()
                    == Some("true")
                {
                    dry_steps.insert(step);
                }
            }
        }
        for (id, run) in runs {
            if !run.workflow {
                continue;
            }
            if id.starts_with(PREVIEW_PREFIX)
                || run
                    .first_step
                    .as_ref()
                    .is_some_and(|step| dry_steps.contains(step))
            {
                h.previews += 1;
                continue;
            }
            if !run.started {
                h.missing_start += 1;
            }
            if run.started {
                h.linked_starts = h
                    .linked_starts
                    .checked_add(1)
                    .ok_or("Workflow count overflow")?;
                if run.status.as_deref() == Some("foundation:Completed") {
                    h.linked_completed += 1;
                }
            }
            match transform_evidence(conn, source, process.as_deref(), raw, &id, &run)? {
                Evidence::Other => continue,
                Evidence::Transform if run.started => {}
                _ => {
                    h.unproven = true;
                    continue;
                }
            }
            h.starts = h.starts.checked_add(1).ok_or("Workflow count overflow")?;
            match run.status.as_deref() {
                Some("foundation:InProgress") => h.active = true,
                Some("foundation:Completed") => h.completed += 1,
                None => h.unproven = true,
                _ => {}
            }
        }
    }
    Ok(h)
}

impl History {
    pub(crate) fn exhausted(&self, legacy: Option<i64>) -> bool {
        self.starts >= MAX_STARTS
            || (self.starts == 0 && legacy.unwrap_or(0) >= i64::from(MAX_STARTS))
    }
}

pub(crate) fn retry_allowed(conn: &Connection, source: &str, raw: &str) -> Result<bool, String> {
    let h = history(conn, source, raw)?;
    // Never reopen an old exhausted Error if evidence has been lost.
    Ok(!h.active && !h.unproven && !h.exhausted(optional_i64(conn, raw, "foundation:retryCount")?))
}

// Called only inside the transaction that also creates the execution,
// its triggeredBy edge and control. Reuse is checked before this point.
// Returning false commits recovery of a previously interrupted tenth run.
pub(crate) fn reserve(conn: &mut Connection, raw: &str, process: &str) -> Result<bool, String> {
    if conn.is_autocommit() {
        return Err("RAW start requires a transaction".into());
    }
    let source = required_iri(conn, raw, SOURCE_PREDICATE)?;
    if required_iri(conn, &source, "foundation:transformAutomation")? != process
        || required_iri(conn, raw, STATUS_PREDICATE)? != STATUS_PENDING
    {
        return Err("RAW no longer Pending under the selected transform".into());
    }
    let h = history(conn, &source, raw)?;
    if h.active {
        return Err(crate::process_automation::executor::DATASYNC_RAW_BUSY_ERROR.into());
    }
    if h.unproven {
        return Err("Incomplete RAW workflow evidence".into());
    }
    if h.starts >= MAX_STARTS {
        let reason = optional_literal(conn, raw, "foundation:transformError")?
            .unwrap_or_else(|| "transform_interrupted_without_result".into());
        super::mark_raw_error(conn, raw, &reason)?;
        return Ok(false);
    }
    let deadline = optional_literal(conn, raw, "foundation:rawNextRetryAt")?;
    if !super::raw_retry_is_eligible(deadline.as_deref(), chrono::Utc::now())? {
        return Err("RAW retry is not due".into());
    }
    if deadline.is_some() {
        Individual::clear_property(conn, raw, "foundation:rawNextRetryAt", "data_sync")
            .map_err(|e| e.to_string())?;
    }
    // Mirror the real ordinal for new records. Retain larger historical
    // counters unchanged. The immutable execution links are authoritative.
    let ordinal = h.starts + 1;
    if optional_i64(conn, raw, "foundation:retryCount")?.unwrap_or(0) < i64::from(ordinal) {
        super::write_retry_count(conn, raw, ordinal)?;
    }
    Ok(true)
}

pub(crate) fn finish_pending(
    conn: &mut Connection,
    source: &str,
    raw: &str,
    reason: &str,
) -> Result<(), String> {
    if optional_iri(conn, raw, SOURCE_PREDICATE)?.as_deref() != Some(source)
        || optional_iri(conn, raw, STATUS_PREDICATE)?.as_deref() != Some(STATUS_PENDING)
        || optional_literal(conn, raw, "foundation:rawNextRetryAt")?.is_some()
    {
        return Ok(());
    }
    super::defer_raw_retry_in_transaction(conn, source, raw, reason, chrono::Utc::now())
}
