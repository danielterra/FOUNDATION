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
}

#[derive(Default)]
struct Run {
    workflow: bool,
    processes: Vec<String>,
    started: bool,
    status: Option<String>,
    first_step: Option<String>,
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
            if run.first_step.is_some_and(|step| dry_steps.contains(&step)) {
                continue;
            }
            if !run.workflow || id.starts_with(PREVIEW_PREFIX) {
                continue;
            }
            if !id.starts_with(RUN_PREFIX)
                && !run.processes.iter().any(|s| Some(s) == process.as_ref())
            {
                continue;
            }
            if !run.started || run.processes.len() != 1 {
                h.unproven = true;
                continue;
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
        self.starts >= MAX_STARTS || (self.starts == 0 && legacy.unwrap_or(0) >= MAX_STARTS.into())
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
    if optional_i64(conn, raw, "foundation:retryCount")?.unwrap_or(0) < ordinal.into() {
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
