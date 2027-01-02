// @bug foundation:Bug_1798653908629
// @ac foundation:AcceptanceCriterion_1798653908981
use super::*;
use crate::owl::{assert_raw_triples, Object, Triple};
use std::path::PathBuf;

const CLASS: &str = "test:Class";
const SUM: &str = "{{test:a}} + {{test:b}}";
const OWNER: &str = "test:i0000";

fn literal_fact(subject: &str, property: &str, text: &str) -> Triple {
    Triple::new(subject, property, Object::Literal {
        value: text.into(), datatype: Some("xsd:string".into()), language: None,
    })
}

fn fixture(n: usize, formulas: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, i64) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recovery.db");
    let mut conn = foundation_core::eavto::test_helpers::setup_bulk_test_db();
    let mut facts = Vec::new();
    for &(property, expression) in formulas {
        facts.extend([
            Triple::new(property, "rdfs:domain", Object::Iri(CLASS.into())),
            Triple::new(property, "rdfs:range", Object::Iri("xsd:integer".into())),
            literal_fact(property, "foundation:formula", expression),
        ]);
    }
    for i in 0..n {
        let id = format!("test:i{i:04}");
        facts.extend([
            Triple::new(&id, "rdf:type", Object::Iri(CLASS.into())),
            Triple::new(&id, "test:a", Object::Integer(2)),
            Triple::new(&id, "test:b", Object::Integer(3)),
        ]);
    }
    let tx = assert_raw_triples(&mut conn, &facts, "test").unwrap();
    conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
    (dir, path, tx)
}

fn open(path: &std::path::Path) -> DbExecutor {
    foundation_core::eavto::test_helpers::open_isolated_fixture_executor(path).unwrap()
}

async fn run<R: Runtime>(app: &tauri::AppHandle<R>, executor: &DbExecutor) -> Result<usize, String> {
    tokio::time::timeout(Duration::from_secs(60),
        run_startup_recovery_with_retry(app, executor, None)
    ).await.expect("recovery must terminate")
}

fn progress(conn: &Connection) -> Progress {
    serde_json::from_str(&read_recovery_cursor(conn).unwrap().unwrap()).unwrap()
}

#[tokio::test]
async fn overflow_reconciles_committed_fanout_and_keeps_parent_verified() {
    for occupied in [2047, 2048] {
        let (_dir, path, tx) = fixture(1, &[("test:x", SUM), ("test:y", SUM), ("test:z", SUM)]);
        let db = open(&path);
        let app = tauri::test::mock_app();
        // Stop consumption until admission is observed at the real boundary.
        let (sender, receiver) = mpsc::channel(FORMULA_WORKER_CHANNEL_CAPACITY);
        app.manage(FormulaWorker::new(sender));
        let worker = app.state::<FormulaWorker>();
        for i in 0..occupied {
            worker.enqueue(NewFormulaRecalcJob {
                id: i.to_string(), property_iri: format!("test:other{i}"),
                property_label: None, class_iri: CLASS.into(), class_label: None,
                instance_iri: Some(OWNER.into()), startup_total_work: None, startup_batch_id: None,
            }, vec![], vec![]).unwrap();
        }
        enqueue_recalcs_for_committed_write(
            app.handle(), &db,
            HashMap::from([(OWNER.into(), vec!["test:a".into(), "test:b".into()])]),
            tx - 1, tx,
        ).await.unwrap();
        assert_eq!(worker.lock_scheduled_jobs().len(), 2048);
        assert_eq!(receiver.len(), 1024);
        assert_eq!(worker.pending_commands.lock().unwrap().len(), 1024);
        assert!(worker.recovery_requested.load(Ordering::Acquire));
        drop(receiver);
        // Lose the complete in-memory queue, then restart from durable facts.
        let fresh = tauri::test::mock_app();
        fresh.manage(FormulaWorker::spawn(fresh.handle().clone(), db.clone()));
        let (a, b) = tokio::join!(run(fresh.handle(), &db), run(fresh.handle(), &db));
        assert_eq!(a.unwrap() + b.unwrap(), 3);
        let conn = Connection::open(&path).unwrap();
        for p in ["test:x", "test:y", "test:z"] {
            assert_eq!(current_integer(&conn, OWNER, p), Some(5));
            assert_eq!(field_state(&conn, OWNER, p).unwrap(), "current");
        }
        eprintln!("occupied={occupied} recovered=3 concurrent_duplicate=0");
    }
}

#[tokio::test]
async fn every_waiting_first_page_still_visits_eligible_tail() {
    let (_dir, path, _) = fixture(130, &[("test:x", SUM)]);
    let mut conn = Connection::open(&path).unwrap();
    let missing = (0..128).map(|i|
        Triple::new(format!("test:i{i:04}"), "test:b", Object::Integer(3))
    ).collect::<Vec<_>>();
    crate::owl::retract_raw_triples(&mut conn, &missing, "test").unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    let first = test_jobs(&conn).unwrap();
    enqueue_startup_page(app.handle(), first[..128].to_vec(), "waiting").await.unwrap();
    assert_eq!(test_jobs(&conn).unwrap().len(), 2);
    assert_eq!(run(app.handle(), &db).await.unwrap(), 2);
    assert_eq!(progress(&conn).examined, 130);
    assert_eq!(field_state(&conn, OWNER, "test:x").unwrap(), "awaiting_input");
    for i in 128..130 {
        assert_eq!(current_integer(&conn, &format!("test:i{i:04}"), "test:x"), Some(5));
    }
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    assert_raw_triples(&mut conn, &missing[..1], "test").unwrap();
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert_eq!(field_state(&conn, OWNER, "test:x").unwrap(), "current");
}

