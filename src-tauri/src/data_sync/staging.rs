use chrono::Utc;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::owl::{DbExecutor, Individual, Object};

/// Status IRI for a newly staged RawDataRecord (awaiting transform).
const STATUS_PENDING: &str = "foundation:Pending";

/// Status IRI for a record that cannot be processed (e.g. missing externalId).
const STATUS_SKIPPED: &str = "foundation:Status_1781300928612";

fn str_lit(v: impl Into<String>) -> Object {
    Object::Literal {
        value: v.into(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

fn int_lit(v: i64) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("xsd:integer".to_string()),
        language: None,
    }
}

fn dt_lit(rfc3339: impl Into<String>) -> Object {
    Object::Literal {
        value: rfc3339.into(),
        datatype: Some("xsd:dateTime".to_string()),
        language: None,
    }
}

/// Parameters for staging a single raw payload from an external source.
pub struct StagingInput<'a> {
    /// IRI of the `foundation:DataSource` this payload came from.
    pub data_source_iri: &'a str,
    /// Extraction run that received this occurrence.
    pub sync_run_iri: Option<&'a str>,
    /// Raw bytes of the payload.
    pub payload: Vec<u8>,
    /// External identifier for the item (used for deterministic IRI building and idempotency).
    /// When `None`, the record is staged with status `Skipped` so the raw payload is preserved
    /// but no domain entity is produced.
    pub external_id: Option<String>,
    /// Free-form reference back to the origin (e.g. HTTPResponse IRI).
    pub source_ref: String,
    pub failure_reason: Option<String>,
}

/// A decoded source event. Unlike `StagingInput`, this contract never moves
/// structured event data to a file: `structured_payload` is the persisted item.
pub struct StructuredEventInput<'a> {
    pub data_source_iri: &'a str,
    pub structured_payload: String,
    pub external_id: Option<String>,
    /// Distinguishes revisions when a source reuses an external ID.
    pub revision: Option<String>,
    pub source_ref: String,
}

/// Stage one decoded event as one RawDataRecord in a single writer transaction.
/// Missing source identity is retained as Pending with an explicit reason and
/// receives a unique occurrence IRI, so distinct deliveries are never merged.
pub async fn stage_structured_event(
    executor: &DbExecutor,
    input: StructuredEventInput<'_>,
) -> Result<String, String> {
    let data_source_iri = input.data_source_iri.to_string();
    let now_ms = Utc::now().timestamp_millis();
    let record_iri = structured_event_iri(
        &data_source_iri,
        input.external_id.as_deref(),
        input.revision.as_deref(),
    );
    let source_ref = input.source_ref;
    let external_id = input.external_id;
    let payload = input.structured_payload;
    let record_for_write = record_iri.clone();
    let ds_for_write = data_source_iri.clone();
    let result = executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                if raw_record_exists(conn, &record_for_write)? {
                    let existing_payload = crate::owl::query_by_entity_predicate(
                        conn,
                        &record_for_write,
                        "foundation:rawPayload",
                    )
                    .map_err(|e| e.to_string())?
                    .triples
                    .into_iter()
                    .find_map(|triple| triple.object.as_literal());
                    if existing_payload.as_deref() != Some(payload.as_str()) {
                        return Err(format!(
                            "Structured source event identity conflict for DataSource {}",
                            ds_for_write
                        ));
                    }
                    return serde_json::to_string(&(record_for_write, false))
                        .map_err(|e| e.to_string());
                }
                write_record_header(
                    conn,
                    &record_for_write,
                    &ds_for_write,
                    external_id.as_deref(),
                    &source_ref,
                    now_ms,
                    STATUS_PENDING,
                )?;
                Individual::new(&record_for_write)
                    .add_property(
                        conn,
                        "foundation:rawPayload",
                        vec![str_lit(payload)],
                        "data_sync",
                    )
                    .map_err(|e| format!("rawPayload: {e}"))?;
                if external_id.is_none() {
                    Individual::new(&record_for_write)
                        .add_property(
                            conn,
                            "foundation:transformError",
                            vec![str_lit("Source event has no stable external identifier")],
                            "data_sync",
                        )
                        .map_err(|e| format!("transformError: {e}"))?;
                }
                serde_json::to_string(&(record_for_write, true)).map_err(|e| e.to_string())
            })
        })
        .await?;
    let (iri, _created): (String, bool) =
        serde_json::from_str(&result).map_err(|e| e.to_string())?;
    Ok(iri)
}

