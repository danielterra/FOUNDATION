use tauri::{AppHandle, Manager};

use crate::commands::log_backend;
use crate::data_sync::source::{load_data_source_config, DataSourceConfig, TRANSPORT_REQUEST};
use crate::data_sync::staging::{stage_raw_record, StagingInput};
use crate::owl::DbExecutor;

/// Page SyncRuns by their IRI type, then check the literal policy flag.
/// The Core keyset property API compares IRI objects, not literal values.
fn finalization_candidates_page(conn: &crate::owl::Connection, cursor: Option<&crate::owl::EntityPropertyCursor>) -> Result<Vec<(String, i64, bool)>, String> {
    let page = crate::owl::find_entities_with_property_keyset(conn, "rdf:type", "foundation:SyncRun", cursor, 100)
        .map_err(|e| e.to_string())?;
    page.into_iter().map(|(iri, tx)| {
        let policy = (|| -> Result<bool, String> {
            Ok(crate::core_ontology::data_sync::unique_policy_iri(conn, &iri, "foundation:hasStatus")?.as_deref() == Some("foundation:Completed")
                && crate::core_ontology::data_sync::unique_policy_literal(conn, &iri, "foundation:syncRunFinalizedAt")?.is_none()
                && crate::core_ontology::data_sync::unique_policy_literal(conn, &iri, "foundation:syncRunSingleResponseComplete")?.as_deref() == Some("true")
                && crate::core_ontology::data_sync::unique_policy_literal(conn, &iri, "foundation:syncRunFinalizationPlan")?.is_some())
        })();
        let enabled = match policy {
            Ok(enabled) => enabled,
            Err(error) => { log_backend("error", &format!("[datasync] invalid finalization policy: {error}")); false }
        };
        Ok((iri, tx, enabled))
    }).collect()
}

fn retryable_finalization_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("database is locked") || lower.contains("database is busy")
        || lower.contains("database table is locked") || lower.contains("sqlite_busy") || lower.contains("sqlite_locked")
}

/// Resume finalization for durable SyncRuns after a restart.
pub fn start_request_worker(app: AppHandle) {
    tauri::async_runtime::spawn(async move { resume_pending_finalizations(&app).await });
}

/// Retry durable, unfinalized runs; also invoked by the existing watchdog.
pub(crate) async fn resume_pending_finalizations(app: &AppHandle) {
        let executor = app.state::<DbExecutor>();
        let mut cursor: Option<crate::owl::EntityPropertyCursor> = None;
        loop {
            let mut page_result = Err("finalization page not read".to_string());
            for attempt in 0..3 {
                let after = cursor.clone();
                page_result = executor.read(move |conn| {
                    let values = finalization_candidates_page(conn, after.as_ref())?;
                    serde_json::to_string(&values).map_err(|e| e.to_string())
                }).await;
                if match &page_result { Ok(_) => true, Err(error) => !retryable_finalization_error(error) } { break; }
                if attempt < 2 { tokio::time::sleep(std::time::Duration::from_secs(1 << attempt)).await; }
            }
            let items: Vec<(String, i64, bool)> = match page_result.and_then(|value| serde_json::from_str(&value).map_err(|e| e.to_string())) {
                Ok(items) => items,
                Err(error) => { log_backend("error", &format!("[datasync] cannot resume finalizations after retries: {error}")); break; }
            };
            for (iri, _, enabled) in &items {
                if *enabled { retry_configured_finalization(app, iri).await; }
            }
            if items.len() < 100 { break; }
            let Some((iri, tx, _)) = items.last() else { break; };
            cursor = Some(crate::owl::EntityPropertyCursor { iri: iri.clone(), tx: *tx });
        }
}

/// Retry transient failures without undoing a previously committed RAW.
pub(crate) async fn retry_configured_finalization(app: &AppHandle, run_iri: &str) {
    let executor = app.state::<DbExecutor>();
    for attempt in 0..3 {
        let run = run_iri.to_owned();
        let result = executor.write(move |conn| {
            if !crate::owl::is_instance_of(conn, &run, "foundation:SyncRun")
                || crate::core_ontology::data_sync::unique_policy_literal(conn, &run, "foundation:syncRunFinalizationPlan")?.is_none() {
                return Ok(String::new());
            }
            crate::core_ontology::data_sync::finalize_saved_catalog_plan(conn, &run)?;
            Ok(String::new())
        }).await;
        match result {
            Ok(_) => return,
            Err(error) if attempt == 2 || !retryable_finalization_error(&error) => {
                log_backend("error", &format!("[datasync] run finalization failed: {error}"));
                return;
            },
            Err(_) => tokio::time::sleep(std::time::Duration::from_secs(1 << attempt)).await,
        }
    }
}