#[tokio::test]
async fn interrupted_page_resumes_once_and_rechecks_prefix() {
    let (_dir, path, tx) = fixture(130, &[("test:x", SUM)]);
    let mut conn = Connection::open(&path).unwrap();
    let started = std::time::Instant::now();
    {
        let db = open(&path);
        let app = tauri::test::mock_app();
        app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
        let prop = startup_calculated_properties(&conn).unwrap().remove(0);
        let mut state = Progress {
            snapshot: tx, domain: CLASS.into(), property: "test:x".into(), ..Progress::default()
        };
        let first = page(&conn, &prop, &state, false).unwrap();
        assert_eq!(reconcile_page(app.handle(), &db, &prop, "first", &first).await.unwrap(), (128, 0));
        state.after = first.next;
        state.committed = 128;
        state.examined = 128;
        state.save(&db).await.unwrap();
        let second = page(&conn, &prop, &state, false).unwrap();
        enqueue_startup_page(app.handle(), second.jobs[..1].to_vec(), "partial").await.unwrap();
        assert_eq!(test_jobs(&conn).unwrap().len(), 1);
    }
    let saved = progress(&conn);
    assert_eq!(saved.after, Some((tx, "test:i0127".into())));
    assert_eq!(saved.committed, 128);
    let stamp = latest_current_tx(&conn, "test:i0128", "test:x");
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    assert_eq!(run(app.handle(), &db).await.unwrap(), 130);
    assert_eq!(latest_current_tx(&conn, "test:i0128", "test:x"), stamp);
    assert!(test_jobs(&conn).unwrap().is_empty());
    assert!(progress(&conn).finished);
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    // A committed source change in an already visited prefix must survive a restart.
    saved.save(&db).await.unwrap();
    assert_raw_triples(&mut conn, &[Triple::new(OWNER, "test:a", Object::Integer(4))], "test").unwrap();
    run(app.handle(), &db).await.unwrap();
    assert_eq!(current_integer(&conn, OWNER, "test:x"), Some(7));
    eprintln!("keys=130 committed_at_interrupt=129 durable_cursor=128 duration_ms={}", started.elapsed().as_millis());
}

#[tokio::test]
async fn semantic_failure_does_not_hide_healthy_keys_or_report_success() {
    let (_dir, path, _) = fixture(1, &[("test:bad", "{{test:a}} + ("), ("test:ok", SUM)]);
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    let mut conn = Connection::open(&path).unwrap();
    assert!(run(app.handle(), &db).await.unwrap_err().contains("1 unresolved"));
    assert_eq!(field_state(&conn, OWNER, "test:bad").unwrap(), "failed");
    assert_eq!(progress(&conn).failed, 1);
    assert_eq!(current_integer(&conn, OWNER, "test:ok"), Some(5));
    let marker = formula_materialization_iri(OWNER, "test:bad");
    let stamp = latest_current_tx(&conn, &marker, "foundation:sourceSnapshotTx");
    assert!(run(app.handle(), &db).await.is_err());
    assert_eq!(latest_current_tx(&conn, &marker, "foundation:sourceSnapshotTx"), stamp);
    assert_raw_triples(&mut conn, &[literal_fact("test:bad", "foundation:formula", SUM)], "test").unwrap();
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert_eq!(field_state(&conn, OWNER, "test:bad").unwrap(), "current");
}

#[tokio::test]
async fn committed_source_after_writer_error_repairs_legacy_and_preserves_real_zero() {
    let (_dir, path, _) = fixture(1, &[("test:x", SUM), ("test:zero", "{{test:a}} - {{test:a}}")]);
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    db.write(|conn| {
        assert_raw_triples(conn, &[Triple::new(OWNER, "test:x", Object::Integer(0))], "test")?;
        Err("after commit".into())
    }).await.unwrap_err();
    let conn = Connection::open(&path).unwrap();
    assert_eq!(field_state(&conn, OWNER, "test:x").unwrap(), "pending");
    assert_eq!(run(app.handle(), &db).await.unwrap(), 2);
    assert_eq!(current_integer(&conn, OWNER, "test:x"), Some(5));
    assert_eq!(current_integer(&conn, OWNER, "test:zero"), Some(0));
    assert_eq!(field_state(&conn, OWNER, "test:zero").unwrap(), "current");
    db.write(|conn| {
        assert_raw_triples(conn, &[Triple::new(OWNER, "test:b", Object::Integer(-2))], "test")?;
        Err("after commit".into())
    }).await.unwrap_err();
    assert_eq!(field_state(&conn, OWNER, "test:x").unwrap(), "pending");
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert_eq!(current_integer(&conn, OWNER, "test:x"), Some(0));
    assert_eq!(field_state(&conn, OWNER, "test:x").unwrap(), "current");
}