pub(crate) fn structured_event_iri(source: &str, external_id: Option<&str>, revision: Option<&str>) -> String {
    match external_id {
        Some(id) => {
            let identity = format!("{source}\0{id}\0{}", revision.unwrap_or(""));
            format!(
                "foundation:RawDataRecord_{}",
                hex::encode(Sha256::digest(identity.as_bytes()))
            )
        }
        None => format!("foundation:RawDataRecord_{}", Uuid::new_v4()),
    }
}

/// Materialises exactly one `foundation:RawDataRecord` inside a single
/// `DbExecutor::write` call so the notify path fires and the realtime layer
/// picks it up without any manual emit.
///
/// Stores the extracted item directly in `rawPayload`. Data Sync HTTP items
/// are serialized JSON, so they must be valid UTF-8; the database is the sole
/// persistence location for new staged RAW records.
///
/// Returns the IRI of the created `RawDataRecord`.
// @story foundation:UserStory_1780503991296
// @ac foundation:AcceptanceCriterion_1780782436844
pub async fn stage_raw_record(
    executor: &DbExecutor,
    input: StagingInput<'_>,
) -> Result<String, String> {
    let StagingInput {
        data_source_iri,
        sync_run_iri,
        payload,
        external_id,
        source_ref,
        failure_reason,
    } = input;

    let data_source_iri = data_source_iri.to_string();
    let now_ms = Utc::now().timestamp_millis();
    // An extraction creates a new occurrence even when an earlier run saw
    // the same external entity; external_id still identifies the target.
    let record_iri = match sync_run_iri {
        Some(run) => extraction_occurrence_iri(run, &source_ref),
        None => format!("foundation:RawDataRecord_{}", Uuid::new_v4()),
    };
    let sync_run_iri = sync_run_iri.map(str::to_owned);

    let payload_str = String::from_utf8(payload)
        .map_err(|_| "Data Sync HTTP item payload must be UTF-8 JSON".to_string())?;
    let status_iri = if external_id.is_some() {
        STATUS_PENDING
    } else {
        STATUS_SKIPPED
    };
    let record_iri_for_write = record_iri.clone();
    let data_source_for_write = data_source_iri.clone();
    let source_ref_for_write = source_ref.clone();
    let external_id_for_write = external_id.clone();
    let write_result = executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
            if let Some(run_iri) = sync_run_iri.as_deref() {
                let run_source = crate::owl::query_by_entity_predicate(conn, run_iri, "foundation:belongsToDataSource")
                    .map_err(|e| e.to_string())?;
                if !run_source.triples.iter().any(|t| t.object.as_iri() == Some(data_source_for_write.as_str())) {
                    return Err(format!("SyncRun {run_iri} does not belong to the RAW DataSource"));
                }
            }
            if raw_record_exists(conn, &record_iri_for_write)? {
                let existing = crate::owl::query_by_entity_predicate(conn, &record_iri_for_write, "foundation:rawPayload")
                    .map_err(|e| e.to_string())?;
                let same_payload = existing.triples.iter().any(|t| match &t.object {
                    Object::Literal { value, .. } => value == &payload_str,
                    _ => false,
                });
                let source = crate::owl::query_by_entity_predicate(conn, &record_iri_for_write, "foundation:belongsToDataSource")
                    .map_err(|e| e.to_string())?;
                let identity = crate::owl::query_by_entity_predicate(conn, &record_iri_for_write, "foundation:externalId")
                    .map_err(|e| e.to_string())?;
                let same_source = source.triples.iter().any(|t| t.object.as_iri() == Some(data_source_for_write.as_str()));
                let same_external_id = match external_id_for_write.as_deref() {
                    Some(expected) => identity.triples.iter().any(|t| matches!(&t.object, Object::Literal { value, .. } if value == expected)),
                    None => identity.triples.is_empty(),
                };
                if !same_payload || !same_source || !same_external_id {
                    return Err(format!("Conflicting data for extraction occurrence: {}", record_iri_for_write));
                }
                if let Some(run_iri) = sync_run_iri.as_deref() {
                    Individual::new(run_iri).add_property(conn, "foundation:syncRunRawRecord", vec![Object::Iri(record_iri_for_write.clone())], "data_sync")
                        .map_err(|e| format!("syncRunRawRecord: {}", e))?;
                }
                return serde_json::to_string(&(record_iri_for_write, false)).map_err(|e| e.to_string());
            }
            write_record_header(
                conn,
                &record_iri_for_write,
                &data_source_for_write,
                external_id_for_write.as_deref(),
                &source_ref_for_write,
                now_ms,
                status_iri,
            )?;

            Individual::new(&record_iri_for_write)
                .add_property(
                    conn,
                    "foundation:rawPayload",
                    vec![str_lit(payload_str)],
                    "data_sync",
                )
                .map_err(|e| format!("rawPayload: {}", e))?;

            if let Some(reason) = failure_reason {
                Individual::new(&record_iri_for_write).add_property(conn, "foundation:transformError", vec![str_lit(reason)], "data_sync")
                    .map_err(|e| format!("transformError: {}", e))?;
            }

            if let Some(external_id) = external_id_for_write.as_deref() {
                crate::core_ontology::ingestion::enqueue_source_item(
                    conn, "data_sync", &format!("{data_source_for_write}:{source_ref_for_write}"),
                    &record_iri_for_write,
                    &if sync_run_iri.is_some() { format!("{data_source_for_write}:{record_iri_for_write}") }
                    else { format!("{data_source_for_write}:{external_id}") },
                )?;
            }

            if let Some(run_iri) = sync_run_iri.as_deref() {
                Individual::new(run_iri)
                    .add_property(conn, "foundation:syncRunRawRecord", vec![Object::Iri(record_iri_for_write.clone())], "data_sync")
                    .map_err(|e| format!("syncRunRawRecord: {}", e))?;
            }
            serde_json::to_string(&(record_iri_for_write, true)).map_err(|e| e.to_string())
            })
        })
        .await;

    let serialized = write_result?;
    let (record_iri, _created): (String, bool) =
        serde_json::from_str(&serialized).map_err(|e| e.to_string())?;
    Ok(record_iri)
}

