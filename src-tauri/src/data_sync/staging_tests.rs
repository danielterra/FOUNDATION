use super::{
    deterministic_record_iri, raw_record_exists, stage_raw_record, stage_structured_event,
    structured_event_iri, StagingInput, StructuredEventInput,
};
use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
use crate::owl::{DbExecutor, Individual};

#[test]
fn deterministic_record_iri_is_stable_and_scoped_to_source() {
    let first = deterministic_record_iri("foundation:DataSource_A", "item-42");
    let repeated = deterministic_record_iri("foundation:DataSource_A", "item-42");
    let other_source = deterministic_record_iri("foundation:DataSource_B", "item-42");

    assert_eq!(first, repeated);
    assert_ne!(first, other_source);
}

#[test]
fn raw_record_exists_checks_for_the_expected_type() {
    let mut conn = setup_test_db();
    store::assert_triples(
        &mut conn,
        &[
            Triple::new(
                "foundation:RawDataRecord_test",
                "rdf:type",
                Object::Iri("foundation:RawDataRecord".to_string()),
            ),
            Triple::new(
                "foundation:OtherRecord_test",
                "rdf:type",
                Object::Iri("foundation:Message".to_string()),
            ),
        ],
        "test",
    )
    .expect("fixture triples should persist");

    assert!(raw_record_exists(&conn, "foundation:RawDataRecord_test").unwrap());
    assert!(!raw_record_exists(&conn, "foundation:OtherRecord_test").unwrap());
    assert!(!raw_record_exists(&conn, "foundation:MissingRecord").unwrap());
}

#[test]
fn structured_event_identity_preserves_revisions_and_source_scope() {
    let first = structured_event_iri("source:A", Some("event-1"), Some("r1"));
    assert_eq!(
        first,
        structured_event_iri("source:A", Some("event-1"), Some("r1"))
    );
    assert_ne!(
        first,
        structured_event_iri("source:A", Some("event-1"), Some("r2"))
    );
    assert_ne!(
        first,
        structured_event_iri("source:B", Some("event-1"), Some("r1"))
    );
}

#[test]
fn structured_events_without_identity_remain_distinct_pending_occurrences() {
    let first = structured_event_iri("source:A", None, None);
    let second = structured_event_iri("source:A", None, None);
    assert_ne!(first, second);
}

fn temp_executor() -> (tempfile::TempDir, DbExecutor) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("staging-test.db");
    let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
    crate::owl::seed_icon_library(&mut conn);
    for (iri, label) in [
        ("foundation:DataSource_A", "Synthetic source A"),
        ("foundation:DataSource_B", "Synthetic source B"),
    ] {
        Individual::new(iri)
            .assert(&mut conn, "foundation:DataSource", label, "sync", "test")
            .expect("synthetic DataSource should be valid");
    }
    (dir, DbExecutor::new(conn, path))
}

async fn property_values(executor: &DbExecutor, subject: &str, predicate: &str) -> Vec<Object> {
    let subject = subject.to_string();
    let predicate = predicate.to_string();
    executor
        .read(move |conn| {
            Ok(
                crate::owl::query_by_entity_predicate(conn, &subject, &predicate)
                    .map_err(|e| e.to_string())?
                    .triples
                    .into_iter()
                    .map(|triple| triple.object)
                    .collect(),
            )
        })
        .await
        .unwrap()
}

async fn stage(
    executor: &DbExecutor,
    source: &str,
    external_id: Option<&str>,
    revision: Option<&str>,
    payload: &str,
) -> Result<String, String> {
    stage_structured_event(
        executor,
        StructuredEventInput {
            data_source_iri: source,
            structured_payload: payload.to_string(),
            external_id: external_id.map(str::to_string),
            revision: revision.map(str::to_string),
            source_ref: "synthetic-test".to_string(),
        },
    )
    .await
}

