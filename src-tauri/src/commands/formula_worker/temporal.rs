//! Temporal materialization uses the same formula jobs and commit path as scalar properties.
//! @story foundation:UserStory_1797955838984
//! @ac foundation:AcceptanceCriterion_1797955881481
//! @ac foundation:AcceptanceCriterion_1797955881524
//! @ac foundation:AcceptanceCriterion_1797955881541

use super::*;
use crate::owl::{
    aggregation::parse_aggregation_call,
    temporal_aggregation::{evaluate_temporal, PreviousSeries, TemporalResult},
    Object, Triple,
};
use chrono::{DateTime, Utc};

const TIMING: &str = "foundation:temporalCheckpoint";
const WATERMARK: &str = "foundation:processedThroughTx";

pub(super) fn definition(conn: &Connection, property: &str) -> Result<Option<String>, String> {
    let value = read_marker_value(conn, property, "foundation:aggregation");
    Ok(value.filter(|v| {
        v.trim_start().starts_with('{')
            && resolve_calculated_kind(conn, property) == ComputedPropertyKind::Aggregation
    }))
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Timing {
    as_of: String,
    next_wake: Option<String>,
}

fn calculate(
    conn: &Connection,
    owner: &str,
    property: &str,
    definition_text: &str,
    now: DateTime<Utc>,
    snapshot: i64,
) -> Result<(TemporalResult, bool), String> {
    if definition(conn, property)?.as_deref() != Some(definition_text)
        || resolve_calculated_datatype(conn, property) != "rdf:JSON"
    {
        return Err("Temporal aggregation definition changed or range is not rdf:JSON".into());
    }
    let domains = crate::owl::query_by_entity_predicate(conn, property, "rdfs:domain")
        .map_err(|e| e.to_string())?;
    if !crate::owl::query_by_entity_predicate(conn, owner, "rdf:type")
        .map_err(|e| e.to_string())?
        .triples
        .iter()
        .any(|t| {
            t.object.as_iri().is_some_and(|iri| {
                domains
                    .triples
                    .iter()
                    .any(|d| d.object.as_iri() == Some(iri))
            })
        })
    {
        return Err("Temporal aggregation owner is outside its domain".into());
    }
    let call = parse_aggregation_call(definition_text)?;
    let checkpoint = calculated_checkpoint_iri(owner, property);
    let existing = read_marker_value(conn, owner, property);
    let timing = read_marker_value(conn, &checkpoint, TIMING)
        .and_then(|json| serde_json::from_str::<Timing>(&json).ok());
    let watermark = current_integer(conn, &checkpoint, WATERMARK);
    let config_tx = count_configuration_tx(conn, owner, property, &call.source_prop);
    let previous = match (existing.as_deref(), timing.as_ref(), watermark, config_tx) {
        (Some(json), Some(timing), Some(tx), Some(config)) if tx >= config && tx <= snapshot => {
            let as_of = timing
                .as_of
                .parse::<DateTime<Utc>>()
                .map_err(|e| e.to_string())?;
            let next = timing
                .next_wake
                .as_deref()
                .map(str::parse::<DateTime<Utc>>)
                .transpose()
                .map_err(|e| e.to_string())?;
            if next.is_none_or(|due| due > now) && now >= as_of {
                let deps = call
                    .temporal_predicates()
                    .into_iter()
                    .map(|p| (None, p))
                    .collect::<Vec<_>>();
                if !foundation_core::owl::materialization::dependencies_changed_since(
                    conn, tx, &deps,
                )? {
                    return Ok((
                        TemporalResult {
                            json: json.to_owned(),
                            next_wake: next,
                            refreshed_buckets: 0,
                        },
                        false,
                    ));
                }
            }
            Some(PreviousSeries {
                json,
                processed_through: tx,
                as_of,
            })
        }
        _ => None,
    };
    evaluate_temporal(conn, owner, &call, now, snapshot, previous).map(|result| (result, true))
}

pub(super) async fn update(
    executor: &crate::owl::DbExecutor,
    owner: &str,
    property: &str,
    expression: &str,
    now: DateTime<Utc>,
) -> Result<TemporalResult, String> {
    let (instance, prop, definition_text) =
        (owner.to_owned(), property.to_owned(), expression.to_owned());
    let (snapshot, result, changed) = executor
        .read(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                let (result, changed) =
                    calculate(conn, &instance, &prop, &definition_text, now, snapshot)?;
                Ok((snapshot, result, changed))
            })
        })
        .await?;
    if !changed {
        return Ok(result);
    }
    commit(
        executor, owner, property, expression, now, snapshot, &result,
    )
    .await?;
    Ok(result)
}