#[tokio::test]
async fn absorbed_owner_cannot_return_on_retry_or_replay() {
    for expression in [SUM, "{{test:missing}}"] {
        let (_dir, path, _) = fixture(2, &[("test:calc", expression)]);
        let db = open(&path);
        let app = tauri::test::mock_app();
        app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
        let queued = create_instance_recalc_jobs(&db, OWNER, "rdf:type").await.unwrap().remove(0);
        // Simulate only the observable merge boundary. The owner leaves the
        // domain and the survivor changes after evaluation, before the writer.
        let first = AtomicBool::new(true);
        let result = materialize_scalar(&db, OWNER, "test:calc", false, &|| {
            if first.swap(false, Ordering::AcqRel) {
                let mut conn = Connection::open(&path).unwrap();
                crate::owl::with_transaction(&mut conn, |conn| {
                    crate::owl::retract_raw_triples(conn, &[
                        Triple::new(OWNER, "rdf:type", Object::Iri(CLASS.into()))
                    ], "test").map_err(|e| e.to_string())?;
                    assert_raw_triples(conn, &[
                        Triple::new("test:i0001", "test:a", Object::Integer(9)),
                    ], "test")?;
                    Ok(())
                }).unwrap();
            }
            Ok(())
        }).await;
        assert!(matches!(result, Err(MaterializationTerminal::Cancelled(_))), "{result:?}");
        assert!(matches!(
            process_job(app.handle(), &db, &queued, 0, &[], &[], false).await,
            Err(MaterializationTerminal::Cancelled(_))
        ));
        assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
        assert_eq!(run(app.handle(), &open(&path)).await.unwrap(), 0);
        let conn = Connection::open(&path).unwrap();
        assert!(literal(&conn, OWNER, "test:calc").unwrap().is_none());
        assert!(crate::owl::query_by_predicate_object(
            &conn, "foundation:materializationSubject", OWNER
        ).unwrap().triples.is_empty());
        let survivor = field_state(&conn, "test:i0001", "test:calc").unwrap();
        if expression == SUM {
            assert_eq!(survivor, "current");
            assert_eq!(current_integer(&conn, "test:i0001", "test:calc"), Some(12));
        } else {
            assert_eq!(survivor, "awaiting_input");
        }
    }
}

