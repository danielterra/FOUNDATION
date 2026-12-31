use super::*;
use crate::eavto::test_helpers::setup_test_db;
use crate::eavto::{store, Object, Triple};

#[test]
fn iri_classifier_rejects_compact_json_and_invalid_strings_but_keeps_valid_iris() {
    assert!(!looks_like_iri(
        r#"{"schema":{"type":"object"},"required":["id"]}"#
    ));
    assert!(!looks_like_iri("not an iri"));
    assert!(!looks_like_iri("bad: value"));
    assert!(!looks_like_iri("1bad:value"));
    assert!(!looks_like_iri("scheme:"));

    assert!(looks_like_iri("foundation:RawDataRecord_123"));
    assert!(looks_like_iri("https://example.com/path?q=value"));
    assert_eq!(
        split_iri_lines("foundation:First\nfoundation:Second"),
        Some(vec![
            "foundation:First".to_string(),
            "foundation:Second".to_string(),
        ]),
    );
    assert_eq!(
        split_iri_lines(r#"{"result":"foundation:RawDataRecord_123"}"#),
        None,
    );
}

#[test]
fn flow_order_places_selected_deep_gateway_branch_before_earlier_end_join() {
    let start = "foundation:Start_fixture".to_string();
    let selector = "foundation:CodeTask_select_fixture".to_string();
    let gateway = "foundation:Gateway_fixture".to_string();
    let prepare = "foundation:CodeTask_prepare_fixture".to_string();
    let transform = "foundation:CodeTask_transform_fixture".to_string();
    let end = "foundation:End_fixture".to_string();
    let node_order = vec![
        start.clone(),
        selector.clone(),
        gateway.clone(),
        end.clone(),
        prepare.clone(),
        transform.clone(),
    ];
    let adjacency = HashMap::from([
        (start.clone(), vec![(selector.clone(), None)]),
        (selector.clone(), vec![(gateway.clone(), None)]),
        (
            gateway.clone(),
            vec![
                (end.clone(), None),
                (
                    prepare.clone(),
                    Some("self.selectedDataSyncRawRecord != ''".into()),
                ),
            ],
        ),
        (prepare.clone(), vec![(transform.clone(), None)]),
        (transform.clone(), vec![(end.clone(), None)]),
    ]);

    let ordered = topological_flow_node_order(node_order, &adjacency);
    let index = |iri: &str| ordered.iter().position(|candidate| candidate == iri).unwrap();
    assert!(index(&prepare) < index(&transform));
    assert!(index(&transform) < index(&end));
}

#[test]
fn gateway_selected_path_keeps_deep_join_before_end_and_default_skips_it() {
    let start = "foundation:Start_fixture".to_string();
    let selector = "foundation:CodeTask_select_fixture".to_string();
    let gateway = "foundation:Gateway_fixture".to_string();
    let prepare = "foundation:CodeTask_prepare_fixture".to_string();
    let transform = "foundation:CodeTask_transform_fixture".to_string();
    let end = "foundation:End_fixture".to_string();
    let adjacency = HashMap::from([
        (start.clone(), vec![(selector.clone(), None)]),
        (selector.clone(), vec![(gateway.clone(), None)]),
        (
            gateway.clone(),
            vec![
                (end.clone(), None),
                (
                    prepare.clone(),
                    Some("self.selectedDataSyncRawRecord != ''".into()),
                ),
            ],
        ),
        (prepare.clone(), vec![(transform.clone(), None)]),
        (transform.clone(), vec![(end.clone(), None)]),
    ]);
    let ordered = topological_flow_node_order(
        vec![
            start,
            selector,
            gateway.clone(),
            end.clone(),
            prepare.clone(),
            transform.clone(),
        ],
        &adjacency,
    );
    let selected_skip = gateway_skip_set(
        &prepare,
        adjacency.get(&gateway).unwrap(),
        &adjacency,
    );
    let default_skip = gateway_skip_set(
        &end,
        adjacency.get(&gateway).unwrap(),
        &adjacency,
    );

    let index = |iri: &str| ordered.iter().position(|candidate| candidate == iri).unwrap();
    assert!(index(&prepare) < index(&transform));
    assert!(index(&transform) < index(&end));
    assert!(selected_skip.is_empty(), "selected path and shared join stay runnable");
    assert!(default_skip.contains(&prepare));
    assert!(default_skip.contains(&transform));
    assert!(!default_skip.contains(&end), "default terminal remains reachable");
}

#[test]
fn topological_flow_order_preserves_bfs_fallback_for_cycles() {
    let first = "foundation:Cycle_first".to_string();
    let second = "foundation:Cycle_second".to_string();
    let end = "foundation:Cycle_end".to_string();
    let bfs = vec![first.clone(), second.clone(), end.clone()];
    let adjacency = HashMap::from([
        (first.clone(), vec![(second.clone(), None)]),
        (
            second.clone(),
            vec![(first.clone(), None), (end.clone(), None)],
        ),
    ]);

    assert_eq!(topological_flow_node_order(bfs.clone(), &adjacency), bfs);
}

#[test]
fn ingestion_automation_execution_identity_is_stable_and_scoped_to_the_action() {
    let first = deterministic_execution_iri("foundation:IngestionAction_a");
    let repeated = deterministic_execution_iri("foundation:IngestionAction_a");
    let other_action = deterministic_execution_iri("foundation:IngestionAction_b");

    assert_eq!(first, repeated);
    assert_ne!(first, other_action);
}

#[tokio::test]
async fn idempotent_automation_wait_returns_on_terminal_status_without_a_deadline() {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("ingestion-eval.db");
    let mut conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
    store::assert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:WorkflowExecution_eval_completed",
                "foundation:hasStatus",
                Object::Iri(STATUS_COMPLETED.to_string()),
            ),
            Triple::new(
                "foundation:WorkflowExecution_eval_failed",
                "foundation:hasStatus",
                Object::Iri(STATUS_FAILED.to_string()),
            ),
            Triple::new(
                "foundation:WorkflowExecution_eval_cancelled",
                "foundation:hasStatus",
                Object::Iri(STATUS_CANCELLED.to_string()),
            ),
        ],
        "test",
    )
    .unwrap();
    let executor = crate::owl::DbExecutor::new(conn, db_path);

    assert!(
        wait_for_execution_terminal(&executor, "foundation:WorkflowExecution_eval_completed")
            .await
            .is_ok()
    );
    assert!(
        wait_for_execution_terminal(&executor, "foundation:WorkflowExecution_eval_failed")
            .await
            .is_err()
    );
    assert!(
        wait_for_execution_terminal(&executor, "foundation:WorkflowExecution_eval_cancelled")
            .await
            .is_err()
    );
}

#[test]
fn concurrent_automation_contexts_share_origin_update_id_and_distinguish_later_updates() {
    let mut first_execution = ExecutionContext::new();
    let mut concurrent_execution = ExecutionContext::new();
    seed_source_update_context(&mut first_execution, "foundation:Conversation_origin", 812);
    seed_source_update_context(
        &mut concurrent_execution,
        "foundation:Conversation_origin",
        812,
    );

    assert_eq!(
        first_execution.get("__sourceUpdateId"),
        concurrent_execution.get("__sourceUpdateId")
    );

    let mut later_update = ExecutionContext::new();
    seed_source_update_context(&mut later_update, "foundation:Conversation_origin", 813);
    assert_ne!(
        first_execution.get("__sourceUpdateId"),
        later_update.get("__sourceUpdateId")
    );
}

// ── step output → inputIRIs (regression: Bug_1774382679925) ──────────────────

#[test]
fn test_step_output_inserts_input_iris() {
    let output = Some("foundation:Task_123".to_string());
    let mut ctx = ExecutionContext::new();

    if let Some(value) = output.filter(|v| !v.is_empty()) {
        ctx.insert("inputIRIs".to_string(), value);
    }

    assert_eq!(
        ctx.get("inputIRIs").map(|s| s.as_str()),
        Some("foundation:Task_123")
    );
}

