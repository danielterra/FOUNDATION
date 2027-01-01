// @bug foundation:Bug_1798653908629
// @ac foundation:AcceptanceCriterion_1798653908981
use super::*;
use crate::commands::query_worker::evaluate_test_owner;

pub(super) fn link(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(s, p, Object::Iri(o.into()))
}

fn query_fixture(count: usize) -> (tempfile::TempDir, PathBuf) {
    let (_dir, path, _) = fixture(0, &[]);
    let mut conn = Connection::open(&path).unwrap();
    let mut f = vec![
        link(OWNER, "rdf:type", CLASS),
        link("test:matches", "rdfs:domain", CLASS),
        link("test:matches", "rdfs:range", "test:Entry"),
        literal_fact(
            "test:matches",
            "foundation:queryConfig",
            r#"{"targetClass":"test:Entry","filters":[{"propertyIri":"test:eligible","operator":"eq","value":"test:Yes"}]}"#,
        ),
        link("test:amount", "rdfs:domain", "test:Entry"),
        link("test:amount", "rdfs:range", "xsd:integer"),
        link("test:total", "rdfs:domain", CLASS),
        link("test:total", "rdfs:range", "xsd:integer"),
        literal_fact(
            "test:total",
            "foundation:aggregation",
            "SOMA({{test:matches}}.test:amount)",
        ),
        link("test:net", "rdfs:domain", CLASS),
        link("test:net", "rdfs:range", "xsd:integer"),
        literal_fact(
            "test:net",
            "foundation:formula",
            "{{test:total}} - {{test:offset}}",
        ),
        Triple::new(OWNER, "test:offset", Object::Integer(100)),
    ];
    for (i, am) in [50, 100, 150, 200, 25, 125, 250, 333]
        .into_iter()
        .enumerate()
    {
        let id = format!("test:t{i}");
        f.extend([
            link(&id, "rdf:type", "test:Entry"),
            link(
                &id,
                "test:eligible",
                if i < count { "test:Yes" } else { "test:No" },
            ),
            Triple::new(&id, "test:amount", Object::Integer(am)),
        ]);
    }
    assert_raw_triples(&mut conn, &f, "isolated").unwrap();
    let def = literal(&conn, "test:matches", "foundation:queryConfig")
        .unwrap()
        .unwrap();
    let q = crate::owl::query_property::parse_query_config(&def).unwrap();
    assert_eq!(
        crate::owl::query_property::evaluate_query(&conn, OWNER, &q)
            .unwrap()
            .len(),
        count
    );
    (_dir, path)
}

async fn wait_for_net(conn: &Connection) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while observed_state(conn, OWNER, "test:net").unwrap() != "current" {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("query confirmation must wake the chain without a second startup");
}

#[tokio::test]
async fn qa_v22_a_delayed_query_not_zero() {
    let (_dir, path) = query_fixture(7);
    let conn = Connection::open(&path).unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    let initial = run(app.handle(), &db).await;
    let member_count = get_all_iri_properties(&conn, OWNER, "test:matches")
        .unwrap()
        .len();
    let current = observed_state(&conn, OWNER, "test:total").unwrap();
    let raw = current_integer(&conn, OWNER, "test:total");
    let net = current_integer(&conn, OWNER, "test:net");
    assert_eq!(member_count, 0);
    assert_eq!(initial.unwrap(), 0);
    assert_eq!(current, "pending");
    assert_eq!((raw, net), (None, None));
    assert_eq!(observed_state(&conn, OWNER, "test:net").unwrap(), "pending");
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    wait_for_net(&conn).await;
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(900));
    assert_eq!(current_integer(&conn, OWNER, "test:net"), Some(800));
    // @ac foundation:AcceptanceCriterion_1798720439401
    // The consumer's own receipt cannot invalidate the verified sum.
    assert_eq!(crate::commands::formula_worker::calculation_state(&conn, OWNER, "test:total"), "current");
    assert_eq!(
        observed_state(&conn, OWNER, "test:total").unwrap(),
        "current"
    );
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
}

