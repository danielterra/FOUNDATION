//! Reconcile the immutable source with the last committed result for each field.
// @bug foundation:Bug_1798653908629
// @ac foundation:AcceptanceCriterion_1798653908981
use super::*;
use crate::core_ontology::materialization::{
    append_formula_result_if_fresh, append_formula_waiting_if_fresh, formula_materialization_iri,
};
use crate::owl::{get_all_iri_properties, get_literal_property, DbExecutor};
use foundation_core::owl::materialization::dependencies_changed_since;

type Dependencies = Vec<(Option<String>, String)>;

pub(super) fn owns_field(conn: &Connection, owner: &str, property: &str) -> Result<bool, String> {
    let types = get_all_iri_properties(conn, owner, "rdf:type").map_err(|e| e.to_string())?;
    let domains = get_all_iri_properties(conn, property, "rdfs:domain").map_err(|e| e.to_string())?;
    if types.is_empty() {
        return Ok(false);
    }
    if domains.is_empty() || types.iter().any(|t| domains.contains(t)) {
        return Ok(true);
    }
    for kind in types {
        let ancestors = crate::owl::Class::get_ancestor_iris(conn, &kind).map_err(|e| e.to_string())?;
        if ancestors.iter().any(|t| domains.contains(t)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn literal(conn: &Connection, subject: &str, predicate: &str) -> Result<Option<String>, String> {
    get_literal_property(conn, subject, predicate).map_err(|e| e.to_string())
}

// A marker records a past observation. Never equate its presence, or a numeric
// zero, with proof that the current inputs were evaluated.
pub(super) fn field_state(
    conn: &Connection,
    owner: &str,
    property: &str,
) -> Result<&'static str, String> {
    scalar_state(conn, owner, property, true)
}

fn scalar_state(
    conn: &Connection, owner: &str, property: &str, allow_evaluation: bool,
) -> Result<&'static str, String> {
    let marker = formula_materialization_iri(owner, property);
    let facts = crate::owl::query_by_entity(conn, &marker).map_err(|e| e.to_string())?.triples;
    let fact = |predicate: &str| facts.iter()
        .filter(|t| t.predicate == predicate)
        .max_by_key(|t| t.tx);
    let Some(stamp) = fact("foundation:sourceSnapshotTx") else {
        return Ok("pending");
    };
    let Some(snapshot) = stamp.object.as_literal().and_then(|s| s.parse::<i64>().ok()) else {
        return Ok("pending");
    };
    if snapshot < 0 || snapshot > stamp.tx || !owns_field(conn, owner, property)?
        || fact("foundation:materializationSubject").and_then(|t| t.object.as_iri()) != Some(owner)
        || fact("foundation:materializationProperty").and_then(|t| t.object.as_iri()) != Some(property)
    {
        return Ok("pending");
    }
    let Some(dependencies) = dependency_keys(conn, owner, property, Some(stamp.tx), allow_evaluation)? else {
        return Ok("pending");
    };
    if dependencies_changed_since(conn, snapshot, &dependencies)? {
        return Ok("pending");
    }
    let state = fact("foundation:materializationState").and_then(|t| t.object.as_literal());
    let output = crate::owl::query_by_entity_predicate(conn, owner, property)
        .map_err(|e| e.to_string())?.triples;
    Ok(match state.as_deref() {
        Some("current") if output.len() == 1 && output[0].tx <= stamp.tx => "current",
        Some("awaiting_input") if output.is_empty() => "awaiting_input",
        Some("failed") => "failed",
        _ => "pending",
    })
}

pub(super) fn checkpoint_matches(
    conn: &Connection, owner: &str, property: &str, checkpoint: &str,
) -> bool {
    let Some(stamp) = latest_current_tx(conn, checkpoint, "foundation:processedThroughTx") else {
        return false;
    };
    latest_current_tx(conn, owner, property).is_some_and(|tx| tx <= stamp)
        && [("foundation:checkpointForInstance", owner), ("foundation:checkpointForProperty", property)]
            .iter().all(|(predicate, expected)| {
                get_all_iri_properties(conn, checkpoint, predicate)
                    .is_ok_and(|ids| ids.len() == 1 && ids[0] == *expected)
            })
}

pub(super) fn observed_state(
    conn: &Connection, owner: &str, property: &str,
) -> Result<&'static str, String> {
    inspect_state(conn, owner, property, true)
}