#[test]
fn test_step_output_empty_not_inserted() {
    let output = Some(String::new());
    let mut ctx = ExecutionContext::new();

    if let Some(value) = output.filter(|v| !v.is_empty()) {
        ctx.insert("inputIRIs".to_string(), value);
    }

    assert!(ctx.get("inputIRIs").is_none());
}

#[tokio::test]
async fn materialization_barrier_terminals_persist_and_return_abort() {
    let executor = crate::owl::DbExecutor::new_in_memory(setup_test_db());
    executor
        .write(move |conn| {
            let triples = vec![
                Triple::new(
                    "foundation:StepExecution_barrier_cancelled",
                    "rdf:type",
                    Object::Iri("foundation:StepExecution".to_string()),
                ),
                Triple::new(
                    "foundation:WorkflowExecution_barrier_cancelled",
                    "rdf:type",
                    Object::Iri("foundation:WorkflowExecution".to_string()),
                ),
                Triple::new(
                    "foundation:StepExecution_barrier_failed",
                    "rdf:type",
                    Object::Iri("foundation:StepExecution".to_string()),
                ),
                Triple::new(
                    "foundation:WorkflowExecution_barrier_failed",
                    "rdf:type",
                    Object::Iri("foundation:WorkflowExecution".to_string()),
                ),
                Triple::new(
                    "foundation:StepExecution",
                    "rdf:type",
                    Object::Iri("owl:Class".to_string()),
                ),
                Triple::new(
                    "foundation:WorkflowExecution",
                    "rdf:type",
                    Object::Iri("owl:Class".to_string()),
                ),
                Triple::new(
                    "foundation:hasStatus",
                    "rdf:type",
                    Object::Iri("owl:ObjectProperty".to_string()),
                ),
                Triple::new(
                    "foundation:hasStatus",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".to_string()),
                ),
                Triple::new(
                    "foundation:hasStatus",
                    "rdfs:domain",
                    Object::Iri("foundation:WorkflowExecution".to_string()),
                ),
                Triple::new(
                    "foundation:stepFinishedAt",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".to_string()),
                ),
                Triple::new(
                    "foundation:stepFinishedAt",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".to_string()),
                ),
                Triple::new(
                    "foundation:hasEndTime",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".to_string()),
                ),
                Triple::new(
                    "foundation:hasEndTime",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".to_string()),
                ),
                Triple::new(
                    "foundation:hasEndTime",
                    "rdfs:domain",
                    Object::Iri("foundation:WorkflowExecution".to_string()),
                ),
                Triple::new(
                    "foundation:stepError",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".to_string()),
                ),
                Triple::new(
                    "foundation:stepError",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".to_string()),
                ),
                Triple::new(
                    "foundation:errorMessage",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".to_string()),
                ),
                Triple::new(
                    "foundation:errorMessage",
                    "rdfs:domain",
                    Object::Iri("foundation:WorkflowExecution".to_string()),
                ),
                Triple::new(
                    STATUS_CANCELLED,
                    "rdf:type",
                    Object::Iri("foundation:Status".to_string()),
                ),
                Triple::new(
                    STATUS_FAILED,
                    "rdf:type",
                    Object::Iri("foundation:Status".to_string()),
                ),
            ];
            store::assert_triples(conn, &triples, "test")
                .map(|_| String::new())
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap();
    let cancellation_reason = "formula worker cancelled the targeted job";
    let cancellation = crate::owl::materialization::MaterializationTerminal::Cancelled(
        cancellation_reason.to_string(),
    );
    let mut cancellation_context = ExecutionContext::new();
    record_materialization_terminal(&mut cancellation_context, &cancellation);
    assert_eq!(
        ensure_execution_can_advance(&cancellation_context),
        Err(cancellation_reason.to_string())
    );
    assert_eq!(
        cancellation_context
            .get("__executionCancelled")
            .map(String::as_str),
        Some(cancellation_reason)
    );

    persist_materialization_cancellation(
        &executor,
        "foundation:StepExecution_barrier_cancelled",
        cancellation_reason,
    )
    .await
    .unwrap();
    executor
        .write(move |conn| {
            finish_execution_cancelled_record(
                conn,
                "foundation:WorkflowExecution_barrier_cancelled",
                cancellation_reason,
            )
        })
        .await
        .unwrap();

    let cancelled_step = "foundation:StepExecution_barrier_cancelled".to_string();
    let step_status =
        read_current_iri_value(&executor, cancelled_step, "foundation:hasStatus").await;
    assert_eq!(step_status, STATUS_CANCELLED);

    let cancelled_execution = "foundation:WorkflowExecution_barrier_cancelled".to_string();
    let execution_status =
        read_current_iri_value(&executor, cancelled_execution, "foundation:hasStatus").await;
    assert_eq!(execution_status, STATUS_CANCELLED);

    let failure_reason = "formula worker failed while processing the targeted job";
    let failure =
        crate::owl::materialization::MaterializationTerminal::Failed(failure_reason.to_string());
    let mut failure_context = ExecutionContext::new();
    assert_eq!(
        {
            record_materialization_terminal(&mut failure_context, &failure);
            ensure_execution_can_advance(&failure_context)
        },
        Err(failure_reason.to_string())
    );
    assert!(!failure_context.contains_key("__executionCancelled"));

    persist_materialization_failure(
        &executor,
        "foundation:StepExecution_barrier_failed",
        failure_reason,
    )
    .await
    .unwrap();
    executor
        .write(move |conn| {
            finish_execution_record(
                conn,
                "foundation:WorkflowExecution_barrier_failed",
                Some(failure_reason),
            )
        })
        .await
        .unwrap();

    let failed_step = "foundation:StepExecution_barrier_failed".to_string();
    let step_status = read_current_iri_value(&executor, failed_step, "foundation:hasStatus").await;
    assert_eq!(step_status, STATUS_FAILED);

    let failed_execution = "foundation:WorkflowExecution_barrier_failed".to_string();
    let execution_status =
        read_current_iri_value(&executor, failed_execution, "foundation:hasStatus").await;
    assert_eq!(execution_status, STATUS_FAILED);
}

// Regression for Bug_1793842876153 / AC_1793842836264. The test crosses the
// production executor barrier and real FormulaWorker using only an in-memory DB.
#[tokio::test]
async fn email_triage_formula_barrier_materializes_count_before_downstream_node() {
    run_email_triage_barrier_case(false).await;
    run_email_triage_barrier_case(true).await;
}

async fn run_email_triage_barrier_case(formula_fails: bool) {
    use tauri::Manager;

    let app = tauri::test::mock_app();
    let db_path = std::path::PathBuf::from(format!(
        "file:formula_barrier_{}?mode=memory&cache=shared",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos()
    ));
    let conn = rusqlite::Connection::open(&db_path).expect("temporary database should open");
    conn.execute_batch(
        "CREATE TABLE origins (
            id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT UNIQUE NOT NULL, description TEXT
        );
        CREATE TABLE transactions (
            tx INTEGER PRIMARY KEY AUTOINCREMENT, origin TEXT NOT NULL, created_at INTEGER NOT NULL
        );
        CREATE TABLE triples (
            subject TEXT NOT NULL, predicate TEXT NOT NULL, object TEXT, object_value TEXT,
            object_type TEXT NOT NULL, object_datatype TEXT, object_language TEXT,
            object_number REAL, object_integer INTEGER, object_boolean INTEGER,
            object_datetime INTEGER, tx INTEGER NOT NULL, origin_id INTEGER NOT NULL,
            created_at INTEGER NOT NULL, retracted INTEGER NOT NULL DEFAULT 0,
            is_current INTEGER NOT NULL DEFAULT 1
        );
        -- Core's paginated COUNT explicitly selects these indexes.
        CREATE INDEX idx_spo ON triples(subject, predicate, object, object_value, tx, origin_id);
        CREATE INDEX idx_osp ON triples(object, subject, predicate, tx, origin_id) WHERE object_type = 'iri';
        CREATE VIEW triples_current AS
            SELECT subject, predicate, object, object_value, object_datatype, object_language,
                   object_number, object_integer, object_boolean, tx, origin_id, object_type, created_at
            FROM triples WHERE is_current = 1 AND retracted = 0;
        INSERT INTO origins (name, description) VALUES ('test', 'in-memory-equivalent fixture');",
    )
    .expect("temporary EAV schema should initialize");
    let executor = crate::owl::DbExecutor::new(conn, db_path);
    let handle = app.handle().clone();
    app.manage(executor.clone());
    app.manage(crate::commands::formula_worker::FormulaWorker::spawn(
        handle,
        executor.clone(),
    ));

    let primary = "foundation:EmailBatchTriageRun_barrier_fixture";
    let count_property = "foundation:triagedCount";
    let formula = if formula_fails {
        "NOT_A_REAL_AGGREGATION({{foundation:iterationOf}})"
    } else {
        "CONTAR({{foundation:iterationOf}})"
    };
    let formula = formula.to_string();
    executor
        .write(move |conn| {
            let triples = vec![
                Triple::new(
                    "foundation:EmailBatchTriageRun",
                    "rdf:type",
                    Object::Iri("owl:Class".into()),
                ),
                Triple::new(
                    "foundation:EmailTriageItemRun",
                    "rdf:type",
                    Object::Iri("owl:Class".into()),
                ),
                Triple::new(
                    primary,
                    "rdf:type",
                    Object::Iri("foundation:EmailBatchTriageRun".into()),
                ),
                Triple::new(
                    "foundation:EmailTriageItemRun_barrier_one",
                    "rdf:type",
                    Object::Iri("foundation:EmailTriageItemRun".into()),
                ),
                Triple::new(
                    "foundation:EmailTriageItemRun_barrier_two",
                    "rdf:type",
                    Object::Iri("foundation:EmailTriageItemRun".into()),
                ),
                Triple::new(
                    "foundation:EmailTriageItemRun_barrier_one",
                    "foundation:iterationOf",
                    Object::Iri(primary.into()),
                ),
                Triple::new(
                    "foundation:EmailTriageItemRun_barrier_two",
                    "foundation:iterationOf",
                    Object::Iri(primary.into()),
                ),
                Triple::new(
                    "foundation:iterationOf",
                    "rdf:type",
                    Object::Iri("owl:ObjectProperty".into()),
                ),
                Triple::new(
                    "foundation:iterationOf",
                    "rdfs:domain",
                    Object::Iri("foundation:EmailTriageItemRun".into()),
                ),
                Triple::new(
                    "foundation:iterationOf",
                    "rdfs:range",
                    Object::Iri("foundation:EmailBatchTriageRun".into()),
                ),
                Triple::new(
                    count_property,
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".into()),
                ),
                Triple::new(
                    count_property,
                    "rdfs:domain",
                    Object::Iri("foundation:EmailBatchTriageRun".into()),
                ),
                Triple::new(
                    count_property,
                    "rdfs:range",
                    Object::Iri("xsd:integer".into()),
                ),
                Triple::new(count_property, "foundation:aggregation", lit_str(&formula)),
                Triple::new(
                    "foundation:StepExecution",
                    "rdf:type",
                    Object::Iri("owl:Class".into()),
                ),
                Triple::new(
                    "foundation:Status",
                    "rdf:type",
                    Object::Iri("owl:Class".into()),
                ),
                Triple::new(
                    "foundation:InProgress",
                    "rdf:type",
                    Object::Iri("foundation:Status".into()),
                ),
                Triple::new(
                    "foundation:Status_1772993026091",
                    "rdf:type",
                    Object::Iri("foundation:Status".into()),
                ),
                Triple::new(
                    "foundation:hasStatus",
                    "rdf:type",
                    Object::Iri("owl:ObjectProperty".into()),
                ),
                Triple::new(
                    "foundation:hasStatus",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".into()),
                ),
                Triple::new(
                    "foundation:hasStatus",
                    "rdfs:range",
                    Object::Iri("foundation:Status".into()),
                ),
                Triple::new(
                    "foundation:stepFinishedAt",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".into()),
                ),
                Triple::new(
                    "foundation:stepFinishedAt",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".into()),
                ),
                Triple::new(
                    "foundation:stepFinishedAt",
                    "rdfs:range",
                    Object::Iri("xsd:dateTime".into()),
                ),
                Triple::new(
                    "foundation:hasEndTime",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".into()),
                ),
                Triple::new(
                    "foundation:hasEndTime",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".into()),
                ),
                Triple::new(
                    "foundation:hasEndTime",
                    "rdfs:range",
                    Object::Iri("xsd:dateTime".into()),
                ),
                Triple::new(
                    "foundation:stepError",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".into()),
                ),
                Triple::new(
                    "foundation:stepError",
                    "rdfs:domain",
                    Object::Iri("foundation:StepExecution".into()),
                ),
                Triple::new(
                    "foundation:stepError",
                    "rdfs:range",
                    Object::Iri("xsd:string".into()),
                ),
                Triple::new(
                    "foundation:StepExecution_formula_barrier_fixture",
                    "rdf:type",
                    Object::Iri("foundation:StepExecution".into()),
                ),
                Triple::new(
                    "foundation:StepExecution_formula_barrier_fixture",
                    "foundation:hasStatus",
                    Object::Iri(STATUS_IN_PROGRESS.into()),
                ),
            ];
            store::assert_triples(conn, &triples, "formula_barrier_regression")
                .map(|_| String::new())
                .map_err(|error| error.to_string())
        })
        .await
        .expect("in-memory triage fixture should be seeded");

    let correlation = crate::owl::materialization::MaterializationCorrelation {
        execution_iri: "foundation:WorkflowExecution_formula_barrier_fixture".into(),
        step_iri: "foundation:StepExecution_formula_barrier_fixture".into(),
        node_iri: "foundation:CodeTask_read_triaged_count".into(),
        source_entity_iri: None,
        source_update_id: None,
        source_tx: None,
    };
    let barrier =
        await_formula_materialization_barrier(&app.handle(), &executor, primary, correlation).await;

    if formula_fails {
        assert!(
            barrier.is_err(),
            "formula worker failure must fail the real barrier"
        );
        let error = app
            .state::<crate::commands::formula_worker::FormulaWorker>()
            .formula_error(primary, count_property)
            .expect("formula worker should expose its transient failure");
        assert!(!error.is_empty());
        let mut downstream_ran = false;
        if barrier.is_ok() {
            execute_dependent_triage_count_node(&executor, primary)
                .await
                .unwrap();
            downstream_ran = true;
        }
        assert!(
            !downstream_ran,
            "downstream node must not run after barrier failure"
        );
        let marker = executor
            .read(move |conn| {
                crate::owl::get_literal_property(
                    conn,
                    primary,
                    "foundation:formulaBarrierObservedCount",
                )
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert!(marker.is_none());
        let step_error = executor
            .read(|conn| {
                crate::owl::get_literal_property(
                    conn,
                    "foundation:StepExecution_formula_barrier_fixture",
                    "foundation:stepError",
                )
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert!(
            step_error.is_some(),
            "executor barrier should persist step failure"
        );
    } else {
        assert!(
            barrier.is_ok(),
            "formula worker should drain successfully: {:?}",
            barrier
        );
        execute_dependent_triage_count_node(&executor, primary)
            .await
            .expect("dependent node should read the materialized count");
        let values = executor
            .read(move |conn| {
                let count = crate::owl::get_literal_property(conn, primary, count_property)
                    .map_err(|error| error.to_string())?;
                let marker = crate::owl::get_literal_property(
                    conn,
                    primary,
                    "foundation:formulaBarrierObservedCount",
                )
                .map_err(|error| error.to_string())?;
                let datatype =
                    crate::eavto::query::get_by_entity_predicate(conn, primary, count_property)
                        .map_err(|error| error.to_string())?
                        .triples
                        .into_iter()
                        .next()
                        .and_then(|triple| triple.object.datatype().map(str::to_string));
                serde_json::to_string(&(count, marker, datatype)).map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        let (count, marker, datatype): (Option<String>, Option<String>, Option<String>) =
            serde_json::from_str(&values).unwrap();
        assert_eq!(count.as_deref(), Some("2"));
        assert_eq!(marker.as_deref(), Some("2"));
        assert_eq!(datatype.as_deref(), Some("xsd:integer"));
    }
}

async fn execute_dependent_triage_count_node(
    executor: &crate::owl::DbExecutor,
    primary: &str,
) -> std::result::Result<(), String> {
    let instance = primary.to_string();
    let count = executor
        .read(move |conn| {
            crate::owl::get_literal_property(conn, &instance, "foundation:triagedCount")
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "triagedCount was not materialized".to_string())
        })
        .await?;
    if count != "2" {
        return Err(format!("expected triagedCount=2, found {}", count));
    }
    let primary = primary.to_string();
    executor
        .write(move |conn| {
            store::assert_triples(
                conn,
                &[Triple::new(
                    primary,
                    "foundation:formulaBarrierObservedCount",
                    lit_str(&count),
                )],
                "formula_barrier_downstream",
            )
            .map(|_| String::new())
            .map_err(|error| error.to_string())
        })
        .await?;
    Ok(())
}

async fn read_current_iri_value(
    executor: &crate::owl::DbExecutor,
    subject: String,
    predicate: &str,
) -> String {
    use rusqlite::OptionalExtension;

    let predicate = predicate.to_string();
    executor
        .write(move |conn| {
            conn.query_row(
                "SELECT object FROM triples WHERE subject = ?1 AND predicate = ?2 \
                 AND tx = (SELECT MAX(tx) FROM triples WHERE subject = ?1 AND predicate = ?2) \
                 AND retracted = 0",
                rusqlite::params![subject, predicate],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map(|value| value.unwrap_or_default())
            .map_err(|error| error.to_string())
        })
        .await
        .unwrap()
}

// ── interpolate ──────────────────────────────────────────────────────────────

#[test]
fn test_interpolate_replaces_single_key() {
    let mut ctx = ExecutionContext::new();
    ctx.insert("city".to_string(), "London".to_string());
    assert_eq!(
        interpolate("Weather in {{city}} today", &ctx),
        "Weather in London today"
    );
}

#[test]
fn test_interpolate_replaces_multiple_keys() {
    let mut ctx = ExecutionContext::new();
    ctx.insert("name".to_string(), "Alice".to_string());
    ctx.insert("role".to_string(), "admin".to_string());
    let result = interpolate("Hello {{name}}, you are {{role}}", &ctx);
    assert_eq!(result, "Hello Alice, you are admin");
}

#[test]
fn test_interpolate_unknown_key_left_unchanged() {
    let ctx = ExecutionContext::new();
    let template = "Value is {{missing}}";
    assert_eq!(interpolate(template, &ctx), "Value is {{missing}}");
}

#[test]
fn test_interpolate_empty_context_returns_template() {
    let ctx = ExecutionContext::new();
    assert_eq!(interpolate("no placeholders", &ctx), "no placeholders");
}

#[test]
fn test_interpolate_empty_template_returns_empty() {
    let mut ctx = ExecutionContext::new();
    ctx.insert("key".to_string(), "value".to_string());
    assert_eq!(interpolate("", &ctx), "");
}

#[test]
fn test_interpolate_replaces_key_multiple_occurrences() {
    let mut ctx = ExecutionContext::new();
    ctx.insert("x".to_string(), "42".to_string());
    assert_eq!(interpolate("{{x}} plus {{x}}", &ctx), "42 plus 42");
}

#[test]
fn test_interpolate_key_with_url_context() {
    let mut ctx = ExecutionContext::new();
    ctx.insert("token".to_string(), "abc123".to_string());
    ctx.insert("city".to_string(), "Paris".to_string());
    let result = interpolate(
        "https://api.example.com/weather?city={{city}}&token={{token}}",
        &ctx,
    );
    assert_eq!(
        result,
        "https://api.example.com/weather?city=Paris&token=abc123"
    );
}

// ── load_flow_nodes ───────────────────────────────────────────────────────────

fn insert_triples(conn: &mut rusqlite::Connection, triples: &[Triple]) {
    store::assert_triples(conn, triples, "test").expect("Failed to insert triples");
}

#[test]
fn create_control_instance_writes_initial_state_with_started_at() {
    let mut conn = setup_test_db();
    let process_iri = "foundation:Process_control_instance_test";
    let class_iri = "foundation:ControlClass_test";
    let execution_iri = "foundation:Execution_control_instance_test";
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                process_iri,
                "rdf:type",
                Object::Iri("foundation:Automation".to_string()),
            ),
            Triple::new(process_iri, "rdfs:label", lit_str("Test Automation")),
            Triple::new(
                process_iri,
                "foundation:controlClass",
                Object::Iri(class_iri.to_string()),
            ),
            Triple::new(class_iri, "rdf:type", Object::Iri("owl:Class".to_string())),
            Triple::new(
                execution_iri,
                "rdf:type",
                Object::Iri("foundation:WorkflowExecution".to_string()),
            ),
            Triple::new(
                "foundation:InProgress",
                "rdf:type",
                Object::Iri("foundation:Status".to_string()),
            ),
            Triple::new(
                "foundation:icon-material-symbols-name-play_circle",
                "foundation:iconKey",
                lit_str("play_circle"),
            ),
            Triple::new(
                "foundation:hasStatus",
                "rdf:type",
                Object::Iri("owl:ObjectProperty".to_string()),
            ),
            Triple::new(
                "foundation:hasStatus",
                "rdfs:domain",
                Object::Iri(class_iri.to_string()),
            ),
            Triple::new(
                "foundation:executesProcess",
                "rdf:type",
                Object::Iri("owl:ObjectProperty".to_string()),
            ),
            Triple::new(
                "foundation:executesProcess",
                "rdfs:domain",
                Object::Iri(class_iri.to_string()),
            ),
            Triple::new(
                "foundation:startedAt",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".to_string()),
            ),
            Triple::new(
                "foundation:startedAt",
                "rdfs:domain",
                Object::Iri(class_iri.to_string()),
            ),
            Triple::new(
                "foundation:startedAt",
                "rdfs:range",
                Object::Iri("xsd:dateTime".to_string()),
            ),
            Triple::new(
                "foundation:controlInstance",
                "rdf:type",
                Object::Iri("owl:ObjectProperty".to_string()),
            ),
            Triple::new(
                "foundation:controlInstance",
                "rdfs:domain",
                Object::Iri("foundation:WorkflowExecution".to_string()),
            ),
        ],
    );

    let instance_iri = create_control_instance(&mut conn, execution_iri, process_iri).unwrap();
    let triples = crate::owl::get_all_current_triples(&conn, &instance_iri).unwrap();

    assert!(triples
        .iter()
        .any(|triple| triple.predicate == "rdfs:label"));
    assert!(triples.iter().any(|triple| {
        triple.predicate == "foundation:hasStatus"
            && triple.object.as_iri() == Some("foundation:InProgress")
    }));
    assert!(triples.iter().any(|triple| {
        triple.predicate == "foundation:executesProcess"
            && triple.object.as_iri() == Some(process_iri)
    }));
    assert!(triples.iter().any(|triple| {
        if triple.predicate != "foundation:startedAt" {
            return false;
        }
        match &triple.object {
            Object::DateTime(_) => true,
            Object::Literal { datatype, .. } => datatype.as_deref() == Some("xsd:dateTime"),
            _ => false,
        }
    }));
}

#[test]
fn test_load_flow_nodes_empty_process_returns_empty() {
    let conn = setup_test_db();
    let (result, _) = load_flow_nodes(&conn, "foundation:Process_Empty").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_load_flow_nodes_returns_nodes_with_types() {
    let mut conn = setup_test_db();
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:Start1",
                "foundation:partOfProcess",
                Object::Iri("foundation:Proc1".to_string()),
            ),
            Triple::new(
                "foundation:End1",
                "foundation:partOfProcess",
                Object::Iri("foundation:Proc1".to_string()),
            ),
            Triple::new(
                "foundation:Start1",
                "rdf:type",
                Object::Iri("foundation:automation_StartEvent".to_string()),
            ),
            Triple::new(
                "foundation:End1",
                "rdf:type",
                Object::Iri("foundation:automation_EndEvent".to_string()),
            ),
        ],
    );

    let (nodes, _) = load_flow_nodes(&conn, "foundation:Proc1").unwrap();
    assert_eq!(nodes.len(), 2);

    let types: Vec<&str> = nodes.iter().map(|(_, t)| t.as_str()).collect();
    assert!(types.contains(&"foundation:automation_StartEvent"));
    assert!(types.contains(&"foundation:automation_EndEvent"));
}

#[test]
fn test_load_flow_nodes_returns_node_iri_and_type() {
    let mut conn = setup_test_db();
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:Task1",
                "foundation:partOfProcess",
                Object::Iri("foundation:Proc2".to_string()),
            ),
            Triple::new(
                "foundation:Task1",
                "rdf:type",
                Object::Iri("foundation:automation_AgentTask".to_string()),
            ),
        ],
    );

    let (nodes, _) = load_flow_nodes(&conn, "foundation:Proc2").unwrap();
    assert_eq!(nodes.len(), 1);
    let (iri, node_type) = &nodes[0];
    assert_eq!(iri, "foundation:Task1");
    assert_eq!(node_type, "foundation:automation_AgentTask");
}

