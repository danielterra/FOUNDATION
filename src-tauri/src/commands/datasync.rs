use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tauri::{AppHandle, State};

use crate::owl::{DbExecutor, Individual};

#[derive(serde::Serialize)]
pub struct DataSourceSummary {
    pub iri: String,
    pub label: Option<String>,
    pub provider: Option<String>,
    pub transport_kind: Option<String>,
    pub provider_config: Option<serde_json::Value>,
    pub credential_iri: Option<String>,
    pub transform_automation_iri: Option<String>,
    pub transform_trigger_mode: Option<String>,
    pub last_connection_error: Option<String>,
    pub is_connected: bool,
}

/// List configured DataSources through the canonical generic Data Sync contract.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn datasync__list_sources(
    limit: Option<i64>,
    offset: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<DataSourceSummary>, String> {
    executor.read(move |conn| {
        let mut iris = crate::owl::find_entities_with_property(
            conn,
            "rdf:type",
            "foundation:DataSource",
        )
        .map_err(|error| error.to_string())?;
        iris.sort();
        let offset = offset.unwrap_or(0).max(0) as usize;
        let limit = limit.unwrap_or(100).clamp(1, 500) as usize;
        Ok(iris.into_iter().skip(offset).take(limit).map(|iri| {
            let provider_config = crate::owl::get_literal_property(
                conn,
                &iri,
                "foundation:integratedLibraryConfig",
            )
            .ok()
            .flatten()
            .and_then(|value| serde_json::from_str(&value).ok());
            DataSourceSummary {
                label: crate::owl::get_literal_property(conn, &iri, "rdfs:label")
                    .ok()
                    .flatten(),
                provider: crate::owl::get_literal_property(
                    conn,
                    &iri,
                    "foundation:integratedLibraryProvider",
                )
                .ok()
                .flatten(),
                transport_kind: crate::owl::get_literal_property(
                    conn,
                    &iri,
                    "foundation:transportKind",
                )
                .ok()
                .flatten(),
                credential_iri: crate::owl::get_iri_property(
                    conn,
                    &iri,
                    "foundation:integratedLibraryCredential",
                )
                .ok()
                .flatten(),
                transform_automation_iri: crate::owl::get_iri_property(
                    conn,
                    &iri,
                    "foundation:transformAutomation",
                )
                .ok()
                .flatten(),
                transform_trigger_mode: crate::owl::get_literal_property(
                    conn,
                    &iri,
                    "foundation:transformTriggerMode",
                )
                .ok()
                .flatten(),
                last_connection_error: crate::owl::get_literal_property(
                    conn,
                    &iri,
                    "foundation:lastConnectionError",
                )
                .ok()
                .flatten(),
                is_connected: crate::owl::get_literal_property(
                    conn,
                    &iri,
                    "foundation:isConnected",
                )
                .ok()
                .flatten()
                .is_some_and(|value| value == "true"),
                iri,
                provider_config,
            }
        }).collect())
    }).await
}

/// List RawDataRecords for a DataSource with optional status filter.
///
/// Delegates to the canonical `list_raw_records` implementation so both this command
/// and the MCP tool share one code path.
///
/// `creation_tx` IS the domain ordering key because RawDataRecord is create-immutable: written
/// once, never updated. This is the ADR exception (foundation:ArchitectureDecisionRecord_1781556688201)
/// for entities whose natural order is creation-recency — keyset-by-creation_tx is stable and correct.
/// `snapshot_tx` in the response is the realtime replay cursor for the frontend subscription
/// window, distinct from `next_cursor` which is the keyset pagination cursor.
#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1780503992254
// @ac foundation:AcceptanceCriterion_1780782437616
// @ac foundation:AcceptanceCriterion_1780782437662
pub async fn datasync__list_raw(
    data_source_iri: String,
    transform_status: Option<String>,
    limit: Option<i64>,
    snapshot_tx: Option<i64>,
    after_tx: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    if data_source_iri.is_empty() {
        return Err("data_source_iri is required".to_string());
    }

    let effective_limit = limit.unwrap_or(50);
    let status_filter = transform_status.clone();

    let result = executor
        .read(move |conn| {
            let page = crate::core_ontology::data_sync::list_raw_records(
                conn,
                &data_source_iri,
                status_filter.as_deref(),
                effective_limit,
                snapshot_tx,
                after_tx,
            )?;
            let mut rows = Vec::with_capacity(page.records.len());
            for r in &page.records {
                let exhausted = r.transform_status == crate::core_ontology::data_sync::STATUS_ERROR
                    && crate::core_ontology::data_sync::attempts::history(conn, &data_source_iri, &r.iri)?
                        .exhausted(r.retry_count);
                rows.push(serde_json::json!({
                    "iri":r.iri, "external_id":r.external_id, "received_at":r.received_at,
                    "transform_status":r.transform_status, "retry_count":r.retry_count,
                    "retry_exhausted":exhausted,
                }));
            }
            Ok((page,rows))
        })
        .await?;
    let (result, records_json) = result;

    let counts_by_status: serde_json::Map<String, serde_json::Value> = result
        .counts_by_status
        .into_iter()
        .map(|(k, v)| (k, serde_json::Value::Number(v.into())))
        .collect();

    let response = serde_json::json!({
        "items": records_json,
        "next_cursor": result.next_cursor,
        "has_more": result.has_more,
        "counts_by_status": counts_by_status,
        "snapshot_tx": result.snapshot_tx,
    });

    serde_json::to_string(&response).map_err(|e| e.to_string())
}