fn extraction_occurrence_iri(run_iri: &str, source_ref: &str) -> String {
    let identity = format!("{run_iri}\0{source_ref}");
    format!("foundation:RawDataRecord_{}", hex::encode(Sha256::digest(identity.as_bytes())))
}

fn deterministic_record_iri(data_source_iri: &str, external_id: &str) -> String {
    let identity = format!("{data_source_iri}\0{external_id}");
    format!(
        "foundation:RawDataRecord_{}",
        hex::encode(Sha256::digest(identity.as_bytes()))
    )
}

fn raw_record_exists(conn: &crate::owl::Connection, record_iri: &str) -> Result<bool, String> {
    crate::owl::query_by_entity_predicate(conn, record_iri, "rdf:type")
        .map(|result| {
            result
                .triples
                .iter()
                .any(|triple| triple.object.as_iri() == Some("foundation:RawDataRecord"))
        })
        .map_err(|e| e.to_string())
}

fn write_record_header(
    conn: &mut crate::owl::Connection,
    record_iri: &str,
    data_source_iri: &str,
    external_id: Option<&str>,
    source_ref: &str,
    now_ms: i64,
    status_iri: &str,
) -> Result<(), String> {
    let now_rfc3339 = chrono::DateTime::from_timestamp_millis(now_ms)
        .unwrap_or_default()
        .to_rfc3339();

    let ind = Individual::new(record_iri);
    ind.assert(
        conn,
        "foundation:RawDataRecord",
        record_iri,
        "receipt_long",
        "data_sync",
    )
    .map_err(|e| format!("assert RawDataRecord: {}", e))?;

    ind.add_property(
        conn,
        "foundation:hasStatus",
        vec![Object::Iri(status_iri.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("hasStatus: {}", e))?;

    ind.add_property(
        conn,
        "foundation:belongsToDataSource",
        vec![Object::Iri(data_source_iri.to_string())],
        "data_sync",
    )
    .map_err(|e| format!("belongsToDataSource: {}", e))?;

    if let Some(ext_id) = external_id {
        ind.add_property(
            conn,
            "foundation:externalId",
            vec![str_lit(ext_id)],
            "data_sync",
        )
        .map_err(|e| format!("externalId: {}", e))?;
    }

    if !source_ref.is_empty() {
        ind.add_property(
            conn,
            "foundation:rawSourceRef",
            vec![str_lit(source_ref)],
            "data_sync",
        )
        .map_err(|e| format!("rawSourceRef: {}", e))?;
    }

    ind.add_property(
        conn,
        "foundation:receivedAt",
        vec![dt_lit(now_rfc3339)],
        "data_sync",
    )
    .map_err(|e| format!("receivedAt: {}", e))?;

    ind.add_property(conn, "foundation:retryCount", vec![int_lit(0)], "data_sync")
        .map_err(|e| format!("retryCount: {}", e))?;

    Ok(())
}

#[cfg(test)]
#[path = "staging_tests.rs"]
mod staging_tests;