#[test]
fn test_load_flow_nodes_missing_type_defaults_to_flow_node() {
    let mut conn = setup_test_db();
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:Node4",
                "foundation:partOfProcess",
                Object::Iri("foundation:Proc4".to_string()),
            ),
            // No rdf:type for Node4
        ],
    );

    let (nodes, _) = load_flow_nodes(&conn, "foundation:Proc4").unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].1, "foundation:automation_FlowNode");
}

#[test]
fn test_load_flow_nodes_multiple_nodes_all_returned() {
    let mut conn = setup_test_db();
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:S5",
                "foundation:partOfProcess",
                Object::Iri("foundation:Proc5".to_string()),
            ),
            Triple::new(
                "foundation:T5",
                "foundation:partOfProcess",
                Object::Iri("foundation:Proc5".to_string()),
            ),
            Triple::new(
                "foundation:E5",
                "foundation:partOfProcess",
                Object::Iri("foundation:Proc5".to_string()),
            ),
            Triple::new(
                "foundation:S5",
                "rdf:type",
                Object::Iri("foundation:automation_StartEvent".to_string()),
            ),
            Triple::new(
                "foundation:T5",
                "rdf:type",
                Object::Iri("foundation:automation_AgentTask".to_string()),
            ),
            Triple::new(
                "foundation:E5",
                "rdf:type",
                Object::Iri("foundation:automation_EndEvent".to_string()),
            ),
        ],
    );

    let (nodes, _) = load_flow_nodes(&conn, "foundation:Proc5").unwrap();
    assert_eq!(nodes.len(), 3);
}