#[tokio::test]
async fn qa_v22_b_confirmed_query_control() {
    for (count, total) in [(7, 900i64), (0, 0i64)] {
        let (_dir, path) = query_fixture(count);
        let conn = Connection::open(&path).unwrap();
        let db = open(&path);
        let app = tauri::test::mock_app();
        evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
        let members = get_all_iri_properties(&conn, OWNER, "test:matches").unwrap();
        assert_eq!(members.len(), count);
        if count == 0 {
            assert_eq!(
                literal(
                    &conn,
                    &formula_materialization_iri(OWNER, "test:matches"),
                    "foundation:materializationState"
                )
                .unwrap()
                .as_deref(),
                Some("query_empty")
            );
        }
        app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
        let _ = run(app.handle(), &db).await.unwrap();
        let result = current_integer(&conn, OWNER, "test:total");
        let net = current_integer(&conn, OWNER, "test:net");
        let st = observed_state(&conn, OWNER, "test:total").unwrap();

        assert_eq!(result, Some(total));
        assert_eq!(net, Some(total - 100));
        assert_eq!(st, "current");
        assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn qa_v22_c_inherited_domain() {
    let (_dir, path, _) = fixture(1, &[("test:x", SUM)]);
    let mut conn = Connection::open(&path).unwrap();
    assert_raw_triples(
        &mut conn,
        &[
            link(CLASS, "rdf:type", "owl:Class"),
            link("test:Sub", "rdf:type", "owl:Class"),
            link("test:Sub", "rdfs:subClassOf", CLASS),
            link("test:child", "rdf:type", "test:Sub"),
            Triple::new("test:child", "test:a", Object::Integer(2)),
            Triple::new("test:child", "test:b", Object::Integer(3)),
        ],
        "test",
    )
    .unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    let n = run(app.handle(), &db).await.unwrap();
    let parent = current_integer(&conn, OWNER, "test:x");
    let child = current_integer(&conn, "test:child", "test:x");

    assert_eq!(parent, Some(5));
    assert_eq!(child, Some(5), "inherited owner not recovered");
    assert_eq!(n, 2);
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    crate::owl::retract_raw_triples(
        &mut conn,
        &[link("test:Sub", "rdfs:subClassOf", CLASS)],
        "fixture_detach",
    )
    .unwrap();
    assert!(!owns_field(&conn, "test:child", "test:x").unwrap());
    assert_eq!(
        observed_state(&conn, "test:child", "test:x").unwrap(),
        "pending"
    );
}

#[tokio::test]
async fn qa_v22_e_preserve_last_value_until_direct_query_is_confirmed() {
    let (_dir, path) = query_fixture(7);
    let mut conn = Connection::open(&path).unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    run(app.handle(), &db).await.unwrap();
    let last = latest_current_tx(&conn, OWNER, "test:total").unwrap();
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(900));
    let previous = crate::owl::query_by_entity_predicate(&conn, OWNER, "test:matches")
        .unwrap()
        .triples;
    assert_eq!(previous.len(), 7);
    crate::owl::retract_raw_triples(&mut conn, &previous, "fixture_gap").unwrap();
    run(app.handle(), &db).await.unwrap();
    assert_eq!(latest_current_tx(&conn, OWNER, "test:total"), Some(last));
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(900));
    assert_eq!(current_integer(&conn, OWNER, "test:net"), Some(800));
    for prop in ["test:total", "test:net"] {
        assert_eq!(observed_state(&conn, OWNER, prop).unwrap(), "pending");
    }
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    run(app.handle(), &db).await.unwrap();
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(900));
    assert_eq!(current_integer(&conn, OWNER, "test:net"), Some(800));
    assert_eq!(
        observed_state(&conn, OWNER, "test:total").unwrap(),
        "current"
    );
}

