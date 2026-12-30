#[test]
fn explicit_ignored_is_terminal_without_reason_heuristic() {
    let (mut conn, source, raw) = setup();
    let result = datasync_mark_raw_error(
        &mut conn,
        &serde_json::json!({
            "data_source_iri":source,"raw_record_iri":raw,"outcome":"ignored","reason":"event_outside_contract"
        }),
    );
    assert!(result.success, "{result:?}");
    let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
    assert_eq!(
        detail.transform_status.as_deref(),
        Some(crate::core_ontology::data_sync::STATUS_SKIPPED)
    );
    assert_eq!(
        detail.transform_error.as_deref(),
        Some("event_outside_contract")
    );
    assert!(crate::core_ontology::data_sync::validate_retryable(&conn, raw).is_err());
}

use crate::core_ontology::data_sync as sync;
use serde_json::json;
const CATEGORY: &str = "unsupported:outside_contract";
fn classified(db: &mut Connection, raw: &str) -> i64 {
    crate::owl::replace_all_property_literals(
        db,
        raw,
        "foundation:transformError",
        &[CATEGORY],
        "fixture",
    )
    .unwrap();
    crate::owl::current_snapshot_tx(db).unwrap()
}

fn review(source: &str, raw: &str, snapshot: i64, preview: bool) -> Value {
    json!({"data_source_iri":source,"raw_record_iri":raw,"reason":CATEGORY,"outcome":"ignored",
        "reconcile":{"snapshot_tx":snapshot,"dry_run":preview}})
}

fn run(db: &mut Connection, arguments: Value) -> Value {
    let r = crate::ai::functions::execute_tool(
        db,
        &crate::ai::functions::ToolCall {
            name: "datasync_mark_raw_error".into(),
            arguments,
        },
        None,
        None,
    );
    assert!(r.success, "{r:?}");
    r.result.unwrap()
}

#[test]
fn retrofit_preserves_evidence_and_counts_and_is_repeatable() {
    let (mut db, source, raw) = setup();
    run(
        &mut db,
        json!({"data_source_iri":source,"raw_record_iri":raw,"reason":"waiting","outcome":"deferred"}),
    );
    let snapshot = classified(&mut db, raw);
    let before = sync::inspect_raw_record(&db, raw).unwrap();
    let listed = datasync_list_raw(
        &db,
        &json!({"data_source_iri":source,"transform_status":sync::STATUS_PENDING,"include_outcome":true,"snapshot_tx":snapshot}),
    );
    assert!(listed.success, "{listed:?}");
    let page = listed.result.unwrap();
    assert_eq!(page["items"][0]["transform_reason"], CATEGORY);
    assert!(page["items"][0].get("raw_payload").is_none());
    let preview = run(&mut db, review(source, raw, snapshot, true));
    assert_eq!(crate::owl::current_snapshot_tx(&db).unwrap(), snapshot);
    assert_eq!(preview, json!({"marked":false,"would_change":true}));
    assert_eq!(
        sync::inspect_raw_record(&db, raw).unwrap().transform_status,
        before.transform_status
    );
    assert!(
        crate::owl::get_literal_property(&db, raw, "foundation:rawNextRetryAt")
            .unwrap()
            .is_some()
    );
    let apply = review(source, raw, snapshot, false);
    assert_eq!(run(&mut db, apply.clone())["marked"], true);
    assert_eq!(
        run(&mut db, apply),
        json!({"marked":false,"would_change":false})
    );
    let after = sync::inspect_raw_record(&db, raw).unwrap();
    assert_eq!(
        after.transform_status.as_deref(),
        Some(sync::STATUS_SKIPPED)
    );
    assert_eq!(after.raw_payload, before.raw_payload);
    assert_eq!(after.transform_error, before.transform_error);
    assert_eq!(after.data_source_iri, before.data_source_iri);
    assert_eq!(after.retry_count, before.retry_count);
    assert_eq!(after.retry_count, None, "no workflow started in this fixture");
    assert!(
        crate::owl::get_literal_property(&db, raw, "foundation:rawNextRetryAt")
            .unwrap()
            .is_none()
    );
    assert!(sync::next_raw_retry_at(
        &db,
        source,
        chrono::Utc::now(),
        &std::collections::HashSet::new()
    )
    .unwrap()
    .is_none());
    assert!(requeue_raw_for_retry(&mut db, raw).is_err());
    assert!(retry_lane(&db, raw, true, Some(source)).is_err());
    let counts = sync::list_raw_records(&db, source, None, 20, None, None)
        .unwrap()
        .counts_by_status;
    assert_eq!(counts.get(sync::STATUS_SKIPPED), Some(&1));
    for status in [
        sync::STATUS_ERROR,
        sync::STATUS_PENDING,
        sync::STATUS_TRANSFORMED,
    ] {
        assert_eq!(counts.get(status).copied().unwrap_or(0), 0);
    }
}