async fn commit(
    executor: &crate::owl::DbExecutor,
    owner: &str,
    property: &str,
    expression: &str,
    now: DateTime<Utc>,
    snapshot: i64,
    result: &TemporalResult,
) -> Result<(), String> {
    let checkpoint = calculated_checkpoint_iri(owner, property);
    let timing = Timing {
        as_of: now.to_rfc3339(),
        next_wake: result.next_wake.map(|t| t.to_rfc3339()),
    };
    let mut facts = checkpoint_identity(&checkpoint, owner, property);
    facts.push(Triple::new(
        &checkpoint,
        WATERMARK,
        Object::Integer(snapshot),
    ));
    facts.push(Triple::new(
        &checkpoint,
        TIMING,
        Object::Literal {
            value: serde_json::to_string(&timing).map_err(|e| e.to_string())?,
            datatype: Some("rdf:JSON".into()),
            language: None,
        },
    ));
    // A newly related item may not have existed at read time. Guard the
    // predicates themselves, including retractions, in the serialized writer.
    let call = parse_aggregation_call(expression)?;
    let mut dependencies = vec![
        (call.source_prop.clone(), "rdfs:domain".into()),
        (owner.into(), "rdf:type".into()),
        (property.into(), "foundation:aggregation".into()),
        (property.into(), "foundation:formula".into()),
        (property.into(), "rdfs:range".into()),
        (property.into(), "rdfs:domain".into()),
        (checkpoint, WATERMARK.into()),
    ];
    dependencies.extend(
        call.temporal_predicates()
            .into_iter()
            .map(|p| (String::new(), p)),
    );
    foundation_core::owl::materialization::write_computed_property_if_snapshot_current(
        executor,
        owner.into(),
        property.into(),
        result.json.clone(),
        "rdf:JSON".into(),
        snapshot,
        dependencies,
        facts,
        ComputedPropertyKind::Aggregation,
        "foundation:formula".into(),
        "foundation:aggregation".into(),
    )
    .await
    .map_err(|error| {
        if error.starts_with("calculated-property snapshot conflict") {
            format!("temporal snapshot conflict: {error}")
        } else {
            error
        }
    })?;
    Ok(())
}

// Rehydrate active checkpoint timers through the normal startup scan. The
// current value and its persisted deadline are reused when nothing changed.
pub(super) fn recovery_page(
    conn: &Connection,
    property: &StartupCalculatedProperty,
    offset: usize,
) -> Result<(Vec<NewFormulaRecalcJob>, usize), String> {
    use foundation_core::eavto::query::{PropertyFilter, SortDirection, SortSpec};
    let filter = PropertyFilter::Compare(
        "foundation:checkpointForProperty",
        &property.property_iri,
        "=",
    );
    let (markers, _) = crate::owl::Individual::find_by_class_and_properties_with_options(
        conn,
        "foundation:CalculatedPropertyCheckpoint",
        &[filter],
        false,
        STARTUP_RECALC_PAGE_SIZE,
        offset,
        Some(&SortSpec {
            property_iri: "foundation:checkpointForInstance".into(),
            direction: SortDirection::Asc,
        }),
    )
    .map_err(|e| e.to_string())?;
    let scanned = markers.len();
    let mut jobs = Vec::new();
    for marker in markers {
        let Some(instance) = read_marker_iri(conn, &marker, "foundation:checkpointForInstance")
        else {
            continue;
        };
        let Some(domain) = crate::owl::query_by_entity_predicate(conn, &instance, "rdf:type")
            .map_err(|e| e.to_string())?
            .triples
            .into_iter()
            .filter_map(|t| t.object.as_iri().map(str::to_string))
            .find(|v| property.domains.contains(v))
        else {
            continue;
        };
        jobs.push(NewFormulaRecalcJob {
            id: format!("temporal_restore_{marker}"),
            class_iri: domain,
            class_label: None,
            property_iri: property.property_iri.clone(),
            property_label: Some(property.property_label.clone()),
            instance_iri: Some(instance),
            startup_batch_id: None,
            startup_total_work: None,
        });
    }
    Ok((jobs, scanned))
}