#[tokio::test]
async fn qa_v22_f_first_empty_receipt_wakes_aggregate_once() {
    let (_dir, path) = query_fixture(0);
    let conn = Connection::open(&path).unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    let marker = formula_materialization_iri(OWNER, "test:matches");
    assert_eq!(
        literal(&conn, &marker, "foundation:materializationState")
            .unwrap()
            .as_deref(),
        Some("query_empty")
    );
    wait_for_net(&conn).await;
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(0));
    assert_eq!(current_integer(&conn, OWNER, "test:net"), Some(-100));
    let stamp = crate::owl::current_snapshot_tx(&conn).unwrap();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), stamp);
}

#[tokio::test]
async fn qa_v22_g_same_cardinality_supersedes_edges_without_publishing_stale_totals() {
    let (_dir, path) = query_fixture(7);
    let mut conn = Connection::open(&path).unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    run(app.handle(), &db).await.unwrap();
    let net_before = latest_current_tx(&conn, OWNER, "test:net");
    let total_before = latest_current_tx(&conn, OWNER, "test:total");
    assert_raw_triples(
        &mut conn,
        &[
            link("test:t0", "test:eligible", "test:No"),
            link("test:t7", "test:eligible", "test:Yes"),
        ],
        "fixture_edit",
    )
    .unwrap();
    assert_eq!(
        observed_state(&conn, OWNER, "test:total").unwrap(),
        "pending"
    );
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
    assert_eq!(latest_current_tx(&conn, OWNER, "test:total"), total_before);
    assert_eq!(latest_current_tx(&conn, OWNER, "test:net"), net_before);
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    wait_for_net(&conn).await;
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(1183));
    assert_eq!(current_integer(&conn, OWNER, "test:net"), Some(1083));
    assert_raw_triples(
        &mut conn,
        &[literal_fact(
            "test:matches",
            "foundation:queryConfig",
            r#"{"targetClass":"test:Entry","filters":[{"propertyIri":"test:eligible","operator":"eq","value":"test:Yes"},{"propertyIri":"test:amount","operator":"exists"}]}"#,
        )],
        "fixture_edit",
    )
    .unwrap();
    assert_eq!(
        observed_state(&conn, OWNER, "test:total").unwrap(),
        "pending"
    );
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    wait_for_net(&conn).await;
    let stamp = crate::owl::current_snapshot_tx(&conn).unwrap();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), stamp);
    assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
}

#[tokio::test]
async fn qa_v22_h_ambiguous_query_direction_cannot_replace_a_verified_value() {
    let (_dir, path) = query_fixture(7);
    let mut conn = Connection::open(&path).unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    run(app.handle(), &db).await.unwrap();
    let net_before = latest_current_tx(&conn, OWNER, "test:net");
    let total_before = latest_current_tx(&conn, OWNER, "test:total");
    assert_raw_triples(
        &mut conn,
        &[link("test:Sub", "rdfs:subClassOf", CLASS)],
        "fixture_edit",
    )
    .unwrap();
    for kinds in [
        vec!["test:Sub"],
        vec![CLASS, "test:Sub"],
        vec!["test:Sub", CLASS],
    ] {
        let facts: Vec<_> = kinds
            .into_iter()
            .map(|kind| link(OWNER, "rdf:type", kind))
            .collect();
        assert_raw_triples(&mut conn, &facts, "fixture_edit").unwrap();
        assert_eq!(run(app.handle(), &db).await.unwrap(), 0);
        assert_eq!(
            observed_state(&conn, OWNER, "test:total").unwrap(),
            "pending"
        );
        assert_eq!(latest_current_tx(&conn, OWNER, "test:total"), total_before);
        assert_eq!(latest_current_tx(&conn, OWNER, "test:net"), net_before);
        assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(900));
    }
}