/// Fetch full detail of a single RawDataRecord including payload and transform error.
#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1780503992254
// @ac foundation:AcceptanceCriterion_1780782437662
pub async fn datasync__inspect_raw(
    raw_record_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    if raw_record_iri.is_empty() {
        return Err("raw_record_iri is required".to_string());
    }

    let detail = executor
        .read(move |conn| {
            crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_record_iri)
        })
        .await?;

    serde_json::to_string(&detail).map_err(|e| e.to_string())
}

/// Retry transform for a single RawDataRecord that is in Error status.
///
/// Validates type and status before writing — prevents accidental requeue of
/// already-transformed or pending records.
#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1780503992254
// @ac foundation:AcceptanceCriterion_1780782437702
pub async fn datasync__retry_raw(
    app: AppHandle,
    raw_record_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    if raw_record_iri.is_empty() {
        return Err("raw_record_iri is required".to_string());
    }

    // Status validation and requeue share a write transaction. A stale
    // inspector selection must never revive a terminal or claimed record.
    let ds_iri = executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let source = crate::core_ontology::data_sync::validate_retryable(conn, &raw_record_iri)?;
                crate::ai::functions::data_sync::requeue_raw_for_retry(conn, &raw_record_iri)?;
                Ok(source)
            })
        })
        .await?;

    let triggered = crate::ai::functions::data_sync::trigger_transform(&app, &ds_iri).await;

    let response = serde_json::json!({
        "success": true,
        "triggered": triggered,
    });

    serde_json::to_string(&response).map_err(|e| e.to_string())
}