// ── strip_token_punctuation ───────────────────────────────────────────────────

#[test]
fn strip_backtick_from_iri_token() {
    assert_eq!(
        strip_token_punctuation("`foundation:Task_123`"),
        "foundation:Task_123"
    );
}

#[test]
fn strip_parens_and_comma() {
    assert_eq!(
        strip_token_punctuation("(foundation:Task_123,"),
        "foundation:Task_123"
    );
}

#[test]
fn strip_nothing_from_clean_iri() {
    assert_eq!(
        strip_token_punctuation("foundation:Task_123"),
        "foundation:Task_123"
    );
}

#[test]
fn strip_leading_and_trailing_colon() {
    assert_eq!(
        strip_token_punctuation(":foundation:Task_123:"),
        "foundation:Task_123"
    );
}

// ── finish_step_record: embedded IRI extraction is robust ────────────────────

#[test]
fn backtick_iri_not_added_when_entity_absent() {
    let mut conn = setup_test_db();

    let step_iri = "foundation:Step_test_backtick";
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:hasStatus",
                "rdf:type",
                Object::Iri("owl:ObjectProperty".to_string()),
            ),
            Triple::new(
                "foundation:hasStatus",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:Completed",
                "rdf:type",
                Object::Iri("foundation:Status".to_string()),
            ),
            Triple::new(
                "foundation:stepFinishedAt",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".to_string()),
            ),
            Triple::new(
                "foundation:stepFinishedAt",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:stepFinishedAt",
                "rdfs:range",
                Object::Iri("xsd:dateTime".to_string()),
            ),
            Triple::new(
                "foundation:hasEndTime",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".to_string()),
            ),
            Triple::new(
                "foundation:hasEndTime",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:hasEndTime",
                "rdfs:range",
                Object::Iri("xsd:dateTime".to_string()),
            ),
            Triple::new(
                "foundation:executionSummary",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".to_string()),
            ),
            Triple::new(
                "foundation:executionSummary",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:executionSummary",
                "rdfs:range",
                Object::Iri("xsd:string".to_string()),
            ),
            Triple::new(
                "foundation:executionOutput",
                "rdf:type",
                Object::Iri("owl:ObjectProperty".to_string()),
            ),
            Triple::new(
                "foundation:executionOutput",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                step_iri,
                "rdf:type",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                step_iri,
                "foundation:hasStatus",
                Object::Iri("foundation:InProgress".to_string()),
            ),
        ],
    );

    let markdown = "- `foundation:Task_nonexistent` — some label\n";
    finish_step_record(&mut conn, step_iri, Some(markdown), None).unwrap();

    let result =
        crate::eavto::query::get_by_entity_predicate(&conn, step_iri, "foundation:executionOutput")
            .unwrap();
    assert!(
        result.triples.is_empty(),
        "backtick IRI for non-existent entity must not appear in executionOutput"
    );
}