pub(super) fn inspect_state(
    conn: &Connection, owner: &str, property: &str, allow_evaluation: bool,
) -> Result<&'static str, String> {
    if resolve_calculated_kind(conn, property) == ComputedPropertyKind::Aggregation {
        let Some(expression) = literal(conn, property, "foundation:aggregation")? else {
            return Ok("pending");
        };
        let Ok(call) = crate::owl::aggregation::parse_aggregation_call(&expression) else {
            return scalar_state(conn, owner, property, allow_evaluation);
        };
        if call.temporal.is_some() || call.func == crate::owl::aggregation::AggregationFunc::Count {
            let checkpoint = calculated_checkpoint_iri(owner, property);
            let Some(tx) = current_integer(conn, &checkpoint, "foundation:processedThroughTx") else {
                return Ok("pending");
            };
            let Some(dependencies) = dependency_keys(conn, owner, property, Some(tx), allow_evaluation)? else {
                return Ok("pending");
            };
            if tx < 0 || tx > crate::owl::current_snapshot_tx(conn)?
                || !owns_field(conn, owner, property)?
                || !checkpoint_matches(conn, owner, property, &checkpoint)
                || dependencies_changed_since(conn, tx, &dependencies)?
                || (call.temporal.is_some() && !temporal::timer_is_current(conn, &checkpoint))
            {
                return Ok("pending");
            }
            return Ok("current");
        }
    }
    scalar_state(conn, owner, property, allow_evaluation)
}

// Core can read a stored calculated operand before evaluating its expression.
// Refuse to certify a downstream result based on an obsolete stored value.
pub(super) fn validate_inputs(conn: &Connection, owner: &str, property: &str) -> Result<(), String> {
    use foundation_core::owl::formula::{extract_references, validate_no_cycle};
    let expression = literal(conn, property, "foundation:formula")?.ok_or("missing formula")?;
    validate_no_cycle(conn, property, &expression).map_err(|e| e.to_string())?;
    for input in extract_references(&expression) {
        if (literal(conn, &input, "foundation:formula")?.is_some()
            || literal(conn, &input, "foundation:aggregation")?.is_some())
            && literal(conn, owner, &input)?.is_some()
            && observed_state(conn, owner, &input)? != "current"
        {
            return Err("unverified calculated operand".into());
        }
    }
    Ok(())
}