fn finalization_runs_for_raw(conn: &crate::owl::Connection, raw: &str) -> Result<Vec<(String, i64)>, String> {
    let mut runs = Vec::new();
    let mut cursor = None;
    loop {
        let page = crate::owl::find_entities_with_property_keyset(conn, "foundation:syncRunRawRecord", raw, cursor.as_ref(), 100)
            .map_err(|e| e.to_string())?;
        if page.is_empty() { break; }
        let has_more = page.len() == 100;
        let (iri, tx) = page.last().ok_or("SyncRun backlink cursor missing")?;
        cursor = Some(crate::owl::EntityPropertyCursor { iri: iri.clone(), tx: *tx });
        runs.extend(page.into_iter().filter(|(iri, _)| crate::owl::is_instance_of(conn, iri, "foundation:SyncRun")));
        if !has_more { break; }
    }
    Ok(runs)
}

/// A RAW may be attached to more than one extraction; inspect every backlink.
pub(crate) async fn retry_finalizations_for_raw(app: &AppHandle, raw_iri: &str, source_iri: &str) {
    let executor = app.state::<DbExecutor>();
    for attempt in 0..3 {
        let raw = raw_iri.to_owned();
        let source = source_iri.to_owned();
        let result = executor.read(move |conn| {
            if crate::core_ontology::data_sync::unique_policy_literal(conn, &source, "foundation:dataSourceFinalizationPlan")?.is_none() {
                return Ok("[]".to_string());
            }
            let runs = finalization_runs_for_raw(conn, &raw)?;
            serde_json::to_string(&runs).map_err(|e| e.to_string())
        }).await.and_then(|value| serde_json::from_str::<Vec<(String, i64)>>(&value).map_err(|e| e.to_string()));
        match result {
            Ok(runs) => { for (run, _) in runs { retry_configured_finalization(app, &run).await; } return; }
            Err(error) if attempt == 2 || !retryable_finalization_error(&error) => {
                log_backend("error", &format!("[datasync] cannot find RAW finalizations: {error}"));
                return;
            },
            Err(_) => tokio::time::sleep(std::time::Duration::from_secs(1 << attempt)).await,
        }
    }
}

/// Triggered by `datasync_run` or scheduled extract: performs an HTTP GET
/// against the DataSource endpoint, persists the HTTPResponse via the motor
/// (handled by request_task.rs), and then slices the body here.
// @story foundation:UserStory_1780503991296
// @ac foundation:AcceptanceCriterion_1780782436774
// @ac foundation:AcceptanceCriterion_1780782436808
// @ac foundation:AcceptanceCriterion_1780782436882
pub struct ExtractOutcome {
    pub staged_iris: Vec<String>,
    pub partial_error: Option<String>,
}