#[tokio::test]
async fn saturated_dependents_recover_automatically_without_failing_the_parent() {
    let (_dir, path, _) = fixture(1, &[
        ("test:x", SUM),
        ("test:y", "{{test:x}} * 2"),
        ("test:z", "{{test:x}} * 3"),
    ]);
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    let worker = app.state::<FormulaWorker>();
    let reservations = worker.sender.reserve_many(FORMULA_WORKER_CHANNEL_CAPACITY).await.unwrap();
    let parent = create_instance_recalc_jobs(&db, OWNER, "test:a").await.unwrap().remove(0);
    for i in 0..FORMULA_WORKER_PENDING_CAPACITY {
        worker.enqueue(NewFormulaRecalcJob {
            instance_iri: Some(format!("test:cancelled{i}")),
            property_iri: "test:obsolete".into(),
            ..parent.clone()
        }, vec![], vec![]).unwrap();
    }
    let key = ("test:x".to_owned(), Some(OWNER.to_owned()), 0);
    worker.register_job(key.clone());
    let result = process_job(app.handle(), &db, &parent, 0, &[], &[], false).await;
    worker.finish_job(&key, result.as_ref().err());
    result.unwrap();
    assert!(worker.recovery_requested.load(Ordering::Acquire));
    assert_eq!(worker.formula_error(OWNER, "test:x"), None);
    let conn = Connection::open(&path).unwrap();
    assert_eq!(current_integer(&conn, OWNER, "test:x"), Some(5));
    let parent_stamp = latest_current_tx(&conn, &formula_materialization_iri(OWNER, "test:x"),
        "foundation:sourceSnapshotTx");
    worker.cancel_property("test:obsolete");
    drop(reservations);
    worker.enqueue(parent, vec![], vec![]).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if read_recovery_cursor(&conn).unwrap().is_some() && progress(&conn).finished {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    assert_eq!(progress(&conn).committed, 2);
    assert_eq!(current_integer(&conn, OWNER, "test:y"), Some(10));
    assert_eq!(current_integer(&conn, OWNER, "test:z"), Some(15));
    assert_eq!(parent_stamp, latest_current_tx(&conn, &formula_materialization_iri(OWNER, "test:x"),
        "foundation:sourceSnapshotTx"));
}

#[tokio::test]
async fn count_checkpoint_cannot_restore_a_retracted_owner() {
    let (_dir, path, _) = fixture(1, &[]);
    let mut conn = Connection::open(&path).unwrap();
    let prop = "test:total";
    let tx = assert_raw_triples(&mut conn, &[
        Triple::new(prop, "rdfs:domain", Object::Iri(CLASS.into())),
        Triple::new("test:link", "rdfs:domain", Object::Iri("test:Item".into())),
        literal_fact(prop, "foundation:aggregation", "COUNT({{test:link}})"),
    ], "test").unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert_eq!(observed_state(&conn, OWNER, prop).unwrap(), "current");
    assert_eq!(current_integer(&conn, OWNER, prop), Some(0));
    assert_raw_triples(&mut conn, &[Triple::new(OWNER, prop, Object::Integer(42))], "test").unwrap();
    assert_eq!(observed_state(&conn, OWNER, prop).unwrap(), "pending");
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert_eq!(current_integer(&conn, OWNER, prop), Some(0));
    assert_raw_triples(&mut conn, &[
        Triple::new("test:item", "rdf:type", Object::Iri("test:Item".into())),
        Triple::new("test:item", "test:link", Object::Iri(OWNER.into())),
    ], "test").unwrap();
    assert_eq!(observed_state(&conn, OWNER, prop).unwrap(), "pending");
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert_eq!(current_integer(&conn, OWNER, prop), Some(1));
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    let watermark = calculated_checkpoint_iri(OWNER, prop);
    crate::owl::retract_raw_triples(&mut conn, &[
        Triple::new(OWNER, "rdf:type", Object::Iri(CLASS.into()))
    ], "test").unwrap();
    assert!(persist_count_checkpoint(&db, OWNER, prop, &watermark, 12, tx).await.is_err());
    assert!(matches!(
        update_incremental_count(&db, OWNER, prop, "test:link", &[], true).await,
        Err(MaterializationTerminal::Cancelled(_))
    ));
    assert_eq!(current_integer(&conn, OWNER, prop), Some(1));
    assert_eq!(observed_state(&conn, OWNER, prop).unwrap(), "pending");
}

#[tokio::test]
async fn downstream_cannot_certify_legacy_or_failed_input() {
    let (_dir, path, _) = fixture(1, &[("test:derived", "{{test:z}} * 2"), ("test:z", SUM)]);
    let mut conn = Connection::open(&path).unwrap();
    assert_raw_triples(&mut conn, &[Triple::new(OWNER, "test:z", Object::Integer(0))], "test").unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    assert!(materialize_scalar(&db, OWNER, "test:derived", false, &|| Ok(())).await.is_err());
    assert_eq!(field_state(&conn, OWNER, "test:derived").unwrap(), "failed");
    assert_eq!(run(app.handle(), &db).await.unwrap(), 2);
    assert_eq!(current_integer(&conn, OWNER, "test:derived"), Some(10));
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    assert_raw_triples(&mut conn, &[literal_fact("test:z", "foundation:formula", "{{test:z}}")], "test").unwrap();
    assert_eq!(field_state(&conn, OWNER, "test:derived").unwrap(), "pending");
    assert!(run(app.handle(), &db).await.is_err());
    for property in ["test:z", "test:derived"] {
        assert_eq!(field_state(&conn, OWNER, property).unwrap(), "failed");
    }
}

#[tokio::test]
async fn writer_error_delivers_committed_source_to_worker_even_without_a_scan() {
    let (_dir, path, _) = fixture(1, &[("test:x", SUM), ("test:y", "{{test:b}} * 4")]);
    let conn = Connection::open(&path).unwrap();
    let (sender, mut writes) = mpsc::unbounded_channel();
    let db = DbExecutor::new_with_notify(Connection::open(&path).unwrap(), path, Some(sender));
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    db.write(|conn| {
        assert_raw_triples(conn, &[Triple::new(OWNER, "test:b", Object::Integer(7))], "test")?;
        Err("after commit".into())
    }).await.unwrap_err();
    let (subjects, _, triples) = tokio::time::timeout(Duration::from_secs(5), writes.recv())
        .await.unwrap().unwrap();
    let tx = triples.iter().find(|t| t.subject == OWNER && t.predicate == "test:b").unwrap().tx;
    enqueue_recalcs_for_committed_write(app.handle(), &db, subjects, tx - 1, tx).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while current_integer(&conn, OWNER, "test:x") != Some(9)
            || current_integer(&conn, OWNER, "test:y") != Some(28)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("both dependents must converge through committed-write scheduling");
    assert_eq!(current_integer(&conn, OWNER, "test:b"), Some(7));
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
}

#[path = "recovery_query_tests.rs"]
mod query_inputs;

// @ac foundation:AcceptanceCriterion_1798737287401
async fn assert_count_progress(links: usize, hierarchy_change: bool) {
    let (_dir, path, _) = fixture(1, &[]);
    let mut conn = Connection::open(&path).unwrap();
    let prop = "test:total";
    assert_raw_triples(
        &mut conn,
        &[
            Triple::new(prop, "rdfs:domain", Object::Iri(CLASS.into())),
            Triple::new("test:link", "rdfs:domain", Object::Iri("test:Item".into())),
            literal_fact(prop, "foundation:aggregation", "COUNT({{test:link}})"),
        ],
        "test",
    )
    .unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert_eq!(current_integer(&conn, OWNER, prop), Some(0));

    // Each link must have its own transaction to cross the replay page boundary.
    for i in 0..links {
        let item = format!("test:item-{i}");
        assert_raw_triples(
            &mut conn,
            &[
                Triple::new(&item, "rdf:type", Object::Iri("test:Item".into())),
                Triple::new(&item, "test:link", Object::Iri(OWNER.into())),
            ],
            "test",
        )
        .unwrap();
    }
    if hierarchy_change {
        assert_raw_triples(
            &mut conn,
            &[Triple::new(
                "test:Other",
                "rdfs:subClassOf",
                Object::Iri("test:Unrelated".into()),
            )],
            "test",
        )
        .unwrap();
    }
    let through = crate::owl::current_snapshot_tx(&conn).unwrap();
    assert_eq!(observed_state(&conn, OWNER, prop).unwrap(), "pending");
    assert_eq!(run(app.handle(), &db).await.unwrap(), 1);
    assert!(progress(&conn).finished);
    assert_eq!(current_integer(&conn, OWNER, prop), Some(links as i64));
    assert_eq!(observed_state(&conn, OWNER, prop).unwrap(), "current");

    let checkpoint = calculated_checkpoint_iri(OWNER, prop);
    let cursor = "foundation:processedThroughTx";
    assert!(current_integer(&conn, &checkpoint, cursor).unwrap() >= through);
    let stamp = latest_current_tx(&conn, &checkpoint, cursor).unwrap();
    let output = latest_current_tx(&conn, OWNER, prop).unwrap();
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    assert_eq!(latest_current_tx(&conn, &checkpoint, cursor), Some(stamp));
    assert_eq!(latest_current_tx(&conn, OWNER, prop), Some(output));
}

#[tokio::test]
async fn count_at_page_limit_survives_later_hierarchy_change() {
    assert_count_progress(COUNT_REPLAY_MAX_TRANSACTIONS, true).await;
}

#[tokio::test]
async fn count_crosses_page_limit_without_a_hierarchy_change() {
    assert_count_progress(COUNT_REPLAY_MAX_TRANSACTIONS + 1, false).await;
}

#[tokio::test]
async fn count_recovers_when_a_later_hierarchy_change_invalidates_the_first_page() {
    assert_count_progress(COUNT_REPLAY_MAX_TRANSACTIONS + 1, true).await;
}

// @story foundation:UserStory_1798720457230
// @ac foundation:AcceptanceCriterion_1798720439209
// @ac foundation:AcceptanceCriterion_1798720439317
// @ac foundation:AcceptanceCriterion_1798720439401
#[tokio::test]
async fn display_reopens_without_work_and_preserves_the_last_committed_value() {
    let p = "test:calc";
    let (_dir, path, _) = fixture(2, &[(p, SUM)]);
    let db = open(&path);
    let mut conn = Connection::open(&path).unwrap();
    let read = |owner| {
        let conn = Connection::open(&path).unwrap();
        crate::owl::with_read_snapshot(&conn, |conn, _| {
            Ok((calculation_state(conn, owner, p), current_integer(conn, owner, p)))
        }).unwrap()
    };
    assert_eq!(read(OWNER), ("unknown".into(), None));
    for owner in [OWNER, "test:i0001"] {
        assert!(materialize_scalar(&db, owner, p, false, &|| Ok(())).await.unwrap());
    }
    let old = crate::owl::current_snapshot_tx(&conn).unwrap();
    assert_eq!(read(OWNER), ("current".into(), Some(5)));
    assert_raw_triples(&mut conn, &[Triple::new(OWNER, "test:a", Object::Integer(-3))], "test").unwrap();
    let before_read = crate::owl::current_snapshot_tx(&conn).unwrap();
    assert_eq!(read(OWNER), ("unknown".into(), Some(5)));
    assert_eq!(read("test:i0001"), ("current".into(), Some(5)));
    assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), before_read);
    assert!(materialize_scalar(&db, OWNER, p, false, &|| Ok(())).await.unwrap());
    assert_eq!(read(OWNER), ("current".into(), Some(0)));
    assert_eq!(display::at_snapshot(&conn, OWNER, p, old).unwrap(), "unknown");
    let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
    let deps = formula_dependency_keys(&conn, OWNER, p, None).unwrap().unwrap();
    record_failure(&db, OWNER, p, tx, deps).await.unwrap();
    assert_eq!(read(OWNER), ("failed".into(), Some(0)));
    assert_eq!(read("test:i0001"), ("current".into(), Some(5)));
}