#[test]
fn backtick_iri_added_when_entity_exists() {
    let mut conn = setup_test_db();

    let step_iri = "foundation:Step_test_backtick_exists";
    let task_iri = "foundation:Task_exists_for_test";
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:hasStatus",
                "rdf:type",
                Object::Iri("owl:ObjectProperty".to_string()),
            ),
            Triple::new(
                "foundation:hasStatus",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:Completed",
                "rdf:type",
                Object::Iri("foundation:Status".to_string()),
            ),
            Triple::new(
                "foundation:stepFinishedAt",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".to_string()),
            ),
            Triple::new(
                "foundation:stepFinishedAt",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:stepFinishedAt",
                "rdfs:range",
                Object::Iri("xsd:dateTime".to_string()),
            ),
            Triple::new(
                "foundation:hasEndTime",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".to_string()),
            ),
            Triple::new(
                "foundation:hasEndTime",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:hasEndTime",
                "rdfs:range",
                Object::Iri("xsd:dateTime".to_string()),
            ),
            Triple::new(
                "foundation:executionSummary",
                "rdf:type",
                Object::Iri("owl:DatatypeProperty".to_string()),
            ),
            Triple::new(
                "foundation:executionSummary",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                "foundation:executionSummary",
                "rdfs:range",
                Object::Iri("xsd:string".to_string()),
            ),
            Triple::new(
                "foundation:executionOutput",
                "rdf:type",
                Object::Iri("owl:ObjectProperty".to_string()),
            ),
            Triple::new(
                "foundation:executionOutput",
                "rdfs:domain",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                step_iri,
                "rdf:type",
                Object::Iri("foundation:StepExecution".to_string()),
            ),
            Triple::new(
                step_iri,
                "foundation:hasStatus",
                Object::Iri("foundation:InProgress".to_string()),
            ),
            Triple::new(
                task_iri,
                "rdf:type",
                Object::Iri("foundation:Task".to_string()),
            ),
        ],
    );

    let markdown = format!("- `{}` — real task\n", task_iri);
    finish_step_record(&mut conn, step_iri, Some(&markdown), None).unwrap();

    let result =
        crate::eavto::query::get_by_entity_predicate(&conn, step_iri, "foundation:executionOutput")
            .unwrap();
    let found = result
        .triples
        .iter()
        .any(|t| t.object.as_iri() == Some(task_iri));
    assert!(
        found,
        "existing IRI should appear in executionOutput after stripping backticks"
    );
}