#[tokio::test]
async fn qa_v22_i_query_filter_change_between_evaluation_and_write() {
    let (_dir, path) = query_fixture(7);
    let mut conn = Connection::open(&path).unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    let snapshot = crate::owl::current_snapshot_tx(&conn).unwrap();
    let deps = formula_dependency_keys(&conn, OWNER, "test:total", None)
        .unwrap()
        .unwrap();
    let value = evaluate_formula_for_instance(&conn, OWNER, "test:total").unwrap();
    assert_eq!(value.parse::<f64>().unwrap(), 900.0);
    assert_raw_triples(
        &mut conn,
        &[link("test:t0", "test:eligible", "test:No")],
        "fixture_race",
    )
    .unwrap();
    let result = crate::core_ontology::materialization::append_aggregate_if_fresh(
        &db,
        OWNER.into(),
        "test:total".into(),
        value,
        "xsd:integer".into(),
        snapshot,
        deps,
    )
    .await;
    assert!(
        result
            .as_ref()
            .is_err_and(|e| e.starts_with("calculated-property snapshot conflict")),
        "stale write accepted {result:?}, observed={:?}",
        observed_state(&conn, OWNER, "test:total")
    );
    assert_eq!(current_integer(&conn, OWNER, "test:total"), None);
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    run(app.handle(), &db).await.unwrap();
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(850));
    assert_eq!(current_integer(&conn, OWNER, "test:net"), Some(750));
}

#[tokio::test]
async fn qa_v22_j_removed_query_domain_does_not_prove_an_inverse_empty_set() {
    let (_dir, path) = query_fixture(7);
    let mut conn = Connection::open(&path).unwrap();
    crate::owl::retract_raw_triples(
        &mut conn,
        &[link("test:matches", "rdfs:domain", CLASS)],
        "fixture_domain",
    )
    .unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    run(app.handle(), &db).await.unwrap();
    assert_eq!(
        observed_state(&conn, OWNER, "test:total").unwrap(),
        "pending"
    );
    assert_eq!(current_integer(&conn, OWNER, "test:total"), None);
}

// The pending aggregate uses the same snapshot and writer as the backend worker.
#[tokio::test]
async fn qa_v22_scoped_query_confirmation_ignores_unrelated_writes() {
    for mutation in [
        vec![link("test:unrelated", "rdf:type", "test:Other")],
        vec![link("test:t7", "test:eligible", "test:Archived")],
        vec![Triple::new("test:t7", "test:amount", Object::Integer(120))],
    ] {
        let (_dir, path) = query_fixture(7);
        let mut conn = Connection::open(&path).unwrap();
        let db = open(&path);
        let app = tauri::test::mock_app();
        evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();

        let (snapshot, deps, total) = crate::owl::with_read_snapshot(&conn, |conn, tx| {
            Ok((tx,
                formula_dependency_keys(conn, OWNER, "test:total", None)?.unwrap(),
                evaluate_formula_for_instance(conn, OWNER, "test:total")?))
        }).unwrap();
        assert_raw_triples(&mut conn, &mutation, "fixture_race").unwrap();
        let result = crate::core_ontology::materialization::append_aggregate_if_fresh(
            &db, OWNER.into(), "test:total".into(), total, "xsd:integer".into(), snapshot, deps,
        ).await;
        assert!(result.is_ok(), "unrelated write rejected for {mutation:?}: {result:?}");
        assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(900));
    }
}

const CREDIT_QUERY: &str = r#"{"targetClass":"test:Entry","filters":[{"propertyIri":"test:creditor","operator":"eq","value":"{{self.iri}}"},{"propertyIri":"test:eligible","operator":"eq","value":"test:Yes"}]}"#;
const OTHER_OWNER: &str = "test:other_owner";