#[tokio::test]
async fn display_distinguishes_queued_running_and_retry_for_exact_owner_only() {
    let (sender, _rx) = mpsc::channel(2);
    let worker = FormulaWorker::new(sender);
    let p = "test:calc";
    let job = NewFormulaRecalcJob {
        id: "test:job".into(), property_iri: p.into(), property_label: None,
        class_iri: CLASS.into(), class_label: None, instance_iri: Some(OWNER.into()),
        startup_total_work: None, startup_batch_id: None,
    };
    worker.enqueue(job, vec![], vec![]).unwrap();
    assert_eq!(worker.field_phase(OWNER, p), Some("pending"));
    let key = (p.to_owned(), Some(OWNER.to_owned()), 0);
    worker.register_job(key.clone());
    {
        let _active = worker.observe_job(OWNER, p, true);
        assert_eq!(worker.field_phase(OWNER, p), Some("running"));
        assert_eq!(worker.field_phase("test:other", p), None);
        assert_eq!(worker.field_phase(OWNER, "test:other"), None);
    }
    assert_eq!(worker.field_phase(OWNER, p), Some("pending"));
    worker.finish_job(&key, None);
    assert_eq!(worker.field_phase(OWNER, p), None);
    let activity = worker.observe_job(OWNER, "test:q", false);
    assert_eq!(worker.field_phase(OWNER, "test:q"), Some("pending"));
    activity.running();
    assert_eq!(worker.field_phase(OWNER, "test:q"), Some("running"));
    activity.failed();
    assert_eq!(worker.field_phase(OWNER, "test:q"), Some("failed"));
    drop(worker.observe_job(OWNER, "test:q", true));
    assert_eq!(worker.field_phase(OWNER, "test:q"), None);
}