pub(super) async fn materialize_scalar(
    executor: &DbExecutor,
    owner: &str,
    property: &str,
    force: bool,
    ensure_generation: &(impl Fn() -> Result<(), MaterializationTerminal> + Sync),
) -> Result<bool, MaterializationTerminal> {
    use MaterializationTerminal::{Cancelled, Failed};
    for _ in 0..8 {
        let instance = owner.to_owned();
        let prop = property.to_owned();
        let candidate = executor.read(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                // A queued IRI may have been absorbed before this read, including
                // between a snapshot conflict and its retry.
                if !owns_field(conn, &instance, &prop)?
                    || (literal(conn, &prop, "foundation:formula")?.is_none()
                        && literal(conn, &prop, "foundation:aggregation")?.is_none())
                {
                    return Ok(None);
                }
                if !force && matches!(field_state(conn, &instance, &prop)?, "current" | "awaiting_input") {
                    return Ok(Some(None));
                }
                let Some(dependencies) = formula_dependency_keys(conn, &instance, &prop, None)? else {
                    // Preserve the last confirmed value. The query worker will
                    // wake the aggregate even on the first confirmed empty set.
                    return Ok(Some(None));
                };
                let kind = resolve_calculated_kind(conn, &prop);
                let datatype = resolve_calculated_datatype(conn, &prop);
                let value = evaluate_formula_for_instance(conn, &instance, &prop);
                Ok(Some(Some((snapshot, dependencies, kind, datatype, value))))
            })
        }).await.map_err(Failed)?;
        ensure_generation()?;
        let Some(candidate) = candidate else {
            return Err(Cancelled("calculated field owner no longer applies".into()));
        };
        let Some((snapshot, dependencies, kind, datatype, value)) = candidate else {
            return Ok(false);
        };
        let write = match value {
            Ok(value) if kind == ComputedPropertyKind::Formula => {
                append_formula_result_if_fresh(executor, owner.into(), property.into(),
                    value, datatype, snapshot, dependencies).await
            }
            Ok(value) => {
                crate::core_ontology::materialization::append_aggregate_if_fresh(
                    executor, owner.into(), property.into(), value, datatype, snapshot, dependencies,
                ).await
            }
            Err(error) if is_missing_formula_input(&error) && kind == ComputedPropertyKind::Formula => {
                append_formula_waiting_if_fresh(executor, owner.into(), property.into(),
                    snapshot, dependencies).await
            }
            Err(error) => {
                if transient_database_error(&error) {
                    return Err(Failed(error));
                }
                match record_failure(executor, owner, property, snapshot, dependencies).await {
                    Ok(()) => return Err(Failed(error)),
                    Err(error) => Err(error),
                }
            }
        };
        match write {
            Ok(_) => return Ok(true),
            Err(e) if e.starts_with("calculated-property snapshot conflict") => {
                tokio::task::yield_now().await;
            }
            Err(e) => return Err(Failed(e)),
        }
    }
    Err(Failed("calculated-property snapshot conflict: inputs remained contended".into()))
}

// Keep the last value for inspection. No error text or source data is persisted.
async fn record_failure(
    executor: &DbExecutor, owner: &str, property: &str, snapshot: i64, deps: Dependencies,
) -> Result<(), String> {
    let (owner, property) = (owner.to_owned(), property.to_owned());
    executor.write(move |conn| {
        crate::owl::with_transaction(conn, |conn| {
            if !owns_field(conn, &owner, &property)? || dependencies_changed_since(conn, snapshot, &deps)? {
                return Err("calculated-property snapshot conflict: failure superseded".into());
            }
            if field_state(conn, &owner, &property)? == "failed" {
                return Ok(String::new());
            }
            crate::core_ontology::materialization::record_observation(
                conn, &owner, &property, snapshot, "failed",
            )?;
            Ok(String::new())
        })
    }).await.map(|_| ())
}

use crate::core_ontology::calculated_checkpoint::{read_recovery_cursor, save_recovery_cursor};
use crate::owl::{RecordListCursor, RecordListQuery};

#[derive(Clone, Debug, Default, serde::Deserialize, Serialize)]
struct Progress {
    snapshot: i64,
    property: String,
    domain: String,
    after: Option<(i64, String)>,
    domain_done: bool,
    examined: usize,
    committed: usize,
    failed: usize,
    finished: bool,
}

impl Progress {
    async fn save(&self, executor: &DbExecutor) -> Result<(), String> {
        save_recovery_cursor(executor, serde_json::to_string(self).map_err(|e| e.to_string())?).await
    }
}

struct Page {
    jobs: Vec<NewFormulaRecalcJob>,
    next: Option<(i64, String)>,
    examined: usize,
    recovered: usize,
}

// COUNT and temporal fields have their own atomic watermark. Their timers
// must also be restored once after app startup.
fn verified(
    conn: &Connection,
    owner: &str,
    property: &StartupCalculatedProperty,
) -> Result<Option<i64>, String> {
    let p = &property.property_iri;
    if !matches!(observed_state(conn, owner, p)?, "current" | "awaiting_input") {
        return Ok(None);
    }
    let (marker, stamp) = if property.temporal || count_aggregation_source(conn, p).is_some() {
        (calculated_checkpoint_iri(owner, p), "foundation:processedThroughTx")
    } else {
        (formula_materialization_iri(owner, p), "foundation:sourceSnapshotTx")
    };
    Ok(latest_current_tx(conn, &marker, stamp))
}