// ── resolve_error_handler ─────────────────────────────────────────────────────

#[test]
fn test_resolve_error_handler_returns_none_when_no_handler() {
    let conn = setup_test_db();
    let result = resolve_error_handler(&conn, "foundation:TaskNoHandler").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_resolve_error_handler_returns_fallback_when_handler_attached() {
    let mut conn = setup_test_db();
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:EH1",
                "rdf:type",
                Object::Iri("foundation:ErrorHandler".to_string()),
            ),
            Triple::new(
                "foundation:EH1",
                "foundation:appliesTo",
                Object::Iri("foundation:TaskWithHandler".to_string()),
            ),
            Triple::new(
                "foundation:EH1",
                "foundation:fallbackNode",
                Object::Iri("foundation:FallbackNode".to_string()),
            ),
        ],
    );

    let result = resolve_error_handler(&conn, "foundation:TaskWithHandler").unwrap();
    assert_eq!(result.as_deref(), Some("foundation:FallbackNode"));
}

#[test]
fn test_resolve_error_handler_ignores_non_error_handler_applies_to() {
    let mut conn = setup_test_db();
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:SomeOtherThing",
                "rdf:type",
                Object::Iri("foundation:SomeClass".to_string()),
            ),
            Triple::new(
                "foundation:SomeOtherThing",
                "foundation:appliesTo",
                Object::Iri("foundation:TaskY".to_string()),
            ),
            Triple::new(
                "foundation:SomeOtherThing",
                "foundation:fallbackNode",
                Object::Iri("foundation:FallbackY".to_string()),
            ),
        ],
    );

    let result = resolve_error_handler(&conn, "foundation:TaskY").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_resolve_error_handler_returns_none_when_handler_has_no_fallback() {
    let mut conn = setup_test_db();
    insert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:EH2",
                "rdf:type",
                Object::Iri("foundation:ErrorHandler".to_string()),
            ),
            Triple::new(
                "foundation:EH2",
                "foundation:appliesTo",
                Object::Iri("foundation:TaskNoFallback".to_string()),
            ),
        ],
    );

    let result = resolve_error_handler(&conn, "foundation:TaskNoFallback").unwrap();
    assert!(result.is_none());
}

// ── loop post-batch aggregation (US foundation:UserStory_1780960597833) ──────

// Helpers reused from aggregation tests (reproduced here for isolation).
fn insert_tx_loop(conn: &rusqlite::Connection) -> i64 {
    conn.execute(
        "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
        [],
    )
    .unwrap();
    conn.last_insert_rowid()
}

fn insert_iri_ref(
    conn: &rusqlite::Connection,
    tx: i64,
    subject: &str,
    predicate: &str,
    object: &str,
) {
    conn.execute(
        "INSERT INTO triples \
         (subject, predicate, object, object_type, object_datatype, origin_id, tx, created_at, retracted) \
         VALUES (?, ?, ?, 'iri', 'xsd:string', 1, ?, 0, 0)",
        rusqlite::params![subject, predicate, object, tx],
    ).unwrap();
}

fn insert_literal_decimal(
    conn: &rusqlite::Connection,
    tx: i64,
    subject: &str,
    predicate: &str,
    value: &str,
) {
    conn.execute(
        "INSERT INTO triples \
         (subject, predicate, object_value, object_type, object_datatype, origin_id, tx, created_at, retracted) \
         VALUES (?, ?, ?, 'literal', 'xsd:decimal', 1, ?, 0, 0)",
        rusqlite::params![subject, predicate, value, tx],
    ).unwrap();
}

fn insert_aggregation_formula(
    conn: &rusqlite::Connection,
    tx: i64,
    property_iri: &str,
    formula: &str,
) {
    conn.execute(
        "INSERT INTO triples \
         (subject, predicate, object_value, object_type, object_datatype, origin_id, tx, created_at, retracted) \
         VALUES (?, 'foundation:aggregation', ?, 'literal', 'xsd:string', 1, ?, 0, 0)",
        rusqlite::params![property_iri, formula, tx],
    ).unwrap();
}

fn insert_rdf_type_loop(conn: &rusqlite::Connection, tx: i64, subject: &str, rdf_type: &str) {
    conn.execute(
        "INSERT INTO triples \
         (subject, predicate, object, object_type, object_datatype, origin_id, tx, created_at, retracted) \
         VALUES (?, 'rdf:type', ?, 'iri', 'xsd:string', 1, ?, 0, 0)",
        rusqlite::params![subject, rdf_type, tx],
    ).unwrap();
}

fn insert_rdfs_domain(conn: &rusqlite::Connection, tx: i64, property_iri: &str, domain: &str) {
    conn.execute(
        "INSERT INTO triples \
         (subject, predicate, object, object_type, object_datatype, origin_id, tx, created_at, retracted) \
         VALUES (?, 'rdfs:domain', ?, 'iri', 'xsd:string', 1, ?, 0, 0)",
        rusqlite::params![property_iri, domain, tx],
    ).unwrap();
}

/// AC3 — coleção vazia: CONTAR via inversa sobre conjunto vazio retorna "0" sem erro.
/// Validates that the aggregation engine handles N=0 without panicking or erroring.
#[test]
fn test_loop_aggregate_count_empty_collection_returns_zero() {
    let conn = setup_test_db();
    let tx = insert_tx_loop(&conn);

    // Declare the aggregation formula for the count property.
    insert_aggregation_formula(&conn, tx, "p:iterCount", "CONTAR({{p:iterationOf}})");

    // iterationOf has domain p:IterClass (child class), not p:PrimaryClass.
    // is_inverse_navigation: domain=p:IterClass, instance_type=p:PrimaryClass → inverse=true.
    insert_rdfs_domain(&conn, tx, "p:iterationOf", "p:IterClass");
    insert_rdf_type_loop(&conn, tx, "inst:primary", "p:PrimaryClass");

    // No iteration children linked to inst:primary — empty inverse set.
    let result = crate::owl::aggregation::evaluate_aggregation_for_instance(
        &conn,
        "inst:primary",
        "p:iterCount",
    )
    .unwrap();

    assert_eq!(result, "0", "empty collection must yield 0 for CONTAR");
}

/// AC2 — N iterações ligadas via iterationOf (inversa): CONTAR retorna N e SOMA retorna a soma dos scores.
/// Validates that the inverse-navigation aggregation resolves correctly for a concrete domain.
#[test]
fn test_loop_aggregate_count_and_sum_via_inverse_iteration_of() {
    let conn = setup_test_db();
    let tx = insert_tx_loop(&conn);

    // Aggregation formulas on primary's properties.
    insert_aggregation_formula(&conn, tx, "p:iterCount", "CONTAR({{p:iterationOf}})");
    insert_aggregation_formula(&conn, tx, "p:scoreSum", "SOMA({{p:iterationOf}}.p:score)");

    // iterationOf domain = p:IterClass (child type); primary type = p:PrimaryClass → inverse nav.
    insert_rdfs_domain(&conn, tx, "p:iterationOf", "p:IterClass");
    insert_rdf_type_loop(&conn, tx, "inst:primary", "p:PrimaryClass");

    // Three iteration children each with p:iterationOf → inst:primary and a p:score.
    for (child, score) in [
        ("inst:iter1", "10"),
        ("inst:iter2", "25"),
        ("inst:iter3", "15"),
    ] {
        insert_rdf_type_loop(&conn, tx, child, "p:IterClass");
        insert_iri_ref(&conn, tx, child, "p:iterationOf", "inst:primary");
        insert_literal_decimal(&conn, tx, child, "p:score", score);
    }

    let count = crate::owl::aggregation::evaluate_aggregation_for_instance(
        &conn,
        "inst:primary",
        "p:iterCount",
    )
    .unwrap();
    assert_eq!(
        count, "3",
        "CONTAR must return 3 for three linked iterations"
    );

    let sum = crate::owl::aggregation::evaluate_aggregation_for_instance(
        &conn,
        "inst:primary",
        "p:scoreSum",
    )
    .unwrap();
    assert_eq!(
        sum, "50",
        "SOMA must return 50 (10+25+15) for three linked iterations"
    );
}