pub(super) fn schedule<R: Runtime>(
    app: &tauri::AppHandle<R>,
    job: &NewFormulaRecalcJob,
    generation: u64,
    instance: &str,
    next: Option<DateTime<Utc>>,
) {
    let Some(worker) = app.try_state::<FormulaWorker>() else {
        return;
    };
    let key = (job.property_iri.clone(), instance.to_owned());
    let mut timers = worker
        .temporal_wakes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(old) = timers.remove(&key) {
        old.abort()
    }
    let Some(due) = next else { return };
    let mut wake = job.clone();
    wake.instance_iri = Some(instance.to_owned());
    wake.startup_batch_id = None;
    wake.startup_total_work = None;
    wake.id = format!(
        "temporal_wake_{}_{}_{}",
        due.timestamp_millis(),
        job.property_iri,
        instance
    );
    let handle = app.clone();
    let task = tokio::spawn(async move {
        tokio::time::sleep((due - Utc::now()).to_std().unwrap_or_default()).await;
        if let Some(worker) = handle.try_state::<FormulaWorker>() {
            if worker.is_generation_current(&wake.property_iri, generation) {
                if let Err(error) = worker.enqueue(wake, vec![], vec![]) {
                    crate::diagnostics::log_backend(
                        "error",
                        &format!("[FORMULA_WORKER] temporal wake failed: {error}"),
                    );
                }
            }
        }
    });
    timers.insert(key, task.abort_handle());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn literal(s: &str) -> Object {
        Object::Literal {
            value: s.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        }
    }

    #[tokio::test]
    async fn temporal_aggregation_startup_materializes_without_checkpoint_and_rejects_stale_snapshot(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("startup.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let spec=json!({"expression":"COUNT({{p:parent}})","timestampProperty":"p:time","granularity":"minute","window":{"type":"fixed","start":"2026-12-22T12:00:00Z","end":"2026-12-22T12:02:00Z"}}).to_string();
        let iri = |v: &str| Object::Iri(v.into());
        let snapshot = crate::owl::assert_raw_triples(
            &mut conn,
            &[
                Triple::new("p:parent", "rdfs:domain", iri("p:Child")),
                Triple::new("p:series", "rdfs:domain", iri("p:Owner")),
                Triple::new("p:series", "rdfs:range", iri("rdf:JSON")),
                Triple::new("p:series", "foundation:aggregation", literal(&spec)),
                Triple::new("ex:owner", "rdf:type", iri("p:Owner")),
                Triple::new("ex:item", "rdf:type", iri("p:Child")),
                Triple::new("ex:item", "p:parent", iri("ex:owner")),
                Triple::new(
                    "ex:item",
                    "p:time",
                    Object::DateTime("2026-12-22T12:00:50Z".into()),
                ),
            ],
            "test",
        )
        .unwrap();
        let now = Utc::now();
        let stale = calculate(&conn, "ex:owner", "p:series", &spec, now, snapshot)
            .unwrap()
            .0;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stale.json).unwrap()[0]["value"],
            1
        );
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
        drop(conn);
        let executor = crate::owl::DbExecutor::new(Connection::open(&path).unwrap(), path.clone());
        let jobs = create_startup_recalc_jobs(&executor).await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].instance_iri.as_deref(), Some("ex:owner"));
        assert_eq!(jobs[0].property_iri, "p:series");
        // A concurrent write overtakes the initial evaluation before its commit.
        executor
            .write(|conn| {
                crate::owl::assert_raw_triples(
                    conn,
                    &[Triple::new(
                        "ex:item",
                        "p:time",
                        Object::DateTime("2026-12-22T12:01:50Z".into()),
                    )],
                    "test",
                )
                .map(|v| v.to_string())
            })
            .await
            .unwrap();
        let error = commit(
            &executor, "ex:owner", "p:series", &spec, now, snapshot, &stale,
        )
        .await
        .unwrap_err();
        assert!(transient_database_error(&error), "{error}");
        executor
            .read(|conn| {
                assert!(read_marker_value(conn, "ex:owner", "p:series").is_none());
                assert!(current_integer(
                    conn,
                    &calculated_checkpoint_iri("ex:owner", "p:series"),
                    WATERMARK
                )
                .is_none());
                Ok(())
            })
            .await
            .unwrap();
        let app = tauri::test::mock_app();
        app.manage(FormulaWorker::spawn(app.handle().clone(), executor.clone()));
        let ids = StartupRecoveryIds {
            trace_id: "test".into(),
            batch_id: "cold-start".into(),
        };
        let completed = AtomicU64::new(0);
        let processed = tokio::time::timeout(
            Duration::from_secs(5),
            run_startup_recovery_scan(app.handle(), &executor, None, &ids, &completed),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(processed >= 1);
        executor
            .read(|conn| {
                let json = read_marker_value(conn, "ex:owner", "p:series").unwrap();
                let values: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert_eq!(values[0]["value"], 0);
                assert_eq!(values[1]["value"], 1);
                let checkpoint = calculated_checkpoint_iri("ex:owner", "p:series");
                assert!(current_integer(conn, &checkpoint, WATERMARK).is_some());
                let timing: Timing =
                    serde_json::from_str(&read_marker_value(conn, &checkpoint, TIMING).unwrap())
                        .unwrap();
                assert!(timing.next_wake.is_none());
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn temporal_aggregation_reopens_clock_and_commits_deltas_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("temporal.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let spec=json!({"expression":"COUNT({{p:parent}})","timestampProperty":"p:time","granularity":"minute","window":{"type":"relative","amount":2,"unit":"minute"}}).to_string();
        let iri = |v: &str| Object::Iri(v.into());
        crate::owl::assert_raw_triples(
            &mut conn,
            &[
                Triple::new("p:parent", "rdfs:domain", iri("p:Child")),
                Triple::new("p:series", "rdfs:domain", iri("p:Owner")),
                Triple::new("p:series", "rdfs:range", iri("rdf:JSON")),
                Triple::new("p:series", "foundation:aggregation", literal(&spec)),
                Triple::new("ex:owner", "rdf:type", iri("p:Owner")),
                Triple::new("ex:item", "rdf:type", iri("p:Child")),
                Triple::new("ex:item", "p:parent", iri("ex:owner")),
                Triple::new(
                    "ex:item",
                    "p:time",
                    Object::DateTime("2026-12-22T12:00:50Z".into()),
                ),
            ],
            "test",
        )
        .unwrap();
        assert!(
            collect_reverse_aggregation_recalc_jobs(&conn, "ex:item", "p:time")
                .iter()
                .any(|j| j.instance_iri.as_deref() == Some("ex:owner"))
        );
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
        drop(conn);
        let open = || crate::owl::DbExecutor::new(Connection::open(&path).unwrap(), path.clone());
        let now = "2026-12-22T12:02:10Z".parse::<DateTime<Utc>>().unwrap();
        let executor = open();
        let first = update(&executor, "ex:owner", "p:series", &spec, now)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&first.json).unwrap()[0]["value"],
            1
        );
        let due = first.next_wake.unwrap();
        drop(executor);
        let executor = open();
        let jobs = create_startup_recalc_jobs(&executor).await.unwrap();
        assert!(
            jobs.iter()
                .any(|j| j.property_iri == "p:series"
                    && j.instance_iri.as_deref() == Some("ex:owner"))
        );
        let restored = update(&executor, "ex:owner", "p:series", &spec, now)
            .await
            .unwrap();
        assert_eq!(restored.refreshed_buckets, 0);
        assert_eq!(restored.next_wake, Some(due));
        let expired = update(&executor, "ex:owner", "p:series", &spec, due)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&expired.json).unwrap()[0]["value"],
            0
        );
        executor
            .write(|conn| {
                crate::owl::assert_raw_triples(
                    conn,
                    &[Triple::new(
                        "ex:item",
                        "p:time",
                        Object::DateTime("2026-12-22T12:01:45Z".into()),
                    )],
                    "test",
                )
                .map(|v| v.to_string())
            })
            .await
            .unwrap();
        drop(executor);
        let executor = open();
        let after = update(&executor, "ex:owner", "p:series", &spec, due)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&after.json).unwrap()[1]["value"],
            1
        );
        let repeated = update(&executor, "ex:owner", "p:series", &spec, due)
            .await
            .unwrap();
        assert_eq!(repeated.refreshed_buckets, 0);
        assert_eq!(repeated.json, after.json);
        let expected_wake = after.next_wake;
        executor
            .read(move |conn| {
                let checkpoint = calculated_checkpoint_iri("ex:owner", "p:series");
                let tx = latest_current_tx(conn, "ex:owner", "p:series").unwrap();
                assert_eq!(latest_current_tx(conn, &checkpoint, WATERMARK), Some(tx));
                // Unchanged timing facts keep their original transaction. The
                // watermark and changed series above must commit together.
                let timing: Timing =
                    serde_json::from_str(&read_marker_value(conn, &checkpoint, TIMING).unwrap())
                        .unwrap();
                assert_eq!(timing.as_of, due.to_rfc3339());
                assert_eq!(timing.next_wake, expected_wake.map(|v| v.to_rfc3339()));
                assert_eq!(
                    crate::owl::query_by_entity_predicate(conn, "ex:owner", "p:series")
                        .unwrap()
                        .triples[0]
                        .object
                        .datatype(),
                    Some("rdf:JSON")
                );
                Ok(())
            })
            .await
            .unwrap();

        // Fire an overdue clock without a source write. Replacing the old
        // timer must leave only one runnable job for this owner/property.
        let app = tauri::test::mock_app();
        let (sender, mut receiver) = mpsc::channel(2);
        app.manage(FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        });
        let restored_job = jobs
            .iter()
            .find(|job| job.property_iri == "p:series")
            .unwrap();
        schedule(
            app.handle(),
            restored_job,
            0,
            "ex:owner",
            Some(Utc::now() + chrono::Duration::hours(1)),
        );
        schedule(
            app.handle(),
            restored_job,
            0,
            "ex:owner",
            Some(Utc::now() - chrono::Duration::seconds(1)),
        );
        let command = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        let WorkerCommand::Enqueue { job, generation } = command else {
            panic!("expected temporal clock job")
        };
        assert_eq!(job.instance_iri.as_deref(), Some("ex:owner"));
        assert_eq!(job.property_iri, "p:series");
        assert!(receiver.try_recv().is_err());
        process_job(app.handle(), &executor, &job, generation, &[], &[])
            .await
            .unwrap();
        let worker = app.state::<FormulaWorker>();
        assert_eq!(worker.temporal_wakes.lock().unwrap().len(), 1);
        worker.cancel_property("p:series");
        assert!(worker.temporal_wakes.lock().unwrap().is_empty());
        executor
            .read(|conn| {
                let timing: Timing = serde_json::from_str(
                    &read_marker_value(
                        conn,
                        &calculated_checkpoint_iri("ex:owner", "p:series"),
                        TIMING,
                    )
                    .unwrap(),
                )
                .unwrap();
                assert!(
                    timing.next_wake.unwrap().parse::<DateTime<Utc>>().unwrap()
                        > timing.as_of.parse::<DateTime<Utc>>().unwrap()
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}
