//! Opaque, source-scoped continuation state for Data Sync adapters.
//!
//! A checkpoint is per DataSource and adapter-defined partition, not per
//! RawDataRecord. Callers must stage every item in the page durably before
//! advancing this cursor. Replaying an uncommitted page is safe because item
//! staging is idempotent.

use sha2::{Digest, Sha256};

use crate::owl::{DbExecutor, Individual, Object};

const CHECKPOINT_CLASS: &str = "foundation:DataSyncCheckpoint";
const ACTIVE_STATUS: &str = "foundation:Status_1773183515321";
const DATA_SOURCE_CLASS: &str = "foundation:DataSource";

fn str_lit(value: impl Into<String>) -> Object {
    Object::Literal {
        value: value.into(),
        datatype: Some("xsd:string".into()),
        language: None,
    }
}

/// Stable checkpoint identity. The partition key itself remains adapter-owned
/// and is stored as an opaque string in checkpointPartitionKey.
pub fn checkpoint_iri(data_source_iri: &str, partition_key: &str) -> String {
    let digest = Sha256::digest(format!("{data_source_iri}\0{partition_key}").as_bytes());
    format!("foundation:DataSyncCheckpoint_{}", hex::encode(digest))
}

/// Read the persisted cursor for a source partition. None means no checkpoint.
pub async fn load_checkpoint(
    executor: &DbExecutor,
    data_source_iri: &str,
    partition_key: &str,
) -> Result<Option<String>, String> {
    if data_source_iri.is_empty() || partition_key.is_empty() {
        return Err("DataSource and checkpoint partition key are required".into());
    }
    let source = data_source_iri.to_string();
    let partition = partition_key.to_string();
    let checkpoint = checkpoint_iri(&source, &partition);
    executor
        .read(move |conn| {
            if !crate::owl::is_instance_of(conn, &source, DATA_SOURCE_CLASS) {
                return Err("Checkpoint DataSource is not a DataSource".into());
            }
            if !crate::owl::is_instance_of(conn, &checkpoint, CHECKPOINT_CLASS) {
                return Ok(None);
            }
            validate_identity(conn, &checkpoint, &source, &partition)?;
            let cursor = crate::owl::get_literal_property(
                conn,
                &checkpoint,
                "foundation:checkpointCursor",
            )
            .map_err(|error| error.to_string())?;
            match cursor {
                Some(cursor) if !cursor.is_empty() => Ok(Some(cursor)),
                Some(_) => Err("Checkpoint cursor is empty".into()),
                None => Err("Checkpoint cursor is missing".into()),
            }
        })
        .await
}

/// Advance a source partition checkpoint with compare-and-set semantics after a
/// complete page has been staged. Every listed RAW must already exist and belong
/// to the exact source; this check and the cursor write share one transaction.
/// Repeating the committed next cursor is idempotent; stale writers are rejected.
pub async fn advance_checkpoint_after_staged_page(
    executor: &DbExecutor,
    data_source_iri: &str,
    partition_key: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    staged_raw_iris: &[String],
) -> Result<String, String> {
    if data_source_iri.is_empty() || partition_key.is_empty() || next_cursor.is_empty() {
        return Err("DataSource, partition key, and next cursor are required".into());
    }
    let source = data_source_iri.to_string();
    let partition = partition_key.to_string();
    let expected = expected_cursor.map(str::to_string);
    let next = next_cursor.to_string();
    let staged_raw_iris = staged_raw_iris.to_vec();
    let checkpoint = checkpoint_iri(&source, &partition);
    let checkpoint_for_write = checkpoint.clone();
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                if !crate::owl::is_instance_of(conn, &source, DATA_SOURCE_CLASS) {
                    return Err("Checkpoint DataSource is not a DataSource".into());
                }
                for raw_iri in &staged_raw_iris {
                    let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, raw_iri)?;
                    if raw.data_source_iri.as_deref() != Some(source.as_str()) {
                        return Err("Staged page contains a RawDataRecord from another DataSource".into());
                    }
                }
                if crate::owl::is_instance_of(conn, &checkpoint_for_write, CHECKPOINT_CLASS) {
                    validate_identity(conn, &checkpoint_for_write, &source, &partition)?;
                    let current = crate::owl::get_literal_property(
                        conn,
                        &checkpoint_for_write,
                        "foundation:checkpointCursor",
                    )
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "Checkpoint cursor is missing".to_string())?;
                    if current == next {
                        return Ok(checkpoint_for_write.clone());
                    }
                    if expected.as_deref() != Some(current.as_str()) {
                        return Err("Checkpoint cursor changed; reload before advancing".into());
                    }
                    Individual::new(&checkpoint_for_write)
                        .add_property(
                            conn,
                            "foundation:checkpointCursor",
                            vec![str_lit(next)],
                            "data_sync",
                        )
                        .map_err(|error| format!("update checkpoint cursor: {error}"))?;
                    return Ok(checkpoint_for_write.clone());
                }

                if expected.is_some() {
                    return Err("Checkpoint does not exist at the expected cursor".into());
                }
                let individual = Individual::new(&checkpoint_for_write);
                individual
                    .assert_without_icon(
                        conn,
                        CHECKPOINT_CLASS,
                        "Data Sync checkpoint",
                        "data_sync",
                    )
                    .map_err(|error| format!("assert checkpoint: {error}"))?;
                individual
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri(ACTIVE_STATUS.into())],
                        "data_sync",
                    )
                    .map_err(|error| format!("checkpoint status: {error}"))?;
                individual
                    .add_property(
                        conn,
                        "foundation:belongsToDataSource",
                        vec![Object::Iri(source)],
                        "data_sync",
                    )
                    .map_err(|error| format!("checkpoint DataSource: {error}"))?;
                individual
                    .add_property(
                        conn,
                        "foundation:checkpointPartitionKey",
                        vec![str_lit(partition)],
                        "data_sync",
                    )
                    .map_err(|error| format!("checkpoint partition: {error}"))?;
                individual
                    .add_property(
                        conn,
                        "foundation:checkpointCursor",
                        vec![str_lit(next)],
                        "data_sync",
                    )
                    .map_err(|error| format!("checkpoint cursor: {error}"))?;
                Ok(checkpoint_for_write.clone())
            })
        })
        .await
}