#[test]
fn qa_26_overflow_comparison() {
    use tauri::Listener;
    use std::sync::Arc;
    use std::time::Instant;
    const P:&str="test:total"; const MON:&str="test:probe"; const M:&str="test:measure";
    let name=env!("CARGO_MANIFEST_DIR").split('/').rev().nth(1).unwrap();
    for n in [4,130] {
        for (mode,bursts,normal,passive) in [("passive",1,false,20),("event",1,true,0),("mixed",1,true,20),("repressured",3,false,20),("repeat_event",3,true,0)] {
            let wall=Instant::now();
            let (_dir,path,_)=fixture(n,&[]);
            let mut conn=Connection::open(&path).unwrap();
            let link=|s:&str,p:&str,o:&str|Triple::new(s,p,Object::Iri(o.into()));
            assert_raw_triples(&mut conn,&[
                link(P,"rdfs:domain",CLASS),link(P,"rdfs:range","xsd:integer"),
                link("test:link","rdfs:domain","test:Child"),
                literal_fact(P,"foundation:aggregation","COUNT({{test:link}})"),
                link("test:kid","rdf:type","test:Child"),link("test:kid","test:link",OWNER),
                link(M,"rdfs:domain","test:ProbeClass"),link(M,"rdfs:range","xsd:integer"),
                literal_fact(M,"foundation:formula",SUM),link(MON,"rdf:type","test:ProbeClass"),
                Triple::new(MON,"test:a",Object::Integer(2)),Triple::new(MON,"test:b",Object::Integer(3))
            ],"fixture").unwrap();
            let db=open(&path);
            let app=tauri::test::mock_app();
            let terminals=Arc::new(Mutex::new(Vec::<(String,u128,usize)>::new()));
            let completions=Arc::new(Mutex::new(Vec::<(String,u128)>::new()));
            let r=terminals.clone();let done=completions.clone();
            app.listen("formula-recalc-progress",move|ev|{
                let payload=ev.payload();
                if !payload.contains("startupBatchTerminal") && !payload.contains("qa-probe-"){return;}
                let v:serde_json::Value=serde_json::from_str(payload).unwrap();
                if v["startupBatchTerminal"]==true {
                    r.lock().unwrap().push((v["startupBatchId"].as_str().unwrap().into(),wall.elapsed().as_micros(),v["startupTotalWork"].as_u64().unwrap() as usize));
                } else if v["status"]=="completed" {
                    done.lock().unwrap().push((v["jobId"].as_str().unwrap().into(),wall.elapsed().as_micros()));
                }
            });
            app.manage(FormulaWorker::spawn(app.handle().clone(),db.clone()));
            let w=app.state::<FormulaWorker>();
            let gate=if bursts>1 {Some(tauri::async_runtime::block_on(w.recovery_gate.lock()))} else {None};
            let job=|id:String,prop:&str,owner:String|NewFormulaRecalcJob{
                id,property_iri:prop.to_owned(),property_label:None,class_iri:String::new(),class_label:None,
                instance_iri:Some(owner),startup_total_work:None,startup_batch_id:None
            };
            let count=||w.overflow_attempts.load(Ordering::Acquire);
            let flag=||w.recovery_requested.load(Ordering::Acquire);
            let check=||assert!(wall.elapsed()<Duration::from_secs(10),"timebox {name}/{mode}/{n} overflows={} flag={} jobs={} terms={:?}",count(),flag(),w.lock_scheduled_jobs().len(),terminals.lock().unwrap());
            let pause=||{check();std::thread::sleep(Duration::from_millis(2));};
            let read=||crate::commands::entity::qa_26_projection(&conn,&w,OWNER,P);
            let mut events=vec![];
            let mut start=0;
            let mut flags=0;
            for wave in 0..bursts {
                // Keep the input unchanged but remove the synthetic receipt after each
                // completed wave so all three waves exercise rejected passive reads.
                if mode == "repressured" && wave > 0 {
                    let marker = calculated_checkpoint_iri(OWNER, P);
                    let facts = crate::owl::query_by_entity_predicate(&conn, &marker, "foundation:processedThroughTx").unwrap().triples;
                    assert_eq!(facts.len(), 1);
                    let mut editing = Connection::open(&path).unwrap();
                    crate::owl::retract_raw_triples(&mut editing, &facts, "synthetic-proof-only").unwrap();
                }
                let permits=tauri::async_runtime::block_on(w.sender.reserve_many(FORMULA_WORKER_CHANNEL_CAPACITY)).unwrap();
                for i in 0..FORMULA_WORKER_PENDING_CAPACITY {
                    w.enqueue(job(format!("fill-{i}"),"test:filler",format!("test:dummy{i}")),vec![],vec![]).unwrap();
                }
                assert_eq!(w.sender.capacity(),0);
                assert_eq!(w.pending_commands.lock().unwrap().len(),1024);
                assert!(!flag());
                let tx=crate::owl::current_snapshot_tx(&conn).unwrap();
                let before=count();
                let stamp=Instant::now();
                if normal {assert!(w.enqueue(job("qa-normal".into(),P,OWNER.into()),vec![],vec![]).is_err());}
                let mut label=String::new();
                for _ in 0..passive {label=read();assert!(label=="unknown"||label=="pending"||(wave>0 && label=="current"),"{label}");}
                assert_eq!(w.field_phase(OWNER,P),None);
                assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(),tx);
                if flag(){ flags+=1; }
                println!("SAT_WAVE {name} {n} {mode} round={wave} rejects={} flag={} reads={passive} label={label} projection_us={} tx_added=0",count()-before,flag(),stamp.elapsed().as_micros());
                w.cancel_property("test:filler");
                start=wall.elapsed().as_micros();
                drop(permits);
                w.enqueue(job(format!("qa-probe-{wave}"),M,MON.into()),vec![],vec![]).unwrap();
                while completions.lock().unwrap().len()<=wave { pause(); }
                events.push(completions.lock().unwrap()[wave].1-start);
                assert_eq!(current_integer(&conn,MON,M),Some(5));
                if bursts>1 {
                    while !w.lock_scheduled_jobs().is_empty() || flag()
                        || (mode == "repressured" && display::at_snapshot(&conn, OWNER, P, crate::owl::current_snapshot_tx(&conn).unwrap()).unwrap() != "current") { pause(); }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            if bursts>1 {start=wall.elapsed().as_micros();}
            drop(gate);
            let mut midway=None;
            let mut stable=Instant::now();
            let mut prev=0;
            loop {
                pause();
                let len=terminals.lock().unwrap().len();
                if n==130 && midway.is_none() && len==0 && w.next_barrier_id.load(Ordering::Acquire)>1 {
                    let earlier=w.lock_scheduled_jobs().len();
                    let submitted=wall.elapsed().as_micros();
                    let result=w.enqueue(job("qa-probe-mid".into(),M,MON.into()),vec![],vec![]);
                    assert!(result.is_ok());
                    midway=Some((submitted,earlier));
                }
                if len!=prev {stable=Instant::now();prev=len;}
                if w.lock_scheduled_jobs().is_empty() && !flag() && (len>0 || flags==0) && w.recovery_gate.try_lock().is_ok() && stable.elapsed()>=Duration::from_millis(180) {break;}
            }
            if let Some((submitted,ahead))=midway {
                let observed=completions.lock().unwrap().iter().find(|(id,_)|id=="qa-probe-mid").map(|(_,us)|*us-submitted);
                println!("SAT_PRIORITY {name} {n} {mode} already_scheduled={ahead} during_recovery_us={observed:?}");
            }
            let t=terminals.lock().unwrap().clone();
            let ids=t.iter().map(|x|x.0.clone()).collect::<std::collections::HashSet<_>>();
            let stats=t.iter().map(|x|(x.1-start,x.2)).collect::<Vec<_>>();
            let jobs=w.next_barrier_id.load(Ordering::Acquire)-1;
            let probe=current_integer(&conn,OWNER,P);
            let last=read_recovery_cursor(&conn).unwrap().map(|_|{let c=progress(&conn);(c.examined,c.committed,c.failed,c.finished)});
            let before=crate::owl::current_snapshot_tx(&conn).unwrap();
            let mut again=String::new();
            for _ in 0..20 {again=read();}
            std::thread::sleep(Duration::from_millis(90));
            let added=crate::owl::current_snapshot_tx(&conn).unwrap()-before;
            println!("SAT_RESULT {name} {n} {mode} attempts={} flags={flags} scans={} terminals_us_jobs={stats:?} last_cursor={last:?} barrier_jobs={jobs} live_us={events:?} value={probe:?} reread={again} extra_tx={added} wall_ms={}",count(),ids.len(),wall.elapsed().as_millis());
            if !normal { assert_eq!(flags, 0); assert_eq!(ids.len(), 0); assert_eq!(probe, Some(1)); }
            if normal { assert!(flags > 0); assert!(!ids.is_empty()); }
            assert_eq!(t.len(),ids.len());
            assert_eq!(terminals.lock().unwrap().len(),t.len());
            assert_eq!(added,0);
            if flags>0 {
                assert_eq!(probe,Some(1));
                assert_eq!(again,"current");
                assert!(last.is_some_and(|(_,_,f,ok)|f==0 && ok));
            }
        }
    }
}

#[test]
fn passive_retry_once_without_followup_activity() {
    for n in [4, 130] {
        let (_dir, path, _) = fixture(n, &[]);
        let mut conn = Connection::open(&path).unwrap();
        let link = |s: &str, p: &str, o: &str| Triple::new(s,p,Object::Iri(o.into()));
        assert_raw_triples(&mut conn, &[
            link("test:total","rdfs:domain",CLASS),
            link("test:total","rdfs:range","xsd:integer"),
            link("test:link","rdfs:domain","test:Child"),
            literal_fact("test:total","foundation:aggregation","COUNT({{test:link}})"),
            link("test:kid","rdf:type","test:Child"),
            link("test:kid","test:link",OWNER),
        ], "fixture").unwrap();
        let db = open(&path);
        let app = tauri::test::mock_app();
        app.manage(FormulaWorker::spawn(app.handle().clone(), db));
        let w = app.state::<FormulaWorker>();
        let permits = tauri::async_runtime::block_on(w.sender.reserve_many(FORMULA_WORKER_CHANNEL_CAPACITY)).unwrap();
        for i in 0..FORMULA_WORKER_PENDING_CAPACITY {
            w.enqueue(NewFormulaRecalcJob { id: format!("fill-{i}"), property_iri: "test:filler".into(), property_label: None, class_iri: String::new(), class_label: None, instance_iri: Some(format!("test:dummy{i}")), startup_total_work: None, startup_batch_id: None }, vec![], vec![]).unwrap();
        }
        let snapshot = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert_eq!(crate::commands::entity::qa_26_projection(&conn,&w,OWNER,"test:total"),"unknown");
        assert_eq!(w.field_phase(OWNER,"test:total"),None);
        assert!(!w.recovery_requested.load(Ordering::Acquire));
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(),snapshot);
        w.cancel_property("test:filler");
        drop(permits);
        let start=std::time::Instant::now();
        while current_integer(&conn, OWNER, "test:total") != Some(1) {
            assert!(start.elapsed() < Duration::from_secs(10), "single passive retry did not complete for {n}");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(w.next_barrier_id.load(Ordering::Acquire),1);
        assert!(!w.recovery_requested.load(Ordering::Acquire));
        println!("PASSIVE_ONCE owners={n} elapsed_ms={}",start.elapsed().as_millis());
    }
}

#[test]
fn passive_retry_obeys_suspension_before_capacity_returns() {
    let (_dir, path, _) = fixture(4, &[]);
    let mut conn = Connection::open(&path).unwrap();
    let link = |s: &str, p: &str, o: &str| Triple::new(s,p,Object::Iri(o.into()));
    assert_raw_triples(&mut conn, &[
        link("test:total","rdfs:domain",CLASS), link("test:total","rdfs:range","xsd:integer"),
        link("test:link","rdfs:domain","test:Child"), literal_fact("test:total","foundation:aggregation","COUNT({{test:link}})"),
        link("test:kid","rdf:type","test:Child"), link("test:kid","test:link",OWNER),
    ], "fixture").unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db));
    let w = app.state::<FormulaWorker>();
    let permits = tauri::async_runtime::block_on(w.sender.reserve_many(FORMULA_WORKER_CHANNEL_CAPACITY)).unwrap();
    for i in 0..FORMULA_WORKER_PENDING_CAPACITY {
        w.enqueue(NewFormulaRecalcJob { id: format!("fill-{i}"), property_iri: "test:filler".into(), property_label: None, class_iri: String::new(), class_label: None, instance_iri: Some(format!("test:dummy{i}")), startup_total_work: None, startup_batch_id: None }, vec![], vec![]).unwrap();
    }
    assert_eq!(crate::commands::entity::qa_26_projection(&conn,&w,OWNER,"test:total"),"unknown");
    assert_eq!(w.visible_retries.lock().unwrap().len(), 1);
    w.formula_errors.lock().unwrap().insert((OWNER.into(), "test:total".into()), "suspended".into());
    w.cancel_property("test:filler");
    drop(permits);
    let start=std::time::Instant::now();
    while !w.visible_retries.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(current_integer(&conn,OWNER,"test:total"),None);
    assert_eq!(w.field_phase(OWNER,"test:total"),Some("failed"));
    assert!(!w.recovery_requested.load(Ordering::Acquire));
    assert_eq!(w.next_barrier_id.load(Ordering::Acquire),1);
}

