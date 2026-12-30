use crate::core_ontology::data_sync as sync;
use crate::eavto::{store::assert_triples, Triple};
use crate::owl::{self, Object};

const PROCESS: &str = "foundation:Automation_attempt_test";
const REASON: &str = "deferred_dependency:missing";

fn historical(count: u32) -> (Connection, &'static str, &'static str) {
    let (mut db, source, raw) = setup();
    let iri = |x: &str| Object::Iri(x.to_owned());
    let mut rows = vec![Triple::new(
        source,
        "foundation:transformAutomation",
        iri(PROCESS),
    )];
    for n in 0..count {
        let id = format!("foundation:WorkflowExecution_{n}");
        for (p, v) in [
            ("rdf:type", iri("foundation:WorkflowExecution")),
            ("foundation:triggeredBy", iri(raw)),
            ("foundation:executesProcess", iri(PROCESS)),
            ("foundation:hasStatus", iri("foundation:Completed")),
            (
                "foundation:hasStartTime",
                Object::Literal {
                    value: "2026-12-01T00:00:00Z".into(),
                    datatype: Some("xsd:dateTime".into()),
                    language: None,
                },
            ),
        ] {
            rows.push(Triple::new(&id, p, v));
        }
    }
    assert_triples(&mut db, &rows, "fixture").unwrap();
    (db, source, raw)
}

fn defer(db: &mut Connection, source: &str, raw: &str) {
    owl::with_transaction(db, |db| {
        sync::defer_raw_retry_in_transaction(db, source, raw, REASON, chrono::Utc::now())
    })
    .unwrap();
}

#[test]
fn tenth_deferral_is_terminal_with_cause_and_no_deadline() {
    let (mut db, source, raw) = historical(10);
    defer(&mut db, source, raw);
    let r = sync::inspect_raw_record(&db, raw).unwrap();
    assert_eq!(r.transform_status.as_deref(), Some(sync::STATUS_ERROR));
    assert_eq!(r.transform_error.as_deref(), Some(REASON));
    assert_eq!(
        owl::get_literal_property(&db, raw, "foundation:rawNextRetryAt").unwrap(),
        None
    );
}

#[test]
fn exhausted_error_refuses_single_batch_and_deferred_requeue() {
    let (mut db, source, raw) = historical(10);
    sync::mark_raw_error(&mut db, raw, REASON).unwrap();
    assert!(retry_lane(&db, raw, true, None).is_err());
    assert!(retry_lane(&db, raw, false, Some(source)).is_err());
    assert!(owl::with_transaction(&mut db, |db| requeue_raw_for_retry(db, raw)).is_err());
    let result = datasync_requeue_deferred(&mut db, &serde_json::json!({"data_source_iri":source}));
    assert_eq!(result.result.unwrap()["requeued_count"], 0);
    assert_eq!(
        sync::inspect_raw_record(&db, raw)
            .unwrap()
            .transform_status
            .as_deref(),
        Some(sync::STATUS_ERROR)
    );
}

#[test]
fn no_charge_for_queue_and_deadline_changes() {
    let (mut db, source, raw) = historical(0);
    defer(&mut db, source, raw);
    defer(&mut db, source, raw);
    sync::mark_raw_error(&mut db, raw, REASON).unwrap();
    owl::with_transaction(&mut db, |db| requeue_raw_for_retry(db, raw)).unwrap();
    assert_eq!(
        sync::inspect_raw_record(&db, raw)
            .unwrap()
            .retry_count
            .unwrap_or(0),
        0
    );
}

const OLD: &str = "unsupported:message_target_retry_limit";
fn proposal(c: &mut Connection, s: &str, r: &str, n: u32) -> Value {
    sync::raw_outcome::record(c, s, r, OLD, sync::raw_outcome::Outcome::Ignored, None).unwrap();
    serde_json::json!({"data_source_iri":s,"raw_record_iri":r,"reason":OLD,
        "outcome":if n >= 10 {"error"} else {"deferred"},
        "reconcile":{"snapshot_tx":owl::current_snapshot_tx(c).unwrap(),"dry_run":true,
            "automation_iri":PROCESS,"attempts":[{"iri":r,"expected_starts":n}]}})
}