#[test]
fn retrofit_rechecks_changes_between_preview_and_commit() {
    for kind in [
        "reason",
        "retry",
        "status",
        "transformed",
        "deadline",
        "aba",
    ] {
        let (mut db, source, raw) = setup();
        let tx = classified(&mut db, raw);
        assert_eq!(
            run(&mut db, review(source, raw, tx, true))["would_change"],
            true
        );
        match kind {
            "reason" | "aba" => {
                crate::owl::replace_all_property_literals(
                    &mut db,
                    raw,
                    "foundation:transformError",
                    &["unsupported:other"],
                    "fixture",
                )
                .unwrap();
                if kind == "aba" {
                    classified(&mut db, raw);
                }
            }
            "retry" => {
                sync::increment_retry_count(&mut db, raw).unwrap();
            }
            "status" | "transformed" => crate::owl::replace_all_property_iris(
                &mut db,
                raw,
                "foundation:hasStatus",
                &[if kind == "status" {
                    sync::STATUS_ERROR
                } else {
                    sync::STATUS_TRANSFORMED
                }],
                "fixture",
            )
            .unwrap(),
            _ => crate::owl::replace_all_property_literals(
                &mut db,
                raw,
                "foundation:rawNextRetryAt",
                &["2027-01-01T00:00:00Z"],
                "fixture",
            )
            .unwrap(),
        };
        let before = sync::inspect_raw_record(&db, raw).unwrap();
        assert_eq!(
            run(&mut db, review(source, raw, tx, false))["marked"],
            false,
            "{kind}"
        );
        let after = sync::inspect_raw_record(&db, raw).unwrap();
        assert_eq!(before.transform_status, after.transform_status);
        assert_eq!(before.transform_error, after.transform_error);
        assert_eq!(before.retry_count, after.retry_count);
    }
}

#[test]
fn review_cannot_reclassify_a_normal_pending_or_use_an_unverified_reason() {
    let (mut db, source, raw) = setup();
    let tx = crate::owl::current_snapshot_tx(&db).unwrap();
    assert_eq!(
        run(&mut db, review(source, raw, tx, false))["marked"],
        false
    );
    let tx = classified(&mut db, raw);
    for (key, val) in [
        ("data_source_iri", json!("test:other")),
        ("reason", json!("unsupported")),
        ("reason", json!("timeout")),
        ("outcome", json!("deferred")),
        ("outcome", json!("unknown")),
        ("reconcile", json!({"snapshot_tx":tx})),
        ("reconcile", Value::Null),
        ("reconcile", json!({"snapshot_tx":tx+100,"dry_run":false})),
        ("dry_run", json!(true)),
    ] {
        let mut op = review(source, raw, tx, false);
        op[key] = val;
        assert!(!datasync_mark_raw_error(&mut db, &op).success, "{key}");
    }
    assert_eq!(
        sync::inspect_raw_record(&db, raw)
            .unwrap()
            .transform_status
            .as_deref(),
        Some(sync::STATUS_PENDING)
    );
}

#[test]
fn reason_text_cannot_choose_the_outcome() {
    let (mut db, source, raw) = setup();
    run(
        &mut db,
        json!({"data_source_iri":source,"raw_record_iri":raw,"reason":CATEGORY,"outcome":"error"}),
    );
    let after = sync::inspect_raw_record(&db, raw).unwrap();
    assert_eq!(after.transform_status.as_deref(), Some(sync::STATUS_ERROR));
    assert!(sync::validate_retryable(&db, raw).is_ok());
    assert!(!datasync_mark_raw_error(&mut db,&json!({"data_source_iri":source,"raw_record_iri":raw,"reason":CATEGORY,"outcome":"ignored"})).success);
}

#[test]
fn even_an_old_error_with_the_same_category_and_high_retry_count_is_untouched() {
    let (mut db, source, raw) = setup();
    run(
        &mut db,
        json!({"data_source_iri":source,"raw_record_iri":raw,"reason":CATEGORY,"outcome":"error"}),
    );
    Individual::new(raw)
        .add_property(
            &mut db,
            "foundation:retryCount",
            vec![crate::owl::Object::Literal {
                value: "322".into(),
                datatype: Some("xsd:integer".into()),
                language: None,
            }],
            "fixture",
        )
        .unwrap();
    let tx = crate::owl::current_snapshot_tx(&db).unwrap();
    for dry in [true, false] {
        assert_eq!(
            run(&mut db, review(source, raw, tx, dry)),
            json!({"marked":false,"would_change":false})
        );
    }
    let r = sync::inspect_raw_record(&db, raw).unwrap();
    assert_eq!(r.transform_status.as_deref(), Some(sync::STATUS_ERROR));
    assert_eq!(r.retry_count, Some(322));
    assert_eq!(crate::owl::current_snapshot_tx(&db).unwrap(), tx);
}