pub async fn run_extract_cycle(
    app: &AppHandle,
    data_source_iri: &str,
) -> Result<ExtractOutcome, String> {
    let executor = app.state::<DbExecutor>();

    let config = load_data_source_config(&executor, data_source_iri).await?;
    if config.transport_kind != TRANSPORT_REQUEST {
        return Err(format!(
            "DataSource {} uses transport '{}', not the HTTP request worker",
            data_source_iri, config.transport_kind
        ));
    }

    // Opened before the request so a cycle that dies mid-flight still leaves a
    // record. A run written only on success hides exactly the ones worth seeing.
    let ds_for_run = data_source_iri.to_string();
    let request_digest = crate::core_ontology::data_sync::request_config_digest(
        &config.target_endpoint, &config.item_path, config.external_id_path.as_deref(),
        config.connector_iri.as_deref(), &config.base_url, config.cred_iri.as_deref(),
    )?;
    let run_iri = executor
        .write(move |conn| crate::core_ontology::data_sync::start_sync_run_with_request_digest(conn, &ds_for_run, Some(&request_digest)))
        .await?;

    let body = match perform_extract_request(app, &config).await {
        Ok(b) => b,
        Err(e) => {
            {
                let run = run_iri.clone();
                let reason = e.clone();
                let _ = executor
                    .write(move |conn| {
                        crate::core_ontology::data_sync::finish_sync_run(
                            conn,
                            &run,
                            0,
                            0,
                            Some(&reason),
                        )
                        .map(|_| String::new())
                    })
                    .await?;
            }
            let ds_iri = data_source_iri.to_string();
            let e_clone = e.clone();
            let executor_clone = executor.inner().clone();
            tauri::async_runtime::spawn(async move {
                let _ = executor_clone
                    .write(move |conn| {
                        crate::core_ontology::data_sync::update_datasource_connection(
                            conn,
                            &ds_iri,
                            false,
                            Some(&e_clone),
                        )?;
                        Ok(String::new())
                    })
                    .await;
            });
            return Err(e);
        }
    };

    let items = match extract_items(&body, &config.item_path, config.external_id_path.as_deref()) {
        Ok(items) => items,
        Err(error) => {
            let run = run_iri.clone();
            let reason = error.clone();
            executor.write(move |conn| {
                crate::core_ontology::data_sync::finish_sync_run(conn, &run, 0, 1, Some(&reason))
                    .map(|_| String::new())
            }).await?;
            return Err(error);
        }
    };

    let mut staged_iris = Vec::new();
    let mut failed_count = 0usize;
    for (i, item_json) in items.iter().enumerate() {
        let external_id = extract_external_id(item_json, config.external_id_path.as_deref());
        let identity_missing = external_id.is_none() && config.external_id_path.as_deref().is_some_and(|path| !path.trim().is_empty());
        if identity_missing {
            log_backend("error", &format!("[request_worker] DataSource {} item {} has no valid external identity at configured path", data_source_iri, i));
        }
        let source_ref = format!("extract:{}:{}", data_source_iri, i);

        let result = stage_raw_record(
            &executor,
            StagingInput {
                data_source_iri,
                sync_run_iri: Some(&run_iri),
                payload: serde_json::to_vec(item_json).unwrap_or_default(),
                external_id,
                source_ref,
                failure_reason: identity_missing.then(|| "configured_external_identity_missing_or_invalid".to_string()),
            },
        )
        .await;

        match result {
            Ok(iri) => {
                staged_iris.push(iri);
                if identity_missing { failed_count += 1; }
            },
            Err(e) => {
                failed_count += 1;
                log_backend(
                    "error",
                    &format!("[request_worker] staging item {} failed: {}", i, e),
                );
            }
        }
    }

    let extraction_error = partial_extraction_error(failed_count);

    {
        let run = run_iri.clone();
        let staged = staged_iris.len();
        let failed = failed_count;
        let run_error = extraction_error.clone();
        let source = data_source_iri.to_string();
        let extraction_item_path = config.item_path.clone();
        let endpoint = config.target_endpoint.clone();
        let external_id_path = config.external_id_path.clone();
        let connector = config.connector_iri.clone();
        let base_url = config.base_url.clone();
        let credential = config.cred_iri.clone();
        // A collection proof requires an explicitly configured pointer to an
        // array, not merely an HTTP 200 JSON object or scalar.
        let valid_collection = serde_json::from_str::<serde_json::Value>(&body).ok()
                .and_then(|value| value.pointer(&config.item_path).map(serde_json::Value::is_array))
                .unwrap_or(false);
        executor
            .write(move |conn| {
                crate::core_ontology::data_sync::finish_sync_run(conn, &run, staged, failed, run_error.as_deref())?;
                // A successful request alone is not proof of a complete API
                // collection. Only an explicitly configured single-response
                // source can establish this proof; missing configuration fails closed.
                let snap_complete = crate::core_ontology::data_sync::unique_policy_literal(conn, &run, "foundation:syncRunSingleResponseComplete")
                    .map_err(|error| error.to_string())?.as_deref() == Some("true");
                if !snap_complete { return Ok(String::new()); }
                let single_complete = crate::core_ontology::data_sync::unique_policy_literal(conn, &source, "foundation:dataSourceSingleResponseComplete")
                    .map_err(|error| error.to_string())?.as_deref() == Some("true");
                let snap_path = crate::core_ontology::data_sync::unique_policy_literal(conn, &run, "foundation:syncRunItemPath")
                    .map_err(|error| error.to_string())?;
                let current_path = crate::core_ontology::data_sync::unique_policy_literal(conn, &source, "foundation:itemPath")
                    .map_err(|error| error.to_string())?;
                let literal = crate::core_ontology::data_sync::unique_policy_literal;
                let iri = crate::core_ontology::data_sync::unique_policy_iri;
                let config_unchanged = if single_complete && snap_complete { literal(conn, &source, "foundation:targetEndpoint")?.unwrap_or_default() == endpoint
                    && literal(conn, &source, "foundation:dataSourceExternalIdPath")? == external_id_path
                    && iri(conn, &source, "foundation:usesConnector")? == connector
                    && match connector.as_deref() {
                        Some(c) => literal(conn, c, "foundation:baseUrl")?.unwrap_or_default() == base_url
                            && iri(conn, c, "foundation:hasCredential")? == credential,
                        None => base_url.is_empty() && credential.is_none(),
                    } } else { false };
                if single_complete && snap_complete && config_unchanged && snap_path.as_deref() == Some(extraction_item_path.as_str())
                    && current_path.unwrap_or_default() == extraction_item_path && valid_collection && staged > 0 && failed == 0 && run_error.is_none() {
                    crate::owl::Individual::new(&run).add_property(conn, "foundation:syncRunExtractionComplete", vec![crate::owl::Object::Boolean(true)], "data_sync")
                        .map_err(|error| format!("SyncRun {run}: failed to record complete extraction: {error}"))?;
                }
                Ok(String::new())
            })
            .await?;
    }

    retry_configured_finalization(app, &run_iri).await;

    let ds_iri = data_source_iri.to_string();
    executor
        .write(move |conn| {
            crate::core_ontology::data_sync::update_datasource_connection(
                conn, &ds_iri, true, None,
            )?;
            Ok(String::new())
        })
        .await?;

    Ok(ExtractOutcome { staged_iris, partial_error: extraction_error })
}