fn page(
    conn: &Connection,
    property: &StartupCalculatedProperty,
    progress: &Progress,
    restore_timers: bool,
) -> Result<Page, String> {
    let cursor = progress.after.as_ref().map(|(tx, owner)| RecordListCursor {
        creation_tx: *tx,
        subject: owner.clone(),
    });
    let records = crate::owl::list_records_keyset_page(conn, RecordListQuery {
        type_predicate: "rdf:type",
        class_iri: &progress.domain,
        parent_predicate: "foundation:materializationProperty",
        parent_iri: None,
        state_predicate: "foundation:materializationState",
        state_iri: None,
        snapshot_tx: Some(progress.snapshot),
        after_tx: None,
        limit: STARTUP_RECALC_PAGE_SIZE,
    }, cursor.as_ref()).map_err(|e| e.to_string())?;
    if records.has_more && records.next_cursor.is_none() {
        return Err("formula recovery page missing continuation".into());
    }
    let mut result = Page {
        jobs: Vec::new(),
        next: records.next_cursor.map(|c| (c.creation_tx, c.subject)),
        examined: 0,
        recovered: 0,
    };
    let p = &property.property_iri;
    for item in records.items {
        let owner = item.iri;
        // Select the first matching domain. No growing cross-page set.
        if property.domains.len() > 1 {
            let types = crate::owl::entity_predicate_values_as_of(conn, &owner, "rdf:type", progress.snapshot)
                .map_err(|e| e.to_string())?;
            let first = property.domains.iter().find(|d| types.iter()
                .any(|t| t.object.as_iri() == Some(d.as_str())));
            if first != Some(&progress.domain) {
                continue;
            }
        }
        result.examined += 1;
        if !(restore_timers && property.temporal) {
            if let Some(tx) = verified(conn, &owner, property)? {
                // An interrupted page can already contain committed results.
                result.recovered += usize::from(tx > progress.snapshot);
                continue;
            }
        }
        result.jobs.push(NewFormulaRecalcJob {
            id: format!("startup_{}_{}_{}", progress.snapshot, p, owner),
            property_iri: p.clone(),
            property_label: Some(property.property_label.clone()),
            class_iri: progress.domain.clone(),
            class_label: None,
            instance_iri: Some(owner),
            startup_batch_id: None,
            startup_total_work: None,
        });
    }
    Ok(result)
}

async fn reconcile_page<R: Runtime>(
    app: &tauri::AppHandle<R>,
    executor: &DbExecutor,
    property: &StartupCalculatedProperty,
    batch_id: &str,
    page: &Page,
) -> Result<(usize, usize), String> {
    // One barrier per key. A semantic error cannot terminate its siblings.
    let outcomes = futures_util::future::join_all(page.jobs.iter().map(|job| {
        enqueue_startup_page(app, vec![job.clone()], batch_id)
    })).await;
    for error in outcomes.iter().filter_map(|r| r.as_ref().err()) {
        if transient_database_error(error) {
            return Err(error.clone());
        }
    }
    let property = property.clone();
    let jobs = page.jobs.clone();
    executor.read(move |conn| {
        crate::owl::with_read_snapshot(conn, |conn, _| {
            let mut committed = 0;
            let mut failed = 0;
            for (job, outcome) in jobs.iter().zip(outcomes) {
                let owner = job.instance_iri.as_deref().ok_or("missing formula recovery owner")?;
                if !owns_field(conn, owner, &property.property_iri)? {
                    continue;
                }
                // A writer can fail after committing. The durable state decides.
                if verified(conn, owner, &property)?.is_some() {
                    committed += 1;
                } else if formula_dependency_keys(conn, owner, &property.property_iri, None)?.is_none() {
                    // A pending upstream set is neither a committed result
                    // nor a failed field. It remains eligible on restart.
                    continue;
                } else if outcome.is_err() {
                    failed += 1;
                } else {
                    return Err("calculated-property snapshot conflict: recovery overtaken".into());
                }
            }
            Ok((committed, failed))
        })
    }).await
}