#[tokio::test]
async fn structured_event_persists_once_and_is_idempotent_per_source_identity_and_revision() {
    let (_dir, executor) = temp_executor();
    let first = stage(
        &executor,
        "foundation:DataSource_A",
        Some("evt-1"),
        Some("rev-1"),
        r#"{"text":"one"}"#,
    )
    .await
    .unwrap();
    let duplicate = stage(
        &executor,
        "foundation:DataSource_A",
        Some("evt-1"),
        Some("rev-1"),
        r#"{"text":"one"}"#,
    )
    .await
    .unwrap();
    let revised = stage(
        &executor,
        "foundation:DataSource_A",
        Some("evt-1"),
        Some("rev-2"),
        r#"{"text":"two"}"#,
    )
    .await
    .unwrap();
    let other_account = stage(
        &executor,
        "foundation:DataSource_B",
        Some("evt-1"),
        Some("rev-1"),
        r#"{"text":"one"}"#,
    )
    .await
    .unwrap();

    assert_eq!(first, duplicate);
    assert_ne!(first, revised);
    assert_ne!(first, other_account);
    assert!(
        property_values(&executor, &first, "foundation:belongsToDataSource")
            .await
            .iter()
            .any(|value| value.as_iri() == Some("foundation:DataSource_A"))
    );
    assert!(
        property_values(&executor, &other_account, "foundation:belongsToDataSource")
            .await
            .iter()
            .any(|value| value.as_iri() == Some("foundation:DataSource_B"))
    );
    assert!(property_values(&executor, &first, "foundation:rawPayload")
        .await
        .iter()
        .any(|value| value.as_literal().as_deref() == Some(r#"{"text":"one"}"#)));
    assert_eq!(
        property_values(&executor, &first, "rdf:type").await.len(),
        1
    );
    assert_eq!(
        property_values(&executor, &revised, "rdf:type").await.len(),
        1
    );
    assert_eq!(
        property_values(&executor, &other_account, "rdf:type")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn conflicting_payload_for_same_event_identity_fails_without_overwriting_durable_record() {
    let (_dir, executor) = temp_executor();
    let record = stage(
        &executor,
        "foundation:DataSource_A",
        Some("evt-conflict"),
        None,
        "original",
    )
    .await
    .unwrap();

    let error = stage(
        &executor,
        "foundation:DataSource_A",
        Some("evt-conflict"),
        None,
        "different",
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("identity conflict"),
        "unexpected error: {error}"
    );
    assert_eq!(
        property_values(&executor, &record, "foundation:rawPayload").await[0]
            .as_literal()
            .as_deref(),
        Some("original")
    );
    assert_eq!(
        property_values(&executor, &record, "rdf:type").await.len(),
        1
    );
}

#[tokio::test]
async fn large_http_items_are_stored_in_database_without_raw_file_spill() {
    let (_dir, executor) = temp_executor();
    let payload = format!("{{\"value\":\"{}\"}}", "x".repeat(70 * 1024));
    let record = stage_raw_record(
        &executor,
        StagingInput {
            data_source_iri: "foundation:DataSource_A",
            sync_run_iri: None,
            payload: payload.as_bytes().to_vec(),
            external_id: None,
            source_ref: "http-fixture".to_string(),
            failure_reason: Some("configured_external_identity_missing_or_invalid".into()),
        },
    )
    .await
    .expect("large JSON item stages inline");

    let stored = property_values(&executor, &record, "foundation:rawPayload").await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].as_literal().as_deref(), Some(payload.as_str()));
    assert!(property_values(&executor, &record, "foundation:rawFile").await.is_empty());
    let reason = property_values(&executor, &record, "foundation:transformError").await;
    assert_eq!(reason[0].as_literal().as_deref(), Some("configured_external_identity_missing_or_invalid"));
}

#[tokio::test]
async fn non_utf8_http_item_is_rejected_instead_of_lossily_corrupted() {
    let (_dir, executor) = temp_executor();
    let error = stage_raw_record(
        &executor,
        StagingInput {
            data_source_iri: "foundation:DataSource_A",
            sync_run_iri: None,
            payload: vec![0xff, 0xfe],
            external_id: Some("invalid-utf8".to_string()),
            source_ref: "http-fixture".to_string(),
            failure_reason: None,
        },
    )
    .await
    .expect_err("binary payload is outside the existing HTTP JSON item contract");
    assert!(error.contains("UTF-8 JSON"), "unexpected error: {error}");
}

#[tokio::test]
async fn event_without_external_identity_is_persisted_pending_with_explicit_error() {
    let (_dir, executor) = temp_executor();
    let record = stage(
        &executor,
        "foundation:DataSource_A",
        None,
        None,
        "structured event",
    )
    .await
    .unwrap();

    assert!(property_values(&executor, &record, "rdf:type")
        .await
        .iter()
        .any(|value| value.as_iri() == Some("foundation:RawDataRecord")));
    assert!(property_values(&executor, &record, "foundation:hasStatus")
        .await
        .iter()
        .any(|value| value.as_iri() == Some("foundation:Pending")));
    assert!(
        property_values(&executor, &record, "foundation:transformError")
            .await
            .iter()
            .any(|value| value.as_literal().as_deref()
                == Some("Source event has no stable external identifier"))
    );
}

#[tokio::test]
async fn failed_header_validation_leaves_no_partial_raw_record() {
    let (_dir, executor) = temp_executor();
    let missing_source = "foundation:DataSource_not_seeded";
    let record = structured_event_iri(missing_source, Some("evt-fail"), None);

    let error = stage(
        &executor,
        missing_source,
        Some("evt-fail"),
        None,
        "structured event",
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("does not exist in the graph"),
        "unexpected error: {error}"
    );
    assert!(!executor
        .read(move |conn| raw_record_exists(conn, &record))
        .await
        .unwrap());
}

#[test]
fn extraction_occurrence_identity_is_stable_and_scoped_to_run_and_position() {
    let a = super::extraction_occurrence_iri("foundation:SyncRun_A", "extract:source:0");
    assert_eq!(a, super::extraction_occurrence_iri("foundation:SyncRun_A", "extract:source:0"));
    assert_ne!(a, super::extraction_occurrence_iri("foundation:SyncRun_B", "extract:source:0"));
    assert_ne!(a, super::extraction_occurrence_iri("foundation:SyncRun_A", "extract:source:1"));
}

#[tokio::test]
async fn http_occurrence_replay_is_idempotent_and_conflict_preserves_original() {
    let (_dir, executor) = temp_executor();
    let run = executor.write(|conn| {
        crate::core_ontology::ingestion::sync_schema(conn)?;
        store::assert_triples(conn, &[
            Triple::new("foundation:syncRunRawRecord", "rdf:type", Object::Iri("owl:ObjectProperty".into())),
            Triple::new("foundation:syncRunRawRecord", "rdfs:domain", Object::Iri("foundation:SyncRun".into())),
            Triple::new("foundation:syncRunRawRecord", "rdfs:range", Object::Iri("foundation:RawDataRecord".into())),
            Triple::new("foundation:syncRunFinalizedAt", "rdf:type", Object::Iri("owl:DatatypeProperty".into())),
            Triple::new("foundation:syncRunFinalizedAt", "rdfs:domain", Object::Iri("foundation:SyncRun".into())),
            Triple::new("foundation:syncRunFinalizedAt", "rdfs:range", Object::Iri("xsd:dateTime".into())),
            Triple::new("foundation:syncRunExtractionComplete", "rdf:type", Object::Iri("owl:DatatypeProperty".into())),
            Triple::new("foundation:syncRunExtractionComplete", "rdfs:domain", Object::Iri("foundation:SyncRun".into())),
            Triple::new("foundation:syncRunExtractionComplete", "rdfs:range", Object::Iri("xsd:boolean".into())),
        ], "test").map_err(|e| e.to_string())?;
        crate::core_ontology::data_sync::start_sync_run(conn, "foundation:DataSource_A")
    }).await.unwrap();
    let stage_item = |payload: &'static str, source: &'static str| stage_raw_record(&executor, StagingInput {
        data_source_iri: source,
        sync_run_iri: Some(&run),
        payload: payload.as_bytes().to_vec(),
        external_id: Some("entity-1".into()),
        source_ref: "extract:source:0".into(),
        failure_reason: None,
    });
    let raw = stage_item("{\"v\":1}", "foundation:DataSource_A").await.unwrap();
    assert_eq!(raw, stage_item("{\"v\":1}", "foundation:DataSource_A").await.unwrap());
    assert!(stage_item("{\"v\":2}", "foundation:DataSource_A").await.is_err());
    assert!(stage_item("{\"v\":1}", "foundation:DataSource_B").await.is_err());
    assert_eq!(property_values(&executor, &raw, "foundation:rawPayload").await[0].as_literal().as_deref(), Some("{\"v\":1}"));
    let members = property_values(&executor, &run, "foundation:syncRunRawRecord").await;
    assert_eq!(members.len(), 1);
    let run_for_check = run.clone();
    let raw_for_check = raw.clone();
    executor.write(move |conn| {
        assert!(!crate::core_ontology::data_sync::sync_run_ready_for_finalization(conn, &run_for_check)?);
        crate::core_ontology::data_sync::finish_sync_run(conn, &run_for_check, 1, 0, None)?;
        assert!(!crate::core_ontology::data_sync::sync_run_ready_for_finalization(conn, &run_for_check)?);
        crate::core_ontology::data_sync::mark_raw_transformed(conn, &raw_for_check, &["foundation:DataSource_A"])?;
        assert!(!crate::core_ontology::data_sync::sync_run_ready_for_finalization(conn, &run_for_check)?, "request success alone does not prove complete extraction");
        Individual::new(&run_for_check).add_property(conn, "foundation:syncRunExtractionComplete", vec![Object::Boolean(true)], "test").map_err(|error| error.to_string())?;
        assert!(crate::core_ontology::data_sync::sync_run_ready_for_finalization(conn, &run_for_check)?);
        use crate::core_ontology::data_sync::{finalize_scoped_absences, finalize_sync_run, SyncRunFinalizationOutcome};
        let missing_scope = finalize_scoped_absences(conn, &run_for_check, "foundation:DataSource", "foundation:belongsToDataSource", "foundation:isDeprecated");
        assert!(missing_scope.is_err(), "a source without configured catalog scope must fail closed");
        assert!(crate::owl::query_by_entity_predicate(conn, &run_for_check, "foundation:syncRunFinalizedAt").map_err(|e| e.to_string())?.triples.is_empty());
        let failed = finalize_sync_run(conn, &run_for_check, |conn, _source| {
            Individual::new(&run_for_check).add_property(conn, "rdfs:comment", vec![Object::Literal { value: "synthetic effect".into(), datatype: Some("xsd:string".into()), language: None }], "test").map_err(|e| e.to_string())?;
            Err("synthetic failure".into())
        });
        assert!(failed.is_err());
        assert!(crate::owl::query_by_entity_predicate(conn, &run_for_check, "rdfs:comment").map_err(|e| e.to_string())?.triples.is_empty());
        assert_eq!(finalize_sync_run(conn, &run_for_check, |_conn, _source| Ok(()))?, SyncRunFinalizationOutcome::Finalized);
        assert_eq!(finalize_sync_run(conn, &run_for_check, |_conn, _source| Err("must not execute twice".into()))?, SyncRunFinalizationOutcome::AlreadyFinalized);
        Ok(String::new())
    }).await.unwrap();

    // The RAW creation and run membership must roll back together if the run
    // cannot receive the membership relation.
    let missing_run = "foundation:SyncRun_missing";
    let missing_ref = "extract:source:1";
    let orphan_iri = super::extraction_occurrence_iri(missing_run, missing_ref);
    let result = stage_raw_record(&executor, StagingInput {
        data_source_iri: "foundation:DataSource_A",
        sync_run_iri: Some(missing_run),
        payload: b"{\"v\":3}".to_vec(),
        external_id: Some("entity-2".into()),
        source_ref: missing_ref.into(),
        failure_reason: None,
    }).await;
    assert!(result.is_err(), "an absent run must not accept a member");
    assert!(property_values(&executor, &orphan_iri, "rdf:type").await.is_empty());
}

#[tokio::test]
async fn sync_run_with_failed_items_is_not_marked_completed_without_error_text() {
    let (_dir, executor) = temp_executor();
    let run = executor.write(|conn| {
        let run = crate::core_ontology::data_sync::start_sync_run(conn, "foundation:DataSource_A")?;
        crate::core_ontology::data_sync::finish_sync_run(conn, &run, 1, 1, None)?;
        Ok(run)
    }).await.unwrap();
    let status = property_values(&executor, &run, "foundation:hasStatus").await;
    assert_eq!(status[0].as_iri(), Some("foundation:Status_1781300928559"));
}

#[tokio::test]
async fn catalog_finalization_pages_scope_and_rolls_back_on_ambiguous_target() {
    use crate::core_ontology::data_sync::{self, SyncRunFinalizationOutcome};
    let (_dir, executor) = temp_executor();
    let run = executor.write(|conn| {
        crate::core_ontology::ingestion::sync_schema(conn)?;
        let source = "foundation:DataSource_A";
        let scope = "test:catalog_scope";
        let plan = r#"{"version":1,"operation":"mark_absent","targetClass":"test:CatalogItem","scopePredicate":"test:catalogScope","flagPredicate":"test:missing"}"#;
        let lit = |value: &str| Object::Literal { value: value.into(), datatype: Some("xsd:string".into()), language: None };
        let mut facts = vec![
            Triple::new("test:CatalogItem", "rdf:type", Object::Iri("owl:Class".into())),
            Triple::new(scope, "rdf:type", Object::Iri("owl:Thing".into())),
            Triple::new("test:other_scope", "rdf:type", Object::Iri("owl:Thing".into())),
            Triple::new(source, "foundation:dataSourceFinalizationPlan", lit(plan)),
            Triple::new(source, "foundation:dataSourceCatalogScope", Object::Iri(scope.into())),
            Triple::new(source, "foundation:dataSourceSingleResponseComplete", Object::Boolean(true)),
        ];
        for (property, kind, domain, range) in [
            ("test:catalogScope", "owl:ObjectProperty", "test:CatalogItem", "owl:Thing"),
            ("test:missing", "owl:DatatypeProperty", "test:CatalogItem", "xsd:boolean"),
            ("foundation:syncRunRawRecord", "owl:ObjectProperty", "foundation:SyncRun", "foundation:RawDataRecord"),
            ("foundation:syncRunFinalizationScope", "owl:ObjectProperty", "foundation:SyncRun", "owl:Thing"),
            ("foundation:syncRunFinalizationPlan", "owl:DatatypeProperty", "foundation:SyncRun", "xsd:string"),
            ("foundation:syncRunExtractionConfigDigest", "owl:DatatypeProperty", "foundation:SyncRun", "xsd:string"),
            ("foundation:syncRunSingleResponseComplete", "owl:DatatypeProperty", "foundation:SyncRun", "xsd:boolean"),
            ("foundation:syncRunItemPath", "owl:DatatypeProperty", "foundation:SyncRun", "xsd:string"),
            ("foundation:syncRunExtractionComplete", "owl:DatatypeProperty", "foundation:SyncRun", "xsd:boolean"),
            ("foundation:syncRunFinalizedAt", "owl:DatatypeProperty", "foundation:SyncRun", "xsd:dateTime"),
        ] {
            facts.extend([
                Triple::new(property, "rdf:type", Object::Iri(kind.into())),
                Triple::new(property, "rdfs:domain", Object::Iri(domain.into())),
                Triple::new(property, "rdfs:range", Object::Iri(range.into())),
            ]);
        }
        // One member is present in the latest run. The other 105 scoped
        // entities must be marked; a different scope must remain untouched.
        for i in 0..106 {
            let iri = format!("test:item_{i:03}");
            facts.push(Triple::new(&iri, "rdf:type", Object::Iri("test:CatalogItem".into())));
            facts.push(Triple::new(&iri, "test:catalogScope", Object::Iri(scope.into())));
        }
        facts.extend([
            Triple::new("test:item_105", "test:catalogScope", Object::Iri("test:other_scope".into())),
            Triple::new("test:other_item", "rdf:type", Object::Iri("test:CatalogItem".into())),
            Triple::new("test:other_item", "test:catalogScope", Object::Iri("test:other_scope".into())),
        ]);
        store::assert_triples(conn, &facts, "test").map_err(|e| e.to_string())?;
        let digest = data_sync::request_config_digest("", "", None, None, "", None)?;
        let run = data_sync::start_sync_run_with_request_digest(conn, source, Some(&digest))?;
        Ok(run)
    }).await.unwrap();
    let raw_run = run.clone();
    let raw_iri = "test:raw_present".to_string();
    executor.write(move |conn| {
        let facts = [
            Triple::new(&raw_iri, "rdf:type", Object::Iri("foundation:RawDataRecord".into())),
            Triple::new(&raw_iri, "foundation:belongsToDataSource", Object::Iri("foundation:DataSource_A".into())),
            Triple::new(&raw_iri, "foundation:hasStatus", Object::Iri(data_sync::STATUS_TRANSFORMED.into())),
            Triple::new(&raw_iri, "foundation:receivedAt", Object::Literal { value: "2026-01-01T00:00:00Z".into(), datatype: Some("xsd:dateTime".into()), language: None }),
            Triple::new(&raw_iri, "foundation:transformedInto", Object::Iri("test:item_000".into())),
            Triple::new(&raw_run, "foundation:syncRunRawRecord", Object::Iri(raw_iri.clone())),
            Triple::new(&raw_run, "foundation:syncRunExtractionComplete", Object::Boolean(true)),
        ];
        store::assert_triples(conn, &facts, "test").map_err(|e| e.to_string())?;
        data_sync::finish_sync_run(conn, &raw_run, 1, 0, None)?;
        let outcome = data_sync::finalize_saved_catalog_plan(conn, &raw_run);
        if matches!(outcome, Ok(SyncRunFinalizationOutcome::NotReady)) {
            for (subject, predicate) in [(&raw_run[..], "foundation:hasStatus"), (&raw_run[..], "foundation:belongsToDataSource"), (&raw_run[..], "foundation:runStagedCount"), (&raw_run[..], "foundation:runFailedCount"), (&raw_run[..], "foundation:syncRunRawRecord"), (&raw_iri[..], "foundation:hasStatus"), (&raw_iri[..], "foundation:receivedAt")] {
                eprintln!("fixture {subject} {predicate}: {:?}", crate::owl::query_by_entity_predicate(conn, subject, predicate).map_err(|e| e.to_string())?.triples);
            }
        }
        assert!(outcome.is_err(), "expected ambiguous scope error, got {outcome:?}");
        assert!(crate::owl::query_by_entity_predicate(conn, "test:item_001", "test:missing").map_err(|e| e.to_string())?.triples.is_empty(), "failure must roll back previous writes");
        Individual::clear_property(conn, "test:item_105", "test:catalogScope", "test").map_err(|e| e.to_string())?;
        Individual::new("test:item_105").add_property(conn, "test:catalogScope", vec![Object::Iri("test:catalog_scope".into())], "test").map_err(|e| e.to_string())?;
        assert_eq!(data_sync::finalize_saved_catalog_plan(conn, &raw_run)?, SyncRunFinalizationOutcome::Finalized);
        assert_eq!(data_sync::finalize_saved_catalog_plan(conn, &raw_run)?, SyncRunFinalizationOutcome::AlreadyFinalized);
        for i in 1..106 {
            let iri = format!("test:item_{i:03}");
            assert_eq!(crate::owl::get_literal_property(conn, &iri, "test:missing").map_err(|e| e.to_string())?.as_deref(), Some("true"), "{iri}");
        }
        for iri in ["test:item_000", "test:other_item"] {
            assert!(crate::owl::query_by_entity_predicate(conn, iri, "test:missing").map_err(|e| e.to_string())?.triples.is_empty());
        }
        Ok(String::new())
    }).await.unwrap();
}