fn partial_extraction_error(failed_count: usize) -> Option<String> {
    (failed_count > 0).then(|| format!("Extraction incomplete: {failed_count} item(s) failed identity validation or persistence"))
}

async fn perform_extract_request(
    app: &AppHandle,
    config: &DataSourceConfig,
) -> Result<String, String> {
    let url = if config.target_endpoint.starts_with("http") {
        config.target_endpoint.clone()
    } else {
        format!(
            "{}{}",
            config.base_url.trim_end_matches('/'),
            config.target_endpoint
        )
    };

    let client = reqwest::Client::new();
    let mut req = client.get(&url);

    if let Some(cred_iri) = &config.cred_iri {
        req = apply_credential_to_request(app, req, cred_iri).await?;
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {}", e))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("Extract returned HTTP {}", status.as_u16()));
    }

    resp.text()
        .await
        .map_err(|e| format!("Failed to read response body: {}", e))
}

async fn apply_credential_to_request(
    app: &AppHandle,
    mut req: reqwest::RequestBuilder,
    cred_iri: &str,
) -> Result<reqwest::RequestBuilder, String> {
    let executor = app.state::<DbExecutor>();
    let cred_iri_clone = cred_iri.to_string();

    let (cred_type, cred_value, cred_username) = executor
        .read(move |conn| {
            let cred_type = crate::owl::get_iri_property(conn, &cred_iri_clone, "rdf:type")
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let cred_value = crate::owl::get_literal_property(
                conn,
                &cred_iri_clone,
                "foundation:credentialValue",
            )
            .map_err(|e| e.to_string())?;
            let cred_username = crate::owl::get_literal_property(
                conn,
                &cred_iri_clone,
                "foundation:credentialUsername",
            )
            .map_err(|e| e.to_string())?;
            Ok((cred_type, cred_value, cred_username))
        })
        .await?;

    match cred_type.as_str() {
        "foundation:APIKey" | "foundation:TokenCredential" => {
            if let Some(token) = cred_value {
                req = req.bearer_auth(token);
            }
        }
        "foundation:UsernamePasswordCredential" => {
            let user = cred_username.ok_or("Missing username on credential")?;
            let pass = cred_value.unwrap_or_default();
            req = req.basic_auth(user, Some(pass));
        }
        _ => {}
    }

    Ok(req)
}

/// Extracts the array of items from the response body using the `item_path` JSON pointer.
///
/// - Empty path: the body itself must be a JSON array.
/// - `/some/path`: uses JSON pointer to locate the array.
///
/// Non-array values are wrapped in a single-item vec.
fn extract_items(body: &str, item_path: &str, external_id_path: Option<&str>) -> Result<Vec<serde_json::Value>, String> {
    let parsed: serde_json::Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(error) if !item_path.is_empty() || external_id_path.is_some_and(|path| !path.trim().is_empty()) => {
            return Err(format!("Invalid JSON response for configured item or identity path: {error}"));
        }
        Err(_) => return Ok(vec![serde_json::Value::String(body.to_string())]),
    };
    let target = if item_path.is_empty() {
        &parsed
    } else {
        parsed.pointer(item_path).ok_or_else(|| format!("Configured item path {item_path} was not found"))?
    };
    Ok(match target {
        serde_json::Value::Array(arr) => arr.clone(),
        other => vec![other.clone()],
    })
}