fn validate_identity(
    conn: &crate::owl::Connection,
    checkpoint_iri: &str,
    source: &str,
    partition: &str,
) -> Result<(), String> {
    if !crate::owl::is_instance_of(conn, checkpoint_iri, CHECKPOINT_CLASS) {
        return Err("Checkpoint identity has the wrong type".into());
    }
    let recorded_source = crate::owl::get_iri_property(
        conn,
        checkpoint_iri,
        "foundation:belongsToDataSource",
    )
    .map_err(|error| error.to_string())?;
    let recorded_partition = crate::owl::get_literal_property(
        conn,
        checkpoint_iri,
        "foundation:checkpointPartitionKey",
    )
    .map_err(|error| error.to_string())?;
    if recorded_source.as_deref() != Some(source) || recorded_partition.as_deref() != Some(partition) {
        return Err("Checkpoint identity conflicts with source or partition".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        advance_checkpoint_after_staged_page, checkpoint_iri, load_checkpoint, ACTIVE_STATUS,
        CHECKPOINT_CLASS,
    };
    use crate::data_sync::staging::{stage_structured_event, StructuredEventInput};
    use crate::owl::{DbExecutor, Individual};

    fn temp_executor() -> (tempfile::TempDir, DbExecutor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("checkpoint-test.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        let mut schema = vec![
            crate::eavto::Triple::new(
                CHECKPOINT_CLASS,
                "rdf:type",
                crate::eavto::Object::Iri("owl:Class".into()),
            ),
            crate::eavto::Triple::new(
                CHECKPOINT_CLASS,
                "rdfs:label",
                crate::eavto::Object::Literal {
                    value: "Data Sync checkpoint".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            crate::eavto::Triple::new(
                CHECKPOINT_CLASS,
                "rdfs:subClassOf",
                crate::eavto::Object::Iri("owl:Thing".into()),
            ),
        ];
        for property in ["foundation:hasStatus", "foundation:belongsToDataSource"] {
            let existing = crate::owl::query_by_entity_predicate(&conn, property, "rdfs:domain")
                .unwrap()
                .triples
                .into_iter()
                .filter_map(|triple| triple.object.as_iri().map(str::to_string))
                .collect::<Vec<_>>();
            for domain in existing.into_iter().chain([
                CHECKPOINT_CLASS.to_string(),
                "foundation:RawDataRecord".to_string(),
            ]) {
                schema.push(crate::eavto::Triple::new(
                    property,
                    "rdfs:domain",
                    crate::eavto::Object::Iri(domain),
                ));
            }
        }
        for property in ["checkpointPartitionKey", "checkpointCursor"] {
            let iri = format!("foundation:{property}");
            schema.push(crate::eavto::Triple::new(
                &iri,
                "rdf:type",
                crate::eavto::Object::Iri("owl:DatatypeProperty".into()),
            ));
            schema.push(crate::eavto::Triple::new(
                &iri,
                "rdfs:label",
                crate::eavto::Object::Literal {
                    value: property.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ));
            schema.push(crate::eavto::Triple::new(
                &iri,
                "rdfs:range",
                crate::eavto::Object::Iri("xsd:string".into()),
            ));
            schema.push(crate::eavto::Triple::new(
                &iri,
                "rdfs:domain",
                crate::eavto::Object::Iri(CHECKPOINT_CLASS.into()),
            ));
        }
        crate::eavto::store::assert_triples(&mut conn, &schema, "fixture").unwrap();
        Individual::new(ACTIVE_STATUS)
            .assert_without_icon(&mut conn, "foundation:Status", "Active", "fixture")
            .unwrap();
        for (iri, label) in [
            ("test:source-a", "Synthetic source A"),
            ("test:source-b", "Synthetic source B"),
        ] {
            Individual::new(iri)
                .assert_without_icon(&mut conn, "foundation:DataSource", label, "fixture")
                .unwrap();
        }
        (dir, DbExecutor::new(conn, path))
    }

    async fn stage(executor: &DbExecutor, source: &str, id: &str, payload: &str) -> String {
        stage_structured_event(
            executor,
            StructuredEventInput {
                data_source_iri: source,
                structured_payload: payload.into(),
                external_id: Some(id.into()),
                revision: Some("r1".into()),
                source_ref: "fixture".into(),
            },
        )
        .await
        .unwrap()
    }

    #[test]
    fn checkpoint_identity_is_scoped_by_source_and_partition() {
        assert_eq!(
            checkpoint_iri("test:source-a", "partition-1"),
            checkpoint_iri("test:source-a", "partition-1")
        );
        assert_ne!(
            checkpoint_iri("test:source-a", "partition-1"),
            checkpoint_iri("test:source-b", "partition-1")
        );
        assert_ne!(
            checkpoint_iri("test:source-a", "partition-1"),
            checkpoint_iri("test:source-a", "partition-2")
        );
    }

    #[tokio::test]
    async fn cursor_is_idempotent_and_cas_protected_per_source_partition() {
        let (_dir, executor) = temp_executor();
        assert_eq!(
            load_checkpoint(&executor, "test:source-a", "partition-1")
                .await
                .unwrap(),
            None
        );
        let raw = stage(&executor, "test:source-a", "event-1", "{\"n\":1}").await;
        let iri = advance_checkpoint_after_staged_page(
            &executor,
            "test:source-a",
            "partition-1",
            None,
            "cursor-1",
            &[raw.clone()],
        )
        .await
        .unwrap();
        assert_eq!(
            iri,
            checkpoint_iri("test:source-a", "partition-1")
        );
        assert_eq!(
            load_checkpoint(&executor, "test:source-a", "partition-1")
                .await
                .unwrap()
                .as_deref(),
            Some("cursor-1")
        );
        advance_checkpoint_after_staged_page(
            &executor,
            "test:source-a",
            "partition-1",
            Some("cursor-1"),
            "cursor-1",
            &[raw.clone()],
        )
        .await
        .unwrap();
        assert!(advance_checkpoint_after_staged_page(
            &executor,
            "test:source-a",
            "partition-1",
            None,
            "cursor-stale",
            &[raw],
        )
        .await
        .unwrap_err()
        .contains("changed"));

        assert_eq!(
            load_checkpoint(&executor, "test:source-b", "partition-1")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn checkpoint_does_not_advance_if_page_item_failed_or_crossed_sources() {
        let (_dir, executor) = temp_executor();
        let first = stage(&executor, "test:source-a", "event-1", "{\"n\":1}").await;
        advance_checkpoint_after_staged_page(
            &executor,
            "test:source-a",
            "partition-1",
            None,
            "cursor-1",
            &[first],
        )
        .await
        .unwrap();

        let other_source = stage(&executor, "test:source-b", "event-2", "{\"n\":2}").await;
        assert!(advance_checkpoint_after_staged_page(
            &executor,
            "test:source-a",
            "partition-1",
            Some("cursor-1"),
            "cursor-2",
            &[other_source],
        )
        .await
        .unwrap_err()
        .contains("another DataSource"));
        assert_eq!(
            load_checkpoint(&executor, "test:source-a", "partition-1")
                .await
                .unwrap()
                .as_deref(),
            Some("cursor-1")
        );
    }
}