fn call(db: &mut Connection, args: &Value) -> Value {
    let response = crate::ai::functions::execute_tool(
        db,
        &crate::ai::functions::ToolCall {
            name: "datasync_mark_raw_error".into(),
            arguments: args.clone(),
        },
        None,
        None,
    );
    assert!(response.success, "{response:?}");
    response.result.unwrap()["items"][0].clone()
}

#[test]
fn snapshot_review_preserves_payload_counter_and_only_returns_verified_balance_once() {
    for n in [8, 9, 16, 322] {
        let (mut db, s, r) = historical(n);
        sync::increment_retry_count(&mut db, r).unwrap(); // deliberately divergent
        let mut args = proposal(&mut db, s, r, n);
        let before = sync::inspect_raw_record(&db, r).unwrap();
        let tx = owl::current_snapshot_tx(&db).unwrap();
        let preview = call(&mut db, &args);
        assert_eq!(preview["starts"], n);
        assert_eq!(preview["would_change"], true, "{preview}");
        assert_eq!(preview["marked"], false);
        assert_eq!(tx, owl::current_snapshot_tx(&db).unwrap());
        args["reconcile"]["dry_run"] = false.into();
        assert_eq!(call(&mut db, &args)["marked"], true);
        let after = sync::inspect_raw_record(&db, r).unwrap();
        assert_eq!(after.raw_payload, before.raw_payload);
        assert_eq!(after.retry_count, before.retry_count);
        assert_eq!(
            after.transform_status.as_deref(),
            Some(if n >= 10 {
                sync::STATUS_ERROR
            } else {
                sync::STATUS_PENDING
            })
        );
        if n >= 10 {
            assert!(retry_lane(&db, r, true, Some(s)).is_err());
        }
        let tx = owl::current_snapshot_tx(&db).unwrap();
        assert_eq!(call(&mut db, &args)["marked"], false);
        assert_eq!(tx, owl::current_snapshot_tx(&db).unwrap());
        assert_eq!(sync::attempts::history(&db, s, r).unwrap().starts, n);
    }
}

#[test]
fn review_skips_busy_aba_different_source_count_reason_and_unapproved_history() {
    for case in [
        "busy",
        "aba",
        "source",
        "count",
        "reason",
        "wrong_outcome",
        "short",
        "workflow",
    ] {
        let n = if case == "short" { 7 } else { 9 };
        let (mut db, s, r) = historical(n);
        let mut args = proposal(&mut db, s, r, n);
        args["reconcile"]["dry_run"] = false.into();
        let mut guard = None;
        match case {
            "busy" => {
                guard =
                    crate::process_automation::executor::try_acquire_datasync_raw_guard(r).unwrap()
            }
            "aba" => {
                for reason in ["different", OLD] {
                    owl::replace_all_property_literals(
                        &mut db,
                        r,
                        "foundation:transformError",
                        &[reason],
                        "fixture",
                    )
                    .unwrap();
                }
            }
            "source" => args["data_source_iri"] = "test:foreign".into(),
            "count" => args["reconcile"]["attempts"][0]["expected_starts"] = 8.into(),
            "reason" => args["reason"] = "unsupported:reaction_target_retry_limit".into(),
            "wrong_outcome" => args["outcome"] = "error".into(),
            "workflow" => {
                assert_triples(
                    &mut db,
                    &[
                        Triple::new(
                            "test:new",
                            "rdf:type",
                            Object::Iri("foundation:WorkflowExecution".into()),
                        ),
                        Triple::new("test:new", "foundation:triggeredBy", Object::Iri(r.into())),
                    ],
                    "fixture",
                )
                .unwrap();
            }
            _ => {}
        }
        let tx = owl::current_snapshot_tx(&db).unwrap();
        let result = call(&mut db, &args);
        assert_eq!(result["marked"], false, "{case} {result}");
        assert_eq!(tx, owl::current_snapshot_tx(&db).unwrap(), "{case}");
        drop(guard);
    }
}