/// Attempts to extract a stable external identifier from a JSON item.
/// Tries common id field names in order.
fn extract_external_id(item: &serde_json::Value, configured_path: Option<&str>) -> Option<String> {
    if let Some(path) = configured_path.filter(|path| !path.trim().is_empty()) {
        let value = path.split('.').try_fold(item, |current, key| current.get(key));
        return value.and_then(|value| match value {
            serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
    }
    for key in &[
        "id",
        "ID",
        "uuid",
        "key",
        "externalId",
        "external_id",
        "uid",
    ] {
        if let Some(v) = item.get(key) {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => continue,
            };
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

#[cfg(test)]
mod external_id_path_tests {
    use super::{extract_external_id, extract_items, partial_extraction_error};

    #[test]
    fn configured_nested_path_and_default_identity() {
        let item = serde_json::json!({"server": {"name": "example"}, "id": 42});
        assert_eq!(extract_external_id(&item, Some("server.name")).as_deref(), Some("example"));
        assert_eq!(extract_external_id(&item, None).as_deref(), Some("42"));
        assert_eq!(extract_external_id(&item, Some("server.missing")), None);
    }

    #[test]
    fn configured_json_paths_reject_invalid_or_missing_data_but_plain_text_remains_supported() {
        assert_eq!(extract_items("hello", "", None).unwrap(), vec![serde_json::json!("hello")]);
        assert!(extract_items("hello", "/items", None).is_err());
        assert!(extract_items("hello", "", Some("server.name")).is_err());
        assert!(extract_items("{}", "/items", None).is_err());
        assert_eq!(extract_items("{\"items\":[1,2]}", "/items", None).unwrap().len(), 2);
    }

    #[test]
    fn only_database_contention_is_retried_immediately() {
        assert!(super::retryable_finalization_error("database is locked"));
        assert!(super::retryable_finalization_error("SQLITE_BUSY"));
        assert!(!super::retryable_finalization_error("catalog scope missing or ambiguous"));
    }

    #[test]
    fn raw_run_lookup_preserves_multiple_rdf_types() {
        use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
        let mut conn = setup_test_db();
        store::assert_triples(&mut conn, &[
            Triple::new("test:run", "rdf:type", Object::Iri("aaa:Other".into())),
            Triple::new("test:run", "rdf:type", Object::Iri("foundation:SyncRun".into())),
            Triple::new("test:run", "foundation:syncRunRawRecord", Object::Iri("test:raw".into())),
        ], "test").unwrap();
        let runs = super::finalization_runs_for_raw(&conn, "test:raw").unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].0, "test:run");
    }

    #[test]
    fn startup_pages_runs_and_checks_literal_completion_policy() {
        use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
        let mut conn = setup_test_db();
        let mut facts = Vec::new();
        for i in 0..101 {
            let iri = format!("test:run_{i:03}");
            facts.push(Triple::new(&iri, "rdf:type", Object::Iri("foundation:SyncRun".into())));
            if i == 100 {
                facts.push(Triple::new(&iri, "foundation:hasStatus", Object::Iri("foundation:Completed".into())));
                facts.push(Triple::new(&iri, "foundation:syncRunSingleResponseComplete", Object::Boolean(true)));
                facts.push(Triple::new(&iri, "foundation:syncRunFinalizationPlan", Object::Literal {
                    value: "{}".into(), datatype: Some("xsd:string".into()), language: None,
                }));
            }
        }
        store::assert_triples(&mut conn, &facts, "test").unwrap();
        let first = super::finalization_candidates_page(&conn, None).unwrap();
        assert_eq!(first.len(), 100);
        assert!(first.iter().all(|(_, _, enabled)| !enabled));
        let (iri, tx, _) = first.last().unwrap();
        let cursor = crate::owl::EntityPropertyCursor { iri: iri.clone(), tx: *tx };
        let second = super::finalization_candidates_page(&conn, Some(&cursor)).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].0, "test:run_100");
        assert!(second[0].2);
    }

    #[test]
    fn partial_extraction_is_never_successful() {
        assert_eq!(partial_extraction_error(0), None);
        assert!(partial_extraction_error(1).unwrap().contains("1 item"));
    }
}
