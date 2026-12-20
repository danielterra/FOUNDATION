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
                Object::Iri("foundation:Email".to_string()),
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
            payload: payload.as_bytes().to_vec(),
            external_id: None,
            source_ref: "http-fixture".to_string(),
        },
    )
    .await
    .expect("large JSON item stages inline");

    let stored = property_values(&executor, &record, "foundation:rawPayload").await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].as_literal().as_deref(), Some(payload.as_str()));
    assert!(property_values(&executor, &record, "foundation:rawFile").await.is_empty());
}

#[tokio::test]
async fn non_utf8_http_item_is_rejected_instead_of_lossily_corrupted() {
    let (_dir, executor) = temp_executor();
    let error = stage_raw_record(
        &executor,
        StagingInput {
            data_source_iri: "foundation:DataSource_A",
            payload: vec![0xff, 0xfe],
            external_id: Some("invalid-utf8".to_string()),
            source_ref: "http-fixture".to_string(),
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