/// Trigger an extract + transform cycle for the given DataSource.
///
/// Runs `run_extract_cycle` (HTTP fetch → staging) followed by
/// `trigger_transform_automation` so João sees the full pipeline
/// result, not just staged records.
#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1780503992101
// @ac foundation:AcceptanceCriterion_1780782437548
pub async fn datasync__run(app: AppHandle, data_source_iri: String) -> Result<String, String> {
    if data_source_iri.is_empty() {
        return Err("data_source_iri is required".to_string());
    }

    let outcome = crate::data_sync::request_worker::run_extract_cycle(&app, &data_source_iri)
        .await
        .map_err(|e| e.to_string())?;

    if let Some(error) = outcome.partial_error {
        return Err(error);
    }

    let transform_triggered =
        crate::ai::functions::data_sync::trigger_transform(&app, &data_source_iri).await;

    let staged = outcome.staged_iris;

    let result = serde_json::json!({
        "staged_count": staged.len(),
        "staged_iris_sample": staged.iter().take(50).collect::<Vec<_>>(),
        "transform_triggered": transform_triggered,
    });

    serde_json::to_string(&result).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataSourceCredentialInput {
    pub iri: Option<String>,
    pub class_iri: String,
    pub properties: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataSourceSaveInput {
    pub data_source_iri: Option<String>,
    pub source_key: Option<String>,
    pub label: String,
    pub provider: String,
    pub provider_config: serde_json::Value,
    pub credential: Option<DataSourceCredentialInput>,
    pub transform_automation_iri: Option<String>,
    pub transform_trigger_mode: Option<String>,
    pub verification_token: Option<String>,
    pub verification_digest: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataSourceSyncRun {
    pub iri: String,
    pub status: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub staged_count: Option<i64>,
    pub failed_count: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataSourceSyncHistoryPage {
    pub items: Vec<DataSourceSyncRun>,
    pub next_cursor: Option<crate::core_ontology::data_sync::EntityPageCursor>,
    pub has_more: bool,
    pub snapshot_tx: i64,
}

/// Save an integrated-library DataSource through the generic Data Sync contract.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn datasource__save(
    input: DataSourceSaveInput,
    verification: State<'_, crate::data_sync::integrated_library::IntegratedLibraryVerificationState>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    if input.label.trim().is_empty() || input.provider.trim().is_empty() || !input.provider_config.is_object() {
        return Err("DataSource label, provider, and object configuration are required".into());
    }
    let source_key = input.source_key.clone().filter(|key| !key.trim().is_empty())
        .ok_or("The integrated-library test result is missing its source key")?;
    let source_iri = input.data_source_iri.clone();
    let (credential_iri, credential_class, credential_properties) = match input.credential {
        Some(credential) => {
            if credential.class_iri.trim().is_empty() || credential.properties.is_empty() {
                return Err("Credential class and properties are required".into());
            }
            (
                credential.iri.unwrap_or_else(|| format!("foundation:Credential_{}", uuid::Uuid::new_v4())),
                credential.class_iri,
                credential.properties,
            )
        }
        None => {
            let source = source_iri.clone().ok_or("Credential is required for a new DataSource")?;
            let (credential_iri, credential_class, credential_properties) = executor.read(move |conn| {
                let credential_iri = crate::owl::get_iri_property(conn, &source, "foundation:integratedLibraryCredential")
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "Credential is required for this DataSource".to_string())
                    ?;
                let credential_class = crate::owl::get_all_iri_properties(conn, &credential_iri, "rdf:type")
                    .map_err(|error| error.to_string())?
                    .into_iter()
                    .find(|class| class.ends_with("Credential"))
                    .ok_or_else(|| "DataSource credential class is missing".to_string())?;
                let mut properties = BTreeMap::new();
                for property in ["foundation:credentialUsername", "foundation:credentialValue"] {
                    if let Some(value) = crate::owl::get_literal_property(conn, &credential_iri, property)
                        .map_err(|error| error.to_string())?
                    {
                        properties.insert(property.to_string(), value);
                    }
                }
                Ok((credential_iri, credential_class, properties))
            }).await?;
            (credential_iri, credential_class, credential_properties)
        }
    };

    let computed_digest = crate::data_sync::integrated_library::verification_config_digest(
        &input.provider,
        &source_key,
        &input.provider_config,
        &credential_class,
        &credential_properties,
    );
    if input.verification_digest.as_deref() != Some(computed_digest.as_str()) {
        return Err("The tested integrated-library configuration does not match the configuration being saved".into());
    }
    let token = input.verification_token.as_deref()
        .ok_or("Test the current integrated-library configuration before saving it")?;
    verification.consume(token, &input.provider, &source_key, &computed_digest)?;

    crate::data_sync::integrated_library::save_data_source(
        executor.inner(),
        source_iri,
        input.provider,
        source_key,
        input.label,
        serde_json::to_string(&input.provider_config).map_err(|error| error.to_string())?,
        credential_iri,
        credential_class,
        credential_properties,
        input.transform_automation_iri,
        input.transform_trigger_mode,
    ).await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn datasource__delete(data_source_iri: String, executor: State<'_, DbExecutor>) -> Result<(), String> {
    executor.write(move |conn| {
        let types = crate::owl::get_all_iri_properties(conn, &data_source_iri, "rdf:type").map_err(|e| e.to_string())?;
        if !types.iter().any(|t| t == "foundation:DataSource") { return Err("DataSource was not found".into()); }
        let credential = crate::owl::get_iri_property(conn, &data_source_iri, "foundation:integratedLibraryCredential").map_err(|e| e.to_string())?;
        if let Some(credential_iri) = credential {
            let users = crate::owl::find_entities_with_property(conn, "foundation:integratedLibraryCredential", &credential_iri).map_err(|e| e.to_string())?;
            let referenced_elsewhere = users.into_iter().any(|iri| iri != data_source_iri);
            if !referenced_elsewhere { Individual::retract(conn, &credential_iri, "data_sync").map_err(|e| e.to_string())?; }
        }
        Individual::retract(conn, &data_source_iri, "data_sync").map_err(|e| e.to_string())?;
        Ok(String::new())
    }).await.map(|_| ())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn datasource__start_sync(app: AppHandle, data_source_iri: String, executor: State<'_, DbExecutor>) -> Result<(), String> {
    let provider = executor.read({
        let source = data_source_iri.clone();
        move |conn| {
            let types = crate::owl::get_all_iri_properties(conn, &source, "rdf:type").map_err(|e| e.to_string())?;
            if !types.iter().any(|t| t == "foundation:DataSource") { return Err("DataSource was not found".into()); }
            crate::owl::get_literal_property(conn, &source, "foundation:integratedLibraryProvider").map_err(|e| e.to_string())?
                .ok_or("DataSource has no integrated-library provider".into())
        }
    }).await?;
    match provider.as_str() {
        "imap" => crate::imap::sync_worker::start_data_source_sync(app, data_source_iri).await?,
        _ => return Err(format!("No integrated-library adapter is registered for provider '{provider}'")),
    }
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn datasource__ensure_imap_history_worker(
    app: AppHandle,
    data_source_iri: String,
) -> Result<(), String> {
    crate::imap::sync_worker::ensure_data_source_history_worker(app, data_source_iri).await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn datasource__recover_imap_history(
    data_source_iri: String,
    folder: String,
    limit: usize,
    request_id: String,
    revalidate_generation: Option<bool>,
) -> Result<usize, String> {
    crate::imap::sync_worker::recover_data_source_history(
        data_source_iri, folder, limit, request_id, revalidate_generation.unwrap_or(false),
    ).await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn datasource__sync_history(
    data_source_iri: String,
    cursor: Option<crate::core_ontology::data_sync::EntityPageCursor>,
    limit: Option<i64>,
    snapshot_tx: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<DataSourceSyncHistoryPage, String> {
    executor.read(move |conn| {
        let page_size = limit.unwrap_or(50).max(1).min(500);
        let pinned_tx = match snapshot_tx {
            Some(tx) => tx,
            None => crate::owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?,
        };
        let rows = crate::owl::find_entities_with_property_keyset(
            conn, "foundation:belongsToDataSource", &data_source_iri,
            cursor.as_ref().map(|c| crate::owl::EntityPropertyCursor { tx: c.tx, iri: c.iri.clone() }).as_ref(),
            page_size + 1,
        ).map_err(|e| e.to_string())?;
        let has_more = rows.len() as i64 > page_size;
        let rows: Vec<_> = rows.into_iter().take(page_size as usize).collect();
        let next_cursor = if has_more { rows.last().map(|(iri, tx)| crate::core_ontology::data_sync::EntityPageCursor { tx: *tx, iri: iri.clone() }) } else { None };
        let items = rows.into_iter().map(|(iri, _)| {
            let status = crate::owl::get_iri_property(conn, &iri, "foundation:hasStatus").ok().flatten();
            let started_at = crate::owl::get_literal_property(conn, &iri, "foundation:hasStartTime").ok().flatten();
            let ended_at = crate::owl::get_literal_property(conn, &iri, "foundation:hasEndTime").ok().flatten();
            let staged_count = crate::owl::get_literal_property(conn, &iri, "foundation:runStagedCount").ok().flatten().and_then(|v| v.parse().ok());
            let failed_count = crate::owl::get_literal_property(conn, &iri, "foundation:runFailedCount").ok().flatten().and_then(|v| v.parse().ok());
            let error = crate::owl::get_literal_property(conn, &iri, "foundation:runErrorMessage").ok().flatten();
            DataSourceSyncRun { iri, status, started_at, ended_at, staged_count, failed_count, error }
        }).collect();
        Ok(DataSourceSyncHistoryPage { items, next_cursor, has_more, snapshot_tx: pinned_tx })
    }).await
}