async fn scoped_credit_fixture() -> (tempfile::TempDir, PathBuf, crate::owl::DbExecutor) {
    let (dir, path) = query_fixture(0);
    let mut conn = Connection::open(&path).unwrap();
    assert_raw_triples(&mut conn, &[
        literal_fact("test:matches", "foundation:queryConfig", CREDIT_QUERY),
        link(OTHER_OWNER, "rdf:type", CLASS),
        link("test:t1", "test:creditor", OWNER),
        link("test:t1", "test:eligible", "test:Yes"),
        link("test:t2", "test:creditor", OWNER),
        Triple::new("test:t2", "test:amount", Object::Integer(100)),
        link("test:t3", "test:creditor", OTHER_OWNER),
        link("test:t3", "test:eligible", "test:Yes"),
    ], "fixture").unwrap();
    let db = open(&path);
    let app = tauri::test::mock_app();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    evaluate_test_owner(app.handle(), &db, OTHER_OWNER).await.unwrap();
    (dir, path, db)
}

fn read_candidate(conn: &Connection, owner: &str) -> (i64, SnapshotDependencies, String) {
    crate::owl::with_read_snapshot(conn, |conn, tx| {
        Ok((tx,
            formula_dependency_keys(conn, owner, "test:total", None)?.unwrap(),
            evaluate_formula_for_instance(conn, owner, "test:total")?))
    }).unwrap()
}

async fn append_candidate(
    db: &crate::owl::DbExecutor,
    owner: &str,
    (snapshot, deps, value): (i64, SnapshotDependencies, String),
) -> Result<i64, String> {
    crate::core_ontology::materialization::append_aggregate_if_fresh(
        db, owner.into(), "test:total".into(), value, "xsd:integer".into(), snapshot, deps,
    ).await
}

#[tokio::test]
async fn qa_v22_scoped_query_rejects_changes_and_recovers_in_backend() {
    for (scenario, changes, expected_a, expected_b) in [
        ("new entry", vec![
            link("test:new", "rdf:type", "test:Entry"),
            link("test:new", "test:creditor", OWNER),
            link("test:new", "test:eligible", "test:Yes"),
            Triple::new("test:new", "test:amount", Object::Integer(20)),
        ], 120, 200),
        ("target type retracted", Vec::new(), 0, 200),
        ("target type loss", vec![link("test:t1", "rdf:type", "test:Other")], 0, 200),
        ("status becomes excluded", vec![link("test:t1", "test:eligible", "test:No")], 0, 200),
        ("creditor changed", vec![link("test:t1", "test:creditor", OTHER_OWNER)], 0, 300),
        ("same total, different member", vec![
            link("test:t1", "test:eligible", "test:No"),
            link("test:t2", "test:eligible", "test:Yes"),
        ], 100, 200),
        ("definition changes", vec![literal_fact("test:matches", "foundation:queryConfig",
            &CREDIT_QUERY.replace("test:Yes", "test:No"))], 100, 0),
        ("member amount changes", vec![
            Triple::new("test:t1", "test:amount", Object::Integer(120)),
        ], 120, 200),
    ] {
        let (_dir, path, db) = scoped_credit_fixture().await;
        let mut conn = Connection::open(&path).unwrap();
        let a = read_candidate(&conn, OWNER);
        let b = read_candidate(&conn, OTHER_OWNER);
        assert_eq!(a.2, "100");
        assert_eq!(b.2, "200");
        if scenario == "target type retracted" {
            crate::owl::retract_raw_triples(&mut conn, &[
                link("test:t1", "rdf:type", "test:Entry"),
            ], "fixture_race").unwrap();
        } else {
            assert_raw_triples(&mut conn, &changes, "fixture_race").unwrap();
        }
        let second_application = open(&path);
        let (a_write, b_write) = tokio::join!(
            append_candidate(&db, OWNER, a),
            append_candidate(&second_application, OTHER_OWNER, b),
        );
        assert!(a_write.as_ref().is_err_and(|e| e.starts_with("calculated-property snapshot conflict")),
            "{scenario}: {a_write:?}");
        let both_owners_changed = matches!(scenario, "creditor changed" | "definition changes");
        assert_eq!(b_write.is_err(), both_owners_changed, "{scenario}: {b_write:?}");
        assert_eq!(current_integer(&conn, OWNER, "test:total"), None);
        let app = tauri::test::mock_app();
        evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
        evaluate_test_owner(app.handle(), &db, OTHER_OWNER).await.unwrap();
        app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
        run(app.handle(), &db).await.unwrap();
        assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(expected_a), "{scenario}");
        assert_eq!(current_integer(&conn, OTHER_OWNER, "test:total"), Some(expected_b), "{scenario}");
        if scenario == "same total, different member" {
            assert_eq!(get_all_iri_properties(&conn, OWNER, "test:matches").unwrap(), ["test:t2"]);
            assert_raw_triples(&mut conn, &[
                Triple::new("test:t2", "test:amount", Object::Integer(120)),
            ], "fixture_race").unwrap();
            run(app.handle(), &db).await.unwrap();
            assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(120));
        }
    }
}