pub(super) async fn scan<R: Runtime>(
    app: &tauri::AppHandle<R>,
    executor: &DbExecutor,
    ids: &StartupRecoveryIds,
    completed: &AtomicU64,
) -> Result<usize, String> {
    let worker = app.try_state::<FormulaWorker>().ok_or("formula worker unavailable")?;
    let _guard = worker.recovery_gate.lock().await;
    let started = std::time::Instant::now();
    let (snapshot, saved) = executor.read(|conn| {
        crate::owl::with_read_snapshot(conn, |conn, tx| Ok((tx, read_recovery_cursor(conn)?)))
    }).await?;
    let saved = saved.and_then(|s| serde_json::from_str::<Progress>(&s).ok())
        .filter(|c| !c.finished && c.failed == 0 && c.snapshot >= 0 && c.snapshot <= snapshot);
    let resume = saved.is_some();
    let restore = !worker.timers_restored.load(Ordering::Acquire);
    let mut progress = saved.unwrap_or(Progress { snapshot, ..Progress::default() });
    // Finish the interrupted suffix first. Revisit the prefix at a fresh
    // snapshot to cover commits made while the process was down.
    for pass in 0..=usize::from(resume) {
        if pass > 0 {
            progress = Progress {
                snapshot: executor.current_snapshot_tx().await?,
                committed: progress.committed,
                ..Progress::default()
            };
        }
        let properties = executor.read(startup_calculated_properties).await?;
        let mut seeking = !progress.property.is_empty();
        for property in properties {
            for domain in &property.domains {
                let key = (&property.property_iri, domain);
                let position = (&progress.property, &progress.domain);
                if seeking {
                    if key != position {
                        continue;
                    }
                    seeking = false;
                    if progress.domain_done {
                        continue;
                    }
                }
                if key != position {
                    progress.property = property.property_iri.clone();
                    progress.domain = domain.clone();
                    progress.after = None;
                    progress.domain_done = false;
                }
                loop {
                    let page = executor.read({
                        let state = progress.clone();
                        let prop = property.clone();
                        move |conn| crate::owl::with_read_snapshot(conn, |conn, _| {
                            page(conn, &prop, &state, restore && (!resume || pass > 0))
                        })
                    }).await?;
                    if !page.jobs.is_empty() {
                        // Persist the start before dispatch, including the first
                        // page. Only the confirmed end can move the cursor.
                        progress.save(executor).await?;
                        let (ok, failed) = reconcile_page(app, executor, &property, &ids.batch_id, &page).await?;
                        progress.committed += ok;
                        progress.failed += failed;
                    }
                    progress.committed += page.recovered;
                    progress.examined += page.examined;
                    progress.after = page.next;
                    progress.domain_done = progress.after.is_none();
                    completed.store(progress.committed as u64, Ordering::Release);
                    if !page.jobs.is_empty() || !progress.domain_done {
                        progress.save(executor).await?;
                    }
                    if progress.domain_done {
                        break;
                    }
                }
            }
        }
    }
    progress.finished = progress.failed == 0;
    progress.save(executor).await?;
    crate::diagnostics::log_backend("info", &format!(
        "[FORMULA_WORKER] recovery snapshot={} examined={} committed={} failed={} resumed={resume} overflow_attempts_total={} duration_ms={}",
        progress.snapshot, progress.examined, progress.committed, progress.failed,
        worker.overflow_attempts.load(Ordering::Relaxed), started.elapsed().as_millis(),
    ));
    if progress.failed != 0 {
        return Err(format!("formula recovery has {} unresolved fields", progress.failed));
    }
    worker.timers_restored.store(true, Ordering::Release);
    Ok(progress.committed)
}

#[cfg(test)]
pub(super) fn test_jobs(conn: &Connection) -> Result<Vec<NewFormulaRecalcJob>, String> {
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    let mut jobs = vec![];
    for property in startup_calculated_properties(conn)? {
        for domain in &property.domains {
            let mut progress = Progress { snapshot, domain: domain.clone(), ..Progress::default() };
            loop {
                let next = page(conn, &property, &progress, true)?;
                jobs.extend(next.jobs);
                progress.after = next.next;
                if progress.after.is_none() {
                    break;
                }
            }
        }
    }
    Ok(jobs)
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