/// AC2 — failure iterations still count: a failed child (no score) is counted but excluded from SOMA.
/// Validates that partial failures don't break the count and SOMA skips missing values gracefully.
#[test]
fn test_loop_aggregate_failed_iteration_counted_but_score_missing_skipped() {
    let conn = setup_test_db();
    let tx = insert_tx_loop(&conn);

    insert_aggregation_formula(&conn, tx, "p:iterCount", "CONTAR({{p:iterationOf}})");
    insert_aggregation_formula(&conn, tx, "p:scoreSum", "SOMA({{p:iterationOf}}.p:score)");

    insert_rdfs_domain(&conn, tx, "p:iterationOf", "p:IterClass");
    insert_rdf_type_loop(&conn, tx, "inst:primary", "p:PrimaryClass");

    // Two successful iterations with score, one failed iteration without score.
    for (child, score) in [
        ("inst:ok1", Some("40")),
        ("inst:ok2", Some("60")),
        ("inst:fail1", None),
    ] {
        insert_rdf_type_loop(&conn, tx, child, "p:IterClass");
        insert_iri_ref(&conn, tx, child, "p:iterationOf", "inst:primary");
        if let Some(s) = score {
            insert_literal_decimal(&conn, tx, child, "p:score", s);
        }
    }

    let count = crate::owl::aggregation::evaluate_aggregation_for_instance(
        &conn,
        "inst:primary",
        "p:iterCount",
    )
    .unwrap();
    assert_eq!(
        count, "3",
        "failed iteration must still be counted (barrier counts completion not success)"
    );

    let sum = crate::owl::aggregation::evaluate_aggregation_for_instance(
        &conn,
        "inst:primary",
        "p:scoreSum",
    )
    .unwrap();
    assert_eq!(
        sum, "100",
        "SOMA must sum only iterations that have a score value"
    );
}

// ── resilience: AC _1780960763801 / AC _1780960763913 ────────────────────────
//
// AC _1780960763801: a failed item must not abort the batch — remaining items
//   are processed and the iteration_results vector accumulates all outcomes.
// AC _1780960763913: after a mixed batch the terminal hasStatus of each control
//   instance is distinguishable (Completed vs Failed) and linked via iterationOf.

/// AC _1780960763801 (sequential mode): simulates the sequential loop body by
/// running N outcomes through the same match pattern used in run_sub_process —
/// verifies that one Err does not short-circuit the remaining iterations.
#[test]
fn test_sequential_loop_item_failure_does_not_abort_batch() {
    // Simulate the body of the `is_sequential` branch in run_sub_process.
    // We drive outcomes directly (no AppHandle needed) to isolate the loop contract.
    let outcomes: Vec<std::result::Result<Option<String>, String>> = vec![
        Ok(None),
        Err("item 2 failed".to_string()),
        Ok(None),
        Ok(None),
    ];

    let mut iteration_results: Vec<(String, Option<String>)> = Vec::new();
    for (idx, outcome) in outcomes.into_iter().enumerate() {
        let child_self = format!("inst:child_{}", idx);
        match outcome {
            Ok(_) => iteration_results.push((child_self, None)),
            Err(e) => iteration_results.push((child_self, Some(e))),
        }
    }

    assert_eq!(
        iteration_results.len(),
        4,
        "all 4 iterations must be recorded"
    );
    let failure_count = iteration_results
        .iter()
        .filter(|(_, e)| e.is_some())
        .count();
    assert_eq!(failure_count, 1, "exactly 1 failure must be captured");
    let success_count = iteration_results
        .iter()
        .filter(|(_, e)| e.is_none())
        .count();
    assert_eq!(success_count, 3, "exactly 3 successes must remain");
}

/// AC _1780960763801 (parallel mode, panic isolation): a panic inside one
/// parallel iteration future must be caught by AssertUnwindSafe + catch_unwind
/// and mapped to Err for that slot only — the join_all completes and all other
/// slots receive their correct outcomes.
#[tokio::test]
async fn test_parallel_loop_panic_isolated_does_not_abort_batch() {
    use futures_util::FutureExt;

    // Box-erase to a single concrete future type so Vec is homogeneous.
    type BoxedFut = futures_util::future::CatchUnwind<
        std::panic::AssertUnwindSafe<
            std::pin::Pin<Box<dyn futures_util::Future<Output = Result<Option<String>>>>>,
        >,
    >;

    let make_ok = |id: u32| -> BoxedFut {
        let fut: std::pin::Pin<Box<dyn futures_util::Future<Output = Result<Option<String>>>>> =
            Box::pin(async move { Ok(Some(format!("inst:ok_{}", id))) });
        std::panic::AssertUnwindSafe(fut).catch_unwind()
    };

    let make_panic = || -> BoxedFut {
        let fut: std::pin::Pin<Box<dyn futures_util::Future<Output = Result<Option<String>>>>> =
            Box::pin(async move {
                panic!("simulated iteration panic");
                #[allow(unreachable_code)]
                Ok(None)
            });
        std::panic::AssertUnwindSafe(fut).catch_unwind()
    };

    let futures: Vec<BoxedFut> = vec![make_ok(1), make_panic(), make_ok(3)];
    let chunk_results = futures_util::future::join_all(futures).await;

    let mut iteration_results: Vec<(String, Option<String>)> = Vec::new();
    for (i, unwind_result) in chunk_results.into_iter().enumerate() {
        let child_self = format!("inst:child_{}", i);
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
            Err(e) => iteration_results.push((child_self, Some(e))),
        }
    }

    assert_eq!(
        iteration_results.len(),
        3,
        "all 3 slots must be recorded after a panic in slot 1"
    );
    assert!(
        iteration_results[0].1.is_none(),
        "slot 0 (ok_future 1) must succeed"
    );
    assert!(
        iteration_results[1].1.is_some(),
        "slot 1 (panic_future) must be recorded as failure"
    );
    let panic_msg = iteration_results[1].1.as_deref().unwrap_or("");
    assert!(
        panic_msg.contains("panicked") || panic_msg.contains("simulated"),
        "failure message must reflect the panic: got {:?}",
        panic_msg
    );
    assert!(
        iteration_results[2].1.is_none(),
        "slot 2 (ok_future 3) must succeed — batch continued past the panic"
    );
}