#[test]
fn reviewed_scope_refuses_duplicates_missing_expected_and_unrelated_ignored() {
    let (mut db, s, r) = historical(9);
    let args = proposal(&mut db, s, r, 9);
    for which in 0..4 {
        let mut bad = args.clone();
        bad["reconcile"]["dry_run"] = false.into();
        let item = bad["reconcile"]["attempts"][0].clone();
        match which {
            0 => bad["reconcile"]["attempts"]
                .as_array_mut()
                .unwrap()
                .push(item),
            1 => bad["reconcile"]["attempts"][0]["expected_starts"] = Value::Null,
            2 => bad["reason"] = "unsupported:other".into(),
            _ => bad["reconcile"]["attempts"] = Value::Array(vec![]),
        }
        assert!(!datasync_mark_raw_error(&mut db, &bad).success);
    }
}

fn missing_target(script: &str, kind: &'static str, n: u32) -> Value {
    use crate::process_automation::code_task::{
        json_value_to_dynamic, register_rhai_json_helpers, rhai_sha256_hex,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    let mut engine = rhai::Engine::new();
    register_rhai_json_helpers(&mut engine);
    engine.register_fn("sha256_hex", rhai_sha256_hex);
    engine.register_fn("parse_json", |s: rhai::ImmutableString| {
        json_value_to_dynamic(serde_json::from_str(s.as_str()).unwrap())
    });
    engine.register_fn("ctx_get", |_: rhai::ImmutableString| {
        "test:control".to_string()
    });
    engine.register_fn(
        "owl_get_one",
        move |_: rhai::ImmutableString, _: rhai::ImmutableString| {
            json!({"raw":"test:event","source":"test:ds","kind":kind,"source_ref":"whatsapp-live",
          "chat":"synthetic@g.us","event_id":"e","sender":"author","from_me":false,"timestamp":42})
            .to_string()
        },
    );
    let out = Arc::new(Mutex::new(None));
    let captured = out.clone();
    engine.register_fn("mcp",move|name:rhai::ImmutableString,args:rhai::ImmutableString|{
        let key=json!({"remote_jid":"synthetic@g.us","participant":"peer","id":"original","from_me":false});
        let payload=json!({"info":{},"message":{"protocol_message":{"type":"MESSAGE_EDIT","key":key},"reaction_message":{"key":key}}});
        let result=match name.as_str(){
            "datasync_inspect_raw"=>json!({"raw_payload":payload.to_string(),"data_source_iri":"test:ds","retry_count":n}),
            "datasync_lookup_sync_target"=>json!({"found":false}),
            "datasync_mark_raw_error"=>{
                let mut slot=captured.lock().unwrap();
                assert!(slot.replace(serde_json::from_str::<Value>(args.as_str()).unwrap()).is_none());
                json!({"marked":true})
            },
            _=>panic!("unexpected effect in fixture")
        };
        json!({"success":true,"result":result}).to_string()
    });
    let _: rhai::Dynamic = engine.eval(script).unwrap();
    let value = out.lock().unwrap().take().unwrap();
    value
}

#[test]
fn bundled_target_handlers_defer_even_on_tenth_and_leave_terminal_decision_to_datasync() {
    for (kind, script) in [
        (
            "protocol",
            include_str!("../../../core_ontology/contracts/whatsapp_protocol.rhai"),
        ),
        (
            "reaction",
            include_str!("../../../core_ontology/contracts/whatsapp_reaction.rhai"),
        ),
    ] {
        for n in [8, 9, 10] {
            let value = missing_target(script, kind, n);
            assert_eq!(value["outcome"], "deferred");
            assert!(value["reason"]
                .as_str()
                .unwrap()
                .ends_with("_target_not_imported"));
        }
    }
}

#[test]
fn historical_preview_and_duplicate_links_do_not_spend_a_live_start() {
    let (mut db, s, r) = historical(10);
    let id = "foundation:WorkflowExecution_0";
    let preview = "test:preview";
    assert_triples(
        &mut db,
        &[
            Triple::new(id, "foundation:triggeredBy", Object::Iri(r.into())),
            Triple::new(
                id,
                "foundation:hasStepExecutions",
                Object::Iri(preview.into()),
            ),
            Triple::new(
                preview,
                "foundation:inputContext",
                Object::Literal {
                    value: r#"{"dryRun":"true"}"#.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
        ],
        "fixture",
    )
    .unwrap();
    assert_eq!(sync::attempts::history(&db, s, r).unwrap().starts, 9);
    defer(&mut db, s, r);
    assert_eq!(
        sync::inspect_raw_record(&db, r)
            .unwrap()
            .transform_status
            .as_deref(),
        Some(sync::STATUS_PENDING)
    );
    assert!(
        owl::get_literal_property(&db, r, "foundation:rawNextRetryAt")
            .unwrap()
            .is_some()
    );
}

#[test]
fn ten_starts_and_a_missing_outcome_cannot_launch_another_workflow() {
    let (mut db, _, r) = historical(10);
    let admitted =
        owl::with_transaction(&mut db, |db| sync::attempts::reserve(db, r, PROCESS)).unwrap();
    assert!(!admitted);
    assert_eq!(
        sync::inspect_raw_record(&db, r)
            .unwrap()
            .transform_status
            .as_deref(),
        Some(sync::STATUS_ERROR)
    );
    assert!(sync::validate_retryable(&db, r).is_err());
}

#[test]
fn original_process_at_trigger_counts_even_after_process_link_was_removed() {
    let (mut db, source, raw) = historical(10);
    for n in 0..10 {
        crate::owl::Individual::clear_property(
            &mut db,
            &format!("foundation:WorkflowExecution_{n}"),
            "foundation:executesProcess",
            "fixture",
        )
        .unwrap();
    }
    let h = sync::attempts::history(&db, source, raw).unwrap();
    assert_eq!((h.starts, h.completed, h.unproven), (10, 10, false));
    let review = proposal(&mut db, source, raw, 10);
    assert_eq!(call(&mut db, &review)["would_change"], true);
}

#[test]
fn historical_transform_needs_reciprocal_evidence_when_direct_link_never_existed() {
    for evidence in [
        "control",
        "step",
        "wrong_raw",
        "wrong_owner",
        "neither",
        "other_process",
    ] {
        let (mut db, source, raw) = historical(8);
        let id = "foundation:WorkflowExecution_legacy";
        let iri = |x: &str| Object::Iri(x.to_owned());
        let mut rows = vec![
            Triple::new(id, "rdf:type", iri("foundation:WorkflowExecution")),
            Triple::new(id, "foundation:triggeredBy", iri(raw)),
            Triple::new(id, "foundation:hasStatus", iri("foundation:Completed")),
            Triple::new(
                id,
                "foundation:hasStartTime",
                Object::Literal {
                    value: "2026-12-01T00:00:00Z".into(),
                    datatype: Some("xsd:dateTime".into()),
                    language: None,
                },
            ),
            Triple::new(PROCESS, "foundation:controlClass", iri("test:Control")),
        ];
        if matches!(evidence, "control" | "wrong_raw" | "other_process") {
            rows.extend([
                Triple::new(id, "foundation:controlInstance", iri("test:control")),
                Triple::new("test:control", "rdf:type", iri("test:Control")),
                Triple::new(
                    "test:control",
                    "foundation:selectedDataSyncRawRecord",
                    iri(if evidence == "wrong_raw" {
                        "test:other"
                    } else {
                        raw
                    }),
                ),
            ]);
        }
        if evidence == "other_process" {
            rows.push(Triple::new(
                id,
                "foundation:executesProcess",
                iri("test:other_process"),
            ));
        }
        if matches!(evidence, "step" | "wrong_owner") {
            rows.extend([
                Triple::new(id, "foundation:hasStepExecutions", iri("test:step")),
                Triple::new(
                    "test:step",
                    "foundation:belongsToExecution",
                    iri(if evidence == "step" { id } else { "test:other" }),
                ),
                Triple::new("test:step", "foundation:executesStep", iri("test:node")),
                Triple::new("test:node", "foundation:partOfProcess", iri(PROCESS)),
            ]);
        }
        assert_triples(&mut db, &rows, "fixture").unwrap();
        let confirmed = matches!(evidence, "control" | "step");
        let n = if confirmed { 9 } else { 8 };
        let uncertain = !confirmed && evidence != "other_process";
        let h = sync::attempts::history(&db, source, raw).unwrap();
        assert_eq!(
            (h.starts, h.completed, h.unproven),
            (n, n, uncertain),
            "{evidence}"
        );
        let review = proposal(&mut db, source, raw, n);
        assert_eq!(
            call(&mut db, &review)["would_change"],
            !uncertain,
            "{evidence}"
        );
    }
}

#[test]
fn changing_configured_transform_cannot_reset_a_raw_budget() {
    let (mut db, source, raw) = historical(10);
    owl::replace_all_property_iris(
        &mut db,
        source,
        "foundation:transformAutomation",
        &["test:replacement"],
        "fixture",
    )
    .unwrap();
    let h = sync::attempts::history(&db, source, raw).unwrap();
    assert_eq!((h.starts, h.completed, h.unproven), (10, 10, false));
    for n in 0..10 {
        crate::owl::Individual::clear_property(
            &mut db,
            &format!("foundation:WorkflowExecution_{n}"),
            "foundation:executesProcess",
            "fixture",
        )
        .unwrap();
    }
    let h = sync::attempts::history(&db, source, raw).unwrap();
    assert_eq!((h.starts, h.completed, h.unproven), (10, 10, false));
    assert!(
        !owl::with_transaction(&mut db, |db| sync::attempts::reserve(
            db,
            raw,
            "test:replacement"
        ))
        .unwrap()
    );
}

#[test]
fn a_failed_typed_transform_was_started_even_if_interrupted_before_the_first_step() {
    let (mut db, source, raw) = historical(9);
    let iri = |v: &str| Object::Iri(v.to_owned());
    let id = "test:interrupted";
    assert_triples(
        &mut db,
        &[
            Triple::new(
                PROCESS,
                "foundation:controlClass",
                iri("foundation:DataSyncTransformExecution"),
            ),
            Triple::new(id, "rdf:type", iri("foundation:WorkflowExecution")),
            Triple::new(id, "foundation:triggeredBy", iri(raw)),
            Triple::new(
                id,
                "foundation:hasStartTime",
                Object::Literal {
                    value: "2026-12-01T00:00:00Z".into(),
                    datatype: Some("xsd:dateTime".into()),
                    language: None,
                },
            ),
            Triple::new(id, "foundation:controlInstance", iri("test:binding")),
            Triple::new(
                "test:binding",
                "rdf:type",
                iri("foundation:DataSyncTransformExecution"),
            ),
            Triple::new(
                id,
                "foundation:hasStatus",
                iri("foundation:Status_1772993026091"),
            ),
        ],
        "fixture",
    )
    .unwrap();
    let h = sync::attempts::history(&db, source, raw).unwrap();
    assert_eq!((h.starts, h.completed, h.unproven), (10, 9, false));
    assert!(!sync::attempts::retry_allowed(&db, source, raw).unwrap());
}

#[test]
fn typed_transform_stays_chargeable_across_retired_automation_identity() {
    // The archived run names a different process. Only its typed control
    // with an exact backlink proves it transformed this same RAW.
    for matching in [true, false] {
        let (mut db, source, raw) = historical(9);
        let id = "test:archived";
        let iri = |x: &str| Object::Iri(x.to_owned());
        assert_triples(
            &mut db,
            &[
                Triple::new(id, "rdf:type", iri("foundation:WorkflowExecution")),
                Triple::new(id, "foundation:triggeredBy", iri(raw)),
                Triple::new(id, "foundation:executesProcess", iri("test:retired")),
                Triple::new(id, "foundation:controlInstance", iri("test:typed")),
                Triple::new(
                    "test:typed",
                    "rdf:type",
                    iri("foundation:DataSyncTransformExecution"),
                ),
                Triple::new(
                    "test:typed",
                    "foundation:selectedDataSyncRawRecord",
                    iri(if matching { raw } else { "test:other" }),
                ),
                Triple::new(
                    id,
                    "foundation:hasStartTime",
                    Object::Literal {
                        value: "2026-12-01T00:00:00Z".into(),
                        datatype: Some("xsd:dateTime".into()),
                        language: None,
                    },
                ),
                Triple::new(id, "foundation:hasStatus", iri("foundation:Completed")),
            ],
            "fixture",
        )
        .unwrap();
        let h = sync::attempts::history(&db, source, raw).unwrap();
        assert_eq!(h.starts, if matching { 10 } else { 9 });
        assert_eq!(h.linked_starts, 10);
        assert!(!sync::attempts::retry_allowed(&db, source, raw).unwrap());
    }
}
