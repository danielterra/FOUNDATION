use cron::Schedule;
use std::str::FromStr;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};
use tokio::task::JoinHandle;

use crate::commands::log_backend;
use crate::eavto::{Object, Triple};
use crate::owl::{DbExecutor, Individual};

const DEBOUNCE_MS: u64 = 150;

/// Minimum delay between consecutive catch-up executions during startup.
/// Keeps the DB connection pool from being saturated when many timers have
/// accumulated missed runs after a long offline period.
const CATCHUP_INTER_DELAY_MS: u64 = 500;

pub struct SchedulerState {
    pub handles: Mutex<Vec<JoinHandle<()>>>,
    reload_lock: tokio::sync::Mutex<()>,
    debounce_handle: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl SchedulerState {
    pub fn new() -> Self {
        Self {
            handles: Mutex::new(Vec::new()),
            reload_lock: tokio::sync::Mutex::new(()),
            debounce_handle: tokio::sync::Mutex::new(None),
        }
    }
}

const STATUS_PAUSED: &str = "foundation:Status_1773016842120";

struct TimerDef {
    process_iri: String,
    cron_expr: String,
    timer_def_iri: String,
    start_event_iri: String,
    last_run_at: Option<chrono::DateTime<chrono::Utc>>,
}

// @story foundation:UserStory_1773785262972
// @ac foundation:AcceptanceCriterion_1780672048659
fn collect_timer_definitions(conn: &rusqlite::Connection) -> Result<Vec<TimerDef>, String> {
    crate::owl::with_read_snapshot(conn, collect_timer_definitions_at)
}

fn collect_timer_definitions_at(
    conn: &rusqlite::Connection,
    snapshot_tx: i64,
) -> Result<Vec<TimerDef>, String> {
    let start_event_iris = crate::owl::find_entities_with_property(
        conn,
        "rdf:type",
        "foundation:automation_TimerStartEvent",
    )
    .map_err(|e| e.to_string())?;

    let mut timers: Vec<TimerDef> = Vec::new();
    for start_event_iri in &start_event_iris {
        const PROCESS: &str = "foundation:partOfProcess";
        const DEFINITION: &str = "foundation:eventDefinition";
        let process = crate::owl::get_property_values_page(
            conn,
            start_event_iri,
            PROCESS,
            1,
            snapshot_tx,
            None,
        )?;
        let definition = crate::owl::get_property_values_page(
            conn,
            start_event_iri,
            DEFINITION,
            1,
            snapshot_tx,
            None,
        )?;

        let (process_iri, timer_def_iri) = if process.has_more || definition.has_more {
            // Legacy data with multiple values keeps the original grouped ordering,
            // including ties between an IRI and a non-reference with the same text.
            let Some(event) =
                Individual::get(conn, start_event_iri.as_str()).map_err(|e| e.to_string())?
            else {
                continue;
            };
            let reference = |predicate| {
                event
                    .properties
                    .iter()
                    .find(|(property, _)| property == predicate)
                    .and_then(|(_, value)| value.as_iri())
                    .map(str::to_owned)
            };
            (reference(PROCESS), reference(DEFINITION))
        } else {
            let reference = |page: crate::owl::PropertyValuePage| {
                page.items
                    .first()
                    .and_then(|item| item.object.as_iri())
                    .map(str::to_owned)
            };
            (reference(process), reference(definition))
        };
        let (Some(process_iri), Some(timer_def_iri)) = (process_iri, timer_def_iri) else {
            continue;
        };

        let timer_def =
            match Individual::get(conn, timer_def_iri.as_str()).map_err(|e| e.to_string())? {
                Some(i) => i,
                None => continue,
            };

        let cron_expr = match timer_def
            .properties
            .iter()
            .find(|(p, _)| p == "foundation:timeCycle")
            .and_then(|(_, v)| v.as_literal())
        {
            Some(e) => e.to_string(),
            None => continue,
        };

        let is_paused = timer_def
            .properties
            .iter()
            .find(|(p, _)| p == "foundation:hasStatus")
            .and_then(|(_, v)| v.as_iri())
            .map(|iri| iri == STATUS_PAUSED)
            .unwrap_or(false);
        if is_paused {
            continue;
        }

        let last_run_at = timer_def
            .properties
            .iter()
            .filter(|(p, _)| p == "foundation:lastRunAt")
            .filter_map(|(_, v)| {
                let s = v.as_literal()?;
                chrono::DateTime::parse_from_rfc3339(&s)
                    .ok()
                    .map(|dt| dt.with_timezone(&chrono::Utc))
            })
            .max();

        timers.push(TimerDef {
            process_iri,
            cron_expr,
            timer_def_iri,
            start_event_iri: start_event_iri.to_string(),
            last_run_at,
        });
    }
    Ok(timers)
}

async fn record_last_run(app: &AppHandle, timer_def_iri: &str) {
    let executor = match app.try_state::<DbExecutor>() {
        Some(e) => e,
        None => return,
    };
    let timer_def_iri = timer_def_iri.to_string();
    let now_str = chrono::Utc::now().to_rfc3339();
    if let Err(e) = executor
        .write(move |conn| {
            let triple = Triple::new(
                &timer_def_iri,
                "foundation:lastRunAt",
                Object::Literal {
                    value: now_str,
                    datatype: Some("xsd:dateTime".to_string()),
                    language: None,
                },
            );
            crate::eavto::store::assert_triples(conn, &[triple], "scheduler")
                .map_err(|e| e.to_string())?;
            Ok(String::new())
        })
        .await
    {
        log_backend(
            "warn",
            &format!("[scheduler] Failed to record lastRunAt: {}", e),
        );
    }
}

/// Loads all active TimerEventDefinitions, runs any missed catch-up executions
/// sequentially (rate-limited by `CATCHUP_INTER_DELAY_MS`), then spawns one
/// long-running tokio task per timer for the recurring schedule.
// @story foundation:UserStory_1773785262972
// @ac foundation:AcceptanceCriterion_1780672048600
pub async fn start(app: AppHandle) {
    let executor = match app.try_state::<DbExecutor>() {
        Some(e) => e,
        None => return,
    };

    let timer_defs = executor.read(collect_timer_definitions).await;

    let timer_defs = match timer_defs {
        Ok(v) => v,
        Err(e) => {
            log_backend(
                "error",
                &format!("[scheduler] Failed to load timer definitions: {}", e),
            );
            return;
        }
    };

    let state = match app.try_state::<SchedulerState>() {
        Some(s) => s,
        None => return,
    };

    // Phase 1 — sequential catch-up.
    //
    // All missed executions are run one-at-a-time with a short inter-delay so the
    // DB connection pool is never saturated by a simultaneous burst. Each iteration
    // awaits the previous one before proceeding, giving the pool time to drain.
    //
    // Phase 2 — spawn continuous schedule tasks — runs only after all catch-ups
    // have finished, so the pool is quiescent when recurring timers start competing.
    struct ScheduleEntry {
        process_iri: String,
        start_event_iri: String,
        timer_def_iri: String,
        schedule: Schedule,
    }

    let mut entries: Vec<ScheduleEntry> = Vec::with_capacity(timer_defs.len());
    let catch_up_threshold = chrono::Utc::now() - chrono::Duration::seconds(60);

    for TimerDef {
        process_iri,
        cron_expr,
        timer_def_iri,
        start_event_iri,
        last_run_at,
    } in timer_defs
    {
        let schedule = match Schedule::from_str(&cron_expr) {
            Ok(s) => s,
            Err(e) => {
                log_backend(
                    "warn",
                    &format!(
                        "[scheduler] Invalid cron '{}' for {}: {}",
                        cron_expr, process_iri, e
                    ),
                );
                continue;
            }
        };

        if let Some(last) = last_run_at {
            if let Some(missed) = schedule.after(&last).next() {
                if missed < catch_up_threshold {
                    log_backend(
                        "info",
                        &format!(
                            "[scheduler] Catch-up: running missed execution of {} (was due at {})",
                            process_iri, missed
                        ),
                    );
                    if let Err(e) = super::executor::run_process_from_timer(
                        &app,
                        &process_iri,
                        &start_event_iri,
                    )
                    .await
                    {
                        log_backend(
                            "error",
                            &format!("[scheduler] Catch-up error for {}: {}", process_iri, e),
                        );
                    }
                    record_last_run(&app, &timer_def_iri).await;
                    tokio::time::sleep(tokio::time::Duration::from_millis(CATCHUP_INTER_DELAY_MS))
                        .await;
                }
            }
        }

        entries.push(ScheduleEntry {
            process_iri,
            start_event_iri,
            timer_def_iri,
            schedule,
        });
    }

    // Phase 2 — spawn one long-running task per timer for the recurring schedule.
    let mut handles = match state.handles.lock() {
        Ok(h) => h,
        Err(e) => e.into_inner(),
    };
    for ScheduleEntry {
        process_iri,
        start_event_iri,
        timer_def_iri,
        schedule,
    } in entries
    {
        let app_clone = app.clone();
        let handle = tokio::spawn(async move {
            for next in schedule.upcoming(chrono::Utc) {
                let now = chrono::Utc::now();
                let delay = (next - now).to_std().unwrap_or_default();
                tokio::time::sleep(delay).await;
                if let Err(e) = super::executor::run_process_from_timer(
                    &app_clone,
                    &process_iri,
                    &start_event_iri,
                )
                .await
                {
                    log_backend(
                        "error",
                        &format!("[scheduler] Error running process {}: {}", process_iri, e),
                    );
                }
                record_last_run(&app_clone, &timer_def_iri).await;
            }
        });
        handles.push(handle);
    }
}

/// Registers an event listener that reloads the scheduler when TimerEventDefinitions or
/// TimerStartEvents are created, modified, or deleted via any path (MCP, UI, automation).
///
/// Uses entity-changed-internal (non-gated) so writes that bypass the UI subscription
/// registry — e.g. MCP tool calls — are correctly observed.
///
/// A 150 ms debounce coalesces the burst of triples emitted during a single MCP creation
/// into one reload instead of N, without introducing external dependencies.
pub fn listen_for_new_timers(app: AppHandle) {
    use tauri::Listener;

    // Timer-relevant predicates: rdf:type (creation), foundation:timeCycle (cron edit),
    // foundation:hasStatus (pause/unpause). foundation:lastRunAt is written by the
    // scheduler itself and must NOT trigger a reload to avoid self-reinforcing cycles.
    const TIMER_PREDICATES: &[&str] = &["rdf:type", "foundation:timeCycle", "foundation:hasStatus"];

    app.clone().listen("entity-changed-internal", move |event| {
        let Some((entity_id, written_predicates)) = parse_payload(event.payload()) else {
            return;
        };
        if !written_predicates
            .iter()
            .any(|p| TIMER_PREDICATES.contains(&p.as_str()))
        {
            return;
        }
        let app2 = app.clone();
        tauri::async_runtime::spawn(async move {
            if !is_timer_event_definition(&app2, &entity_id, true).await {
                return;
            }

            let state = match app2.try_state::<SchedulerState>() {
                Some(s) => s,
                None => return,
            };

            let mut pending = state.debounce_handle.lock().await;
            if let Some(prev) = pending.take() {
                prev.abort();
            }

            let app3 = app2.clone();
            *pending = Some(tokio::spawn(async move {
                tokio::time::sleep(tokio::time::Duration::from_millis(DEBOUNCE_MS)).await;
                reload(app3).await;
            }));
        });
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

async fn is_timer_event_definition(
    app: &AppHandle,
    entity_id: &str,
    include_retracted: bool,
) -> bool {
    let executor = match app.try_state::<DbExecutor>() {
        Some(e) => e,
        None => return false,
    };
    let entity_id = entity_id.to_string();
    executor
        .read(move |conn| {
            let is_timer_iri = |iri: &str| {
                iri == "foundation:automation_TimerEventDefinition"
                    || iri == "foundation:automation_TimerStartEvent"
            };

            // Fast type check before loading the full individual with backlinks —
            // entity-changed-internal fires for every write so we must not pay Individual::get
            // (which loads backlinks) for unrelated high-cardinality entities.
            let is_candidate = crate::owl::is_instance_of(
                conn,
                &entity_id,
                "foundation:automation_TimerEventDefinition",
            ) || crate::owl::is_instance_of(
                conn,
                &entity_id,
                "foundation:automation_TimerStartEvent",
            );
            if !is_candidate {
                return Ok(false);
            }

            if let Ok(Some(ind)) = Individual::get(conn, &entity_id) {
                if ind.types.iter().any(|t| is_timer_iri(&t.iri)) {
                    return Ok(true);
                }
            }

            if include_retracted {
                if let Ok(Some(ind)) = Individual::get_from_retracted(conn, &entity_id) {
                    return Ok(ind.properties.iter().any(|(p, v)| {
                        p == "rdf:type" && v.as_iri().map(is_timer_iri).unwrap_or(false)
                    }));
                }
            }

            Ok(false)
        })
        .await
        .unwrap_or(false)
}

#[cfg(test)]
mod scheduler_tests {
    use super::collect_timer_definitions;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::eavto::{store, Object, Triple};

    fn insert_triples(conn: &mut rusqlite::Connection, triples: &[Triple]) {
        store::assert_triples(conn, triples, "test").expect("Failed to insert triples");
    }

    fn timer_start_event_triples(
        start_iri: &str,
        timer_iri: &str,
        process_iri: &str,
        cron: Option<&str>,
        paused: bool,
    ) -> Vec<Triple> {
        let mut t = vec![
            Triple::new(
                start_iri,
                "rdf:type",
                Object::Iri("foundation:automation_TimerStartEvent".to_string()),
            ),
            Triple::new(
                start_iri,
                "foundation:eventDefinition",
                Object::Iri(timer_iri.to_string()),
            ),
            Triple::new(
                start_iri,
                "foundation:partOfProcess",
                Object::Iri(process_iri.to_string()),
            ),
            Triple::new(
                timer_iri,
                "rdf:type",
                Object::Iri("foundation:automation_TimerEventDefinition".to_string()),
            ),
        ];
        if let Some(c) = cron {
            t.push(Triple::new(
                timer_iri,
                "foundation:timeCycle",
                Object::Literal {
                    value: c.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            ));
        }
        if paused {
            t.push(Triple::new(
                timer_iri,
                "foundation:hasStatus",
                Object::Iri(super::STATUS_PAUSED.to_string()),
            ));
        }
        t
    }

    #[test]
    fn test_collect_timer_definitions_empty_db_returns_empty() {
        let conn = setup_test_db();
        let timers = collect_timer_definitions(&conn).unwrap();
        assert!(timers.is_empty());
    }

    #[test]
    fn test_collect_timer_definitions_preserves_legacy_reference_selection() {
        let mut conn = setup_test_db();
        let mut facts = timer_start_event_triples(
            "test:Ambiguous",
            "test:TimerA",
            "test:ProcessA",
            Some("0 * * * * *"),
            false,
        );
        facts.extend(timer_start_event_triples(
            "test:Invalid",
            "test:TimerB",
            "test:ProcessB",
            Some("0 * * * * *"),
            false,
        ));
        facts.retain(|fact| {
            fact.subject != "test:Invalid" || fact.predicate != "foundation:partOfProcess"
        });
        facts.push(Triple::new(
            "test:Invalid",
            "foundation:partOfProcess",
            Object::Literal {
                value: "test:ProcessB".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        ));
        facts.push(Triple::new(
            "test:Ambiguous",
            "foundation:partOfProcess",
            Object::Literal {
                value: "test:ProcessA".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        ));
        insert_triples(&mut conn, &facts);

        let legacy = crate::owl::Individual::get(&conn, "test:Ambiguous")
            .unwrap()
            .unwrap();
        assert_eq!(
            legacy
                .properties
                .iter()
                .filter(|(predicate, _)| predicate == "foundation:partOfProcess")
                .count(),
            2
        );
        let expected = legacy
            .properties
            .iter()
            .find(|(predicate, _)| predicate == "foundation:partOfProcess")
            .and_then(|(_, value)| value.as_iri());
        let timers = collect_timer_definitions(&conn).unwrap();
        assert!(!timers
            .iter()
            .any(|timer| timer.start_event_iri == "test:Invalid"));
        assert_eq!(
            timers.first().map(|timer| timer.process_iri.as_str()),
            expected
        );
    }

    #[test]
    fn test_collect_timer_definitions_returns_process_iri() {
        let mut conn = setup_test_db();
        insert_triples(
            &mut conn,
            &timer_start_event_triples(
                "foundation:Start1",
                "foundation:Timer1",
                "foundation:Process1",
                Some("0 * * * * *"),
                false,
            ),
        );

        let timers = collect_timer_definitions(&conn).unwrap();
        assert_eq!(timers.len(), 1);
        assert_eq!(timers[0].process_iri, "foundation:Process1");
        assert_eq!(timers[0].cron_expr, "0 * * * * *");
        assert_eq!(timers[0].start_event_iri, "foundation:Start1");
        assert!(timers[0].last_run_at.is_none());
    }

    #[test]
    fn test_collect_timer_definitions_skips_timer_without_time_cycle() {
        let mut conn = setup_test_db();
        insert_triples(
            &mut conn,
            &timer_start_event_triples(
                "foundation:Start2",
                "foundation:Timer2",
                "foundation:Process2",
                None,
                false,
            ),
        );

        let timers = collect_timer_definitions(&conn).unwrap();
        assert!(timers.is_empty());
    }

    #[test]
    fn test_collect_timer_definitions_skips_start_event_without_process_link() {
        let mut conn = setup_test_db();
        insert_triples(
            &mut conn,
            &[
                Triple::new(
                    "foundation:Start3",
                    "rdf:type",
                    Object::Iri("foundation:automation_TimerStartEvent".to_string()),
                ),
                Triple::new(
                    "foundation:Start3",
                    "foundation:eventDefinition",
                    Object::Iri("foundation:Timer3".to_string()),
                ),
                Triple::new(
                    "foundation:Timer3",
                    "rdf:type",
                    Object::Iri("foundation:automation_TimerEventDefinition".to_string()),
                ),
                Triple::new(
                    "foundation:Timer3",
                    "foundation:timeCycle",
                    Object::Literal {
                        value: "0 * * * * *".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
            ],
        );

        let timers = collect_timer_definitions(&conn).unwrap();
        assert!(timers.is_empty());
    }

    #[test]
    fn test_collect_timer_definitions_skips_paused_timer() {
        let mut conn = setup_test_db();
        insert_triples(
            &mut conn,
            &timer_start_event_triples(
                "foundation:StartP",
                "foundation:TimerP",
                "foundation:ProcessP",
                Some("0 * * * * *"),
                true,
            ),
        );

        let timers = collect_timer_definitions(&conn).unwrap();
        assert!(timers.is_empty());
    }

    #[test]
    fn test_collect_timer_definitions_includes_active_timer() {
        let mut conn = setup_test_db();
        let mut triples = timer_start_event_triples(
            "foundation:StartAct",
            "foundation:TimerAct",
            "foundation:ProcessAct",
            Some("0 * * * * *"),
            false,
        );
        triples.push(Triple::new(
            "foundation:TimerAct",
            "foundation:hasStatus",
            Object::Iri("foundation:Status_1772755611667".to_string()),
        ));
        insert_triples(&mut conn, &triples);

        let timers = collect_timer_definitions(&conn).unwrap();
        assert_eq!(timers.len(), 1);
        assert_eq!(timers[0].process_iri, "foundation:ProcessAct");
    }

    #[test]
    fn test_collect_timer_definitions_multiple_timers() {
        let mut conn = setup_test_db();
        let mut triples = timer_start_event_triples(
            "foundation:StartA",
            "foundation:TimerA",
            "foundation:ProcessA",
            Some("0 * * * * *"),
            false,
        );
        triples.extend(timer_start_event_triples(
            "foundation:StartB",
            "foundation:TimerB",
            "foundation:ProcessB",
            Some("0 0 * * * *"),
            false,
        ));
        insert_triples(&mut conn, &triples);

        let timers = collect_timer_definitions(&conn).unwrap();
        assert_eq!(timers.len(), 2);

        let process_iris: Vec<&str> = timers.iter().map(|t| t.process_iri.as_str()).collect();
        assert!(process_iris.contains(&"foundation:ProcessA"));
        assert!(process_iris.contains(&"foundation:ProcessB"));
    }

    #[test]
    fn test_collect_timer_definitions_reads_last_run_at() {
        let mut conn = setup_test_db();
        let triples = timer_start_event_triples(
            "foundation:StartLR",
            "foundation:TimerLR",
            "foundation:ProcessLR",
            Some("0 0 9 * * *"),
            false,
        );
        insert_triples(&mut conn, &triples);
        insert_triples(
            &mut conn,
            &[Triple::new(
                "foundation:TimerLR",
                "foundation:lastRunAt",
                Object::Literal {
                    value: "2024-01-15T09:00:00Z".to_string(),
                    datatype: Some("xsd:dateTime".to_string()),
                    language: None,
                },
            )],
        );

        let timers = collect_timer_definitions(&conn).unwrap();
        assert_eq!(timers.len(), 1);
        let last = timers[0].last_run_at.expect("should have last_run_at");
        assert_eq!(last.to_rfc3339(), "2024-01-15T09:00:00+00:00");
    }
}

/// Aborts all running schedule tasks and restarts them from current DB state.
/// Uses reload_lock to serialize concurrent reload calls, preventing duplicate timer tasks.
pub async fn reload(app: AppHandle) {
    let state = match app.try_state::<SchedulerState>() {
        Some(s) => s,
        None => return,
    };

    let _guard = state.reload_lock.lock().await;

    {
        let mut handles = match state.handles.lock() {
            Ok(h) => h,
            Err(e) => e.into_inner(),
        };
        for handle in handles.drain(..) {
            handle.abort();
        }
    }

    start(app.clone()).await;
}