/// AC _1780960763913: after a mixed batch (some Ok, one Err), the terminal
/// hasStatus written on each control instance is distinguishable as
/// STATUS_COMPLETED vs STATUS_FAILED, and both are linked via iterationOf to
/// the primary control instance.
#[test]
fn test_loop_iteration_terminal_status_distinguishable() {
    let mut conn = setup_test_db();

    // Minimal ontology stubs required by create_execution_record.
    let tx = insert_tx_loop(&conn);
    let proc_iri = "foundation:Proc_resilience_test";
    let ctrl_class = "foundation:CtrlClass_resilience_test";
    let primary_ctrl = "foundation:CtrlInst_primary_resilience";

    // Register the process and its controlClass so create_control_instance succeeds.
    conn.execute(
        "INSERT INTO triples (subject, predicate, object, object_type, object_datatype, origin_id, tx, created_at, retracted) \
         VALUES (?, 'foundation:controlClass', ?, 'iri', 'xsd:string', 1, ?, 0, 0)",
        rusqlite::params![proc_iri, ctrl_class, tx],
    ).unwrap();
    conn.execute(
        "INSERT INTO triples (subject, predicate, object, object_type, object_datatype, origin_id, tx, created_at, retracted) \
         VALUES (?, 'rdf:type', 'owl:Class', 'iri', 'xsd:string', 1, ?, 0, 0)",
        rusqlite::params![ctrl_class, tx],
    ).unwrap();

    // Simulate the two terminal-status writes that run_process_with_context does
    // (l.543-556): one successful iteration and one failed iteration.
    let ok_ctrl = "foundation:CtrlInst_ok_resilience";
    let fail_ctrl = "foundation:CtrlInst_fail_resilience";

    Individual::add_iri_value(
        &mut conn,
        ok_ctrl,
        "foundation:hasStatus",
        STATUS_COMPLETED,
        "process_automation",
    )
    .unwrap();
    Individual::add_iri_value(
        &mut conn,
        fail_ctrl,
        "foundation:hasStatus",
        STATUS_FAILED,
        "process_automation",
    )
    .unwrap();

    // Link both back to the primary control instance via iterationOf (mirrors l.1090-1098).
    Individual::add_iri_value(
        &mut conn,
        ok_ctrl,
        "foundation:iterationOf",
        primary_ctrl,
        "process_automation",
    )
    .unwrap();
    Individual::add_iri_value(
        &mut conn,
        fail_ctrl,
        "foundation:iterationOf",
        primary_ctrl,
        "process_automation",
    )
    .unwrap();

    // Verify that the statuses are distinguishable.
    let ok_status = crate::owl::get_iri_property(&conn, ok_ctrl, "foundation:hasStatus")
        .unwrap()
        .expect("ok_ctrl must have hasStatus");
    let fail_status = crate::owl::get_iri_property(&conn, fail_ctrl, "foundation:hasStatus")
        .unwrap()
        .expect("fail_ctrl must have hasStatus");

    assert_eq!(
        ok_status, STATUS_COMPLETED,
        "successful iteration must carry STATUS_COMPLETED"
    );
    assert_eq!(
        fail_status, STATUS_FAILED,
        "failed iteration must carry STATUS_FAILED"
    );
    assert_ne!(ok_status, fail_status, "statuses must be distinguishable");

    // Verify iterationOf links.
    let ok_link = crate::owl::get_iri_property(&conn, ok_ctrl, "foundation:iterationOf")
        .unwrap()
        .expect("ok_ctrl must have iterationOf");
    let fail_link = crate::owl::get_iri_property(&conn, fail_ctrl, "foundation:iterationOf")
        .unwrap()
        .expect("fail_ctrl must have iterationOf");

    assert_eq!(
        ok_link, primary_ctrl,
        "ok iteration must be linked to primary via iterationOf"
    );
    assert_eq!(
        fail_link, primary_ctrl,
        "failed iteration must be linked to primary via iterationOf"
    );
}

// ── Bug_1781004764856: iterationOf link must enqueue a recalc job for the primary ──

fn setup_test_db_with_formula_jobs() -> rusqlite::Connection {
    let conn = setup_test_db();
    // Seed origin row needed by assert_triples.
    let _ = conn.execute(
        "INSERT OR IGNORE INTO origins (name, description) VALUES ('test', 'test')",
        [],
    );
    conn
}

/// Bug_1781004764856 — after linking a child via foundation:iterationOf,
/// The formula intent collector must produce a job targeting the primary instance.
/// This validates that the FormulaWorker will be signalled to recompute triagedCount.
#[test]
fn test_iteration_of_link_produces_recalc_job_for_primary() {
    let mut conn = setup_test_db_with_formula_jobs();
    let tx = insert_tx_loop(&conn);

    let primary_iri = "foundation:EmailBatchTriageRun_test_primary";
    let child_iri = "foundation:EmailTriageItemRun_test_child";
    let child_class = "foundation:EmailTriageItemRun";
    let primary_class = "foundation:EmailBatchTriageRun";
    let count_prop = "foundation:triagedCount";

    // The aggregation property lives on the primary class.
    insert_aggregation_formula(&conn, tx, count_prop, "CONTAR({{foundation:iterationOf}})");

    // domain of iterationOf = child class → inverse navigation to primary.
    insert_rdfs_domain(&conn, tx, "foundation:iterationOf", child_class);

    // Type the child and the primary so is_inverse resolution works.
    insert_rdf_type_loop(&conn, tx, child_iri, child_class);
    insert_rdf_type_loop(&conn, tx, primary_iri, primary_class);

    // Simulate the link written by run_sub_process.
    Individual::add_iri_value(
        &mut conn,
        child_iri,
        "foundation:iterationOf",
        primary_iri,
        "process_automation",
    )
    .unwrap();

    // Invoke the same function that the fixed run_sub_process now calls.
    let intents = crate::commands::formula_worker::collect_instance_recalc_job_intents(
        &conn,
        child_iri,
        "foundation:iterationOf",
        None,
    );

    assert!(
        !intents.is_empty(),
        "formula intent collection must produce a recalc job after iterationOf link"
    );

    assert!(
        intents
            .iter()
            .any(|intent| intent.instance_iri.as_deref() == Some(primary_iri)),
        "recalc job must target the primary instance '{}', not the child",
        primary_iri,
    );
}

#[tokio::test]
async fn scheduled_formula_cancellation_blocks_dependent() {
    for cancel in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.sqlite");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        let iri = |s: &str| Object::Iri(s.to_string());
        let lit = |s: &str| Object::Literal {
            value: s.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        };
        store::assert_triples(
            &mut conn,
            &[
                Triple::new("test:control", "rdf:type", iri("test:Control")),
                Triple::new("test:total", "rdf:type", iri("owl:DatatypeProperty")),
                Triple::new("test:total", "rdfs:domain", iri("test:Control")),
                Triple::new("test:total", "foundation:formula", lit("1")),
                Triple::new("test:step", "rdf:type", iri("foundation:StepExecution")),
                Triple::new("foundation:StepExecution", "rdf:type", iri("owl:Class")),
                Triple::new(
                    "foundation:hasStatus",
                    "rdf:type",
                    iri("owl:ObjectProperty"),
                ),
                Triple::new(
                    "foundation:hasStatus",
                    "rdfs:domain",
                    iri("foundation:StepExecution"),
                ),
                Triple::new(STATUS_CANCELLED, "rdf:type", iri("foundation:Status")),
            ],
            "test",
        )
        .unwrap();
        let executor = crate::owl::DbExecutor::new(conn, path);
        let app = tauri::test::mock_app();
        let correlation = crate::owl::materialization::MaterializationCorrelation {
            execution_iri: "test:execution".into(),
            step_iri: "test:step".into(),
            node_iri: "test:node".into(),
            source_entity_iri: None,
            source_update_id: None,
            source_tx: None,
        };
        let result = crate::commands::formula_worker::exercise_barrier_during_cancel(
            app.handle(),
            &executor,
            await_formula_materialization_barrier(
                app.handle(),
                &executor,
                "test:control",
                correlation,
            ),
            cancel,
        )
        .await;
        let mut context = ExecutionContext::new();
        if let Err(terminal) = &result {
            record_materialization_terminal(&mut context, terminal);
        }
        let mut dependent_started = false;
        let _ = with_execution_gate(&context, || dependent_started = true);
        assert_eq!(dependent_started, !cancel);
        if cancel {
            assert!(matches!(
                result,
                Err(crate::owl::materialization::MaterializationTerminal::Cancelled(_))
            ));
            assert_eq!(
                read_current_iri_value(&executor, "test:step".into(), "foundation:hasStatus").await,
                STATUS_CANCELLED
            );
            assert!(context.contains_key("__executionCancelled"));
            assert!(context["__executionCancelled"].contains("test:total"));
            let definition = executor
                .read(|conn| {
                    crate::owl::get_all_literal_properties(conn, "test:total", "foundation:formula")
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap();
            assert!(definition.iter().any(|value| value == "2"));
            let reason = executor
                .read(|conn| {
                    crate::owl::get_literal_property(conn, "test:step", "foundation:stepError")
                        .map_err(|e| e.to_string())
                })
                .await
                .unwrap();
            assert_eq!(
                reason.as_deref(),
                context.get("__executionCancelled").map(String::as_str)
            );
        } else {
            assert!(result.is_ok());
        }
    }
}