#[test]
fn passive_retry_is_discarded_when_receiver_closes() {
    let (_dir, path, _) = fixture(1, &[]);
    let mut conn = Connection::open(&path).unwrap();
    let link = |s: &str, p: &str, o: &str| Triple::new(s,p,Object::Iri(o.into()));
    assert_raw_triples(&mut conn, &[
        link("test:total","rdfs:domain",CLASS), link("test:total","rdfs:range","xsd:integer"),
        link("test:link","rdfs:domain","test:Child"), literal_fact("test:total","foundation:aggregation","COUNT({{test:link}})"),
        link("test:kid","rdf:type","test:Child"), link("test:kid","test:link",OWNER),
    ], "fixture").unwrap();
    let (sender, receiver) = mpsc::channel(FORMULA_WORKER_CHANNEL_CAPACITY);
    let w = FormulaWorker::new(sender);
    for i in 0..(FORMULA_WORKER_CHANNEL_CAPACITY+FORMULA_WORKER_PENDING_CAPACITY) {
        w.enqueue(NewFormulaRecalcJob { id: format!("fill-{i}"), property_iri: "test:filler".into(), property_label: None, class_iri: String::new(), class_label: None, instance_iri: Some(format!("test:dummy{i}")), startup_total_work: None, startup_batch_id: None }, vec![], vec![]).unwrap();
    }
    assert_eq!(crate::commands::entity::qa_26_projection(&conn,&w,OWNER,"test:total"),"unknown");
    assert_eq!(w.visible_retries.lock().unwrap().len(),1);
    drop(receiver);
    assert_eq!(w.field_phase(OWNER,"test:total"),None);
    assert!(w.visible_retries.lock().unwrap().is_empty());
    assert!(w.pending_commands.lock().unwrap().is_empty());
    assert!(!w.recovery_requested.load(Ordering::Acquire));
    assert_eq!(crate::commands::entity::qa_26_projection(&conn,&w,OWNER,"test:total"),"unknown");
    assert!(w.visible_retries.lock().unwrap().is_empty());
}