#[tokio::test]
async fn qa_v22_scoped_query_cancels_owner_after_domain_or_hierarchy_change() {
    for hierarchy in [false, true] {
        let (_dir, path, db) = scoped_credit_fixture().await;
        let mut conn = Connection::open(&path).unwrap();
        let parent = link(CLASS, "rdfs:subClassOf", "test:Parent");
        if hierarchy {
            assert_raw_triples(&mut conn, &[
                link("test:total", "rdfs:domain", "test:Parent"),
                parent.clone(),
            ], "fixture").unwrap();
        }
        let stale = read_candidate(&conn, OWNER);
        if hierarchy {
            crate::owl::retract_raw_triples(&mut conn, &[parent], "fixture_race").unwrap();
        } else {
            assert_raw_triples(&mut conn, &[
                link("test:matches", "rdfs:domain", "test:Other"),
            ], "fixture_race").unwrap();
        }
        assert!(append_candidate(&db, OWNER, stale).await.is_err_and(|e| {
            e.starts_with("calculated-property snapshot conflict")
        }));
        let app = tauri::test::mock_app();
        evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
        app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
        run(app.handle(), &db).await.unwrap();
        assert_eq!(current_integer(&conn, OWNER, "test:total"), None);
    }
}

#[tokio::test]
async fn qa_v22_scoped_query_falls_back_for_limited_results() {
    let (_dir, path, db) = scoped_credit_fixture().await;
    let mut conn = Connection::open(&path).unwrap();
    let text = CREDIT_QUERY.replacen('{', "{\"limit\":1,", 1);
    assert_raw_triples(&mut conn, &[
        literal_fact("test:matches", "foundation:queryConfig", &text),
    ], "fixture").unwrap();
    let app = tauri::test::mock_app();
    evaluate_test_owner(app.handle(), &db, OWNER).await.unwrap();
    let stale = read_candidate(&conn, OWNER);
    assert_raw_triples(&mut conn, &[
        link("test:unrelated", "rdf:type", "test:Other"),
    ], "fixture_race").unwrap();
    assert!(append_candidate(&db, OWNER, stale).await.is_err_and(|e| {
        e.starts_with("calculated-property snapshot conflict")
    }));
    assert_eq!(current_integer(&conn, OWNER, "test:total"), None);
    app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
    run(app.handle(), &db).await.unwrap();
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(100));
    assert_eq!(observed_state(&conn, OWNER, "test:total").unwrap(), "current");
    assert_eq!(observed_state(&conn, OTHER_OWNER, "test:total").unwrap(), "current");
}

#[tokio::test]
async fn qa_v22_scoped_query_competing_confirmations_only_write_once() {
    let (_dir, path, first) = scoped_credit_fixture().await;
    let conn = Connection::open(&path).unwrap();
    let second = open(&path);
    let a = read_candidate(&conn, OWNER);
    let b = read_candidate(&conn, OWNER);
    assert_eq!(a.0, b.0);
    let (a, b) = tokio::join!(append_candidate(&first, OWNER, a), append_candidate(&second, OWNER, b));
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(a.err().or_else(|| b.err()).unwrap().starts_with("calculated-property snapshot conflict"));
    assert_eq!(current_integer(&conn, OWNER, "test:total"), Some(100));
}
