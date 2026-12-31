mod automatic_transform;
mod whatsapp_direct;
pub(crate) mod whatsapp_titles;
use automatic_transform::{AutomaticSources, Decision, Readiness, SourceCheck, Trigger};
use crate::whatsapp_official_ingress::recovery as wa_recovery;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::ai::functions::ToolResult;
use crate::owl::Connection;

pub(crate) fn automatic_source_allows_transform(
    conn: &Connection,
    source: &str,
    automation: &str,
) -> Result<bool, String> {
    Ok(matches!(
        automatic_transform::readiness(conn, source)?,
        Readiness::Ready(config) if config.automation == automation
    ))
}

fn tool_result(result: Result<Value, String>) -> ToolResult {
    match result {
        Ok(value) => ToolResult {
            success: true,
            result: Some(value),
            error: None,
            concept: None,
        },
        Err(error) => ToolResult {
            success: false,
            result: None,
            error: Some(error),
            concept: None,
        },
    }
}

fn data_sync_transform_dry_run_context(
    raw_record_iri: &str,
) -> crate::process_automation::executor::ExecutionContext {
    let mut context = crate::process_automation::executor::ExecutionContext::new();
    context.insert("dryRun".to_string(), "true".to_string());
    context.insert("inputIRIs".to_string(), raw_record_iri.to_string());
    context
}

pub fn datasync_status(conn: &Connection, args: &Value) -> ToolResult {
    let result = if let Some(data_source_iri) = args["data_source_iri"].as_str() {
        crate::core_ontology::data_sync::get_data_source_status(conn, data_source_iri)
            .and_then(|summary| serde_json::to_value(summary).map_err(|e| e.to_string()))
    } else {
        let limit = args["limit"].as_i64().unwrap_or(50).max(1);
        let cursor = match args.get("cursor").filter(|value| !value.is_null()) {
            Some(value) => match serde_json::from_value::<
                crate::core_ontology::data_sync::EntityPageCursor,
            >(value.clone())
            {
                Ok(cursor) if cursor.tx > 0 && !cursor.iri.is_empty() => Some(cursor),
                _ => return tool_result(Err("Invalid data source cursor".into())),
            },
            None if args.get("after_tx").is_some_and(|value| !value.is_null()) => {
                return tool_result(Err("Use the complete next_cursor as cursor".into()))
            }
            None => None,
        };
        crate::core_ontology::data_sync::list_data_source_statuses(conn, limit, cursor).map(
            |page| {
                serde_json::json!({
                    "items": page.items,
                    "next_cursor": page.next_cursor,
                    "has_more": page.has_more,
                })
            },
        )
    };

    tool_result(result)
}

pub fn datasync_list_raw(conn: &Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1780503991532
    // @ac foundation:AcceptanceCriterion_1780782436915
    // @ac foundation:AcceptanceCriterion_1780782436948
    let ds_iri = match args["data_source_iri"].as_str() {
        Some(s) if !s.is_empty() => s,
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("data_source_iri is required".to_string()),
                concept: None,
            }
        }
    };
    let status_filter = args["transform_status"].as_str();
    let limit = args["limit"].as_i64().unwrap_or(50).clamp(1, 200) as usize;
    let snapshot_tx = args["snapshot_tx"].as_i64();
    let after_tx = args["after_tx"].as_i64();
    // Public callers see the complete Pending queue unless automation opts in
    // to the eligible-only scan. This keeps inspection/UI semantics truthful.
    let include_unsupported = args["include_unsupported"].as_bool().unwrap_or(true);
    let scan_budget = limit.saturating_mul(20).max(limit);
    let mut scanned = 0usize;
    let mut pinned_snapshot = snapshot_tx;
    let mut cursor = after_tx;
    let mut records = Vec::new();
    let mut counts_by_status = std::collections::HashMap::new();
    let mut has_more = false;
    loop {
        let remaining = limit.saturating_sub(records.len());
        if remaining == 0 || scanned >= scan_budget {
            break;
        }
        // Keep every scan page no larger than the number of result slots left,
        // so filtering never skips eligible records at the end of a page.
        let page_limit = remaining.min(scan_budget.saturating_sub(scanned)).max(1);
        let page = match crate::core_ontology::data_sync::list_raw_records(
            conn,
            ds_iri,
            status_filter,
            page_limit as i64,
            pinned_snapshot,
            cursor,
        ) {
            Ok(page) => page,
            Err(error) => return tool_result(Err(error)),
        };
        pinned_snapshot = Some(page.snapshot_tx);
        if counts_by_status.is_empty() {
            counts_by_status = page.counts_by_status.clone();
        }
        scanned = scanned.saturating_add(page.records.len());
        cursor = page.next_cursor;
        has_more = page.has_more;
        let unsupported_pending = page.unsupported_pending;
        for record in page.records {
            let is_unsupported_pending = record.transform_status == "foundation:Pending"
                && unsupported_pending.contains(&record.iri);
            if include_unsupported || !is_unsupported_pending {
                records.push(record);
            }
        }
        if !has_more || records.len() >= limit || scanned >= scan_budget {
            break;
        }
    }
    let include_outcome = args["include_outcome"].as_bool().unwrap_or(false);
    let records_json: Vec<Value> = records
        .iter()
        .map(|record| {
            let mut item = serde_json::json!({
                "iri": record.iri,
                "external_id": record.external_id,
                "received_at": record.received_at,
                "transform_status": record.transform_status,
                "retry_count": record.retry_count,
            });
            if include_outcome {
                item["transform_reason"] = serde_json::json!(record.transform_reason);
                item["raw_source_ref"] = serde_json::json!(record.raw_source_ref);
            }
            item
        })
        .collect();
    tool_result(Ok(serde_json::json!({
        "items": records_json,
        "next_cursor": cursor,
        "has_more": has_more,
        "counts_by_status": counts_by_status,
        "snapshot_tx": pinned_snapshot,
    })))
}

pub fn datasync_inspect_raw(conn: &Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1780503991532
    // @ac foundation:AcceptanceCriterion_1780782436948
    let raw_iri = match args["raw_record_iri"].as_str() {
        Some(s) if !s.is_empty() => s,
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("raw_record_iri is required".to_string()),
                concept: None,
            }
        }
    };

    match crate::core_ontology::data_sync::inspect_raw_record(conn, raw_iri) {
        Ok(detail) => ToolResult {
            success: true,
            result: Some(serde_json::json!({
                "iri": detail.iri,
                "data_source_iri": detail.data_source_iri,
                "external_id": detail.external_id,
                "transform_status": detail.transform_status,
                "received_at": detail.received_at,
                "retry_count": detail.retry_count,
                "raw_source_ref": detail.raw_source_ref,
                "raw_payload": detail.raw_payload,
                "transform_error": detail.transform_error,
            })),
            error: None,
            concept: None,
        },
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e),
            concept: None,
        },
    }
}

/// Resolve an already imported item within a single DataSource's SyncRecord namespace.
pub fn datasync_lookup_sync_target(conn: &Connection, args: &Value) -> ToolResult {
    let data_source_iri = match args["data_source_iri"].as_str().filter(|value| !value.is_empty()) {
        Some(value) => value,
        None => return tool_result(Err("data_source_iri is required".into())),
    };
    let external_id = match args["external_id"].as_str().filter(|value| !value.is_empty()) {
        Some(value) => value,
        None => return tool_result(Err("external_id is required".into())),
    };
    match crate::core_ontology::data_sync::lookup_sync_record_target(conn, data_source_iri, external_id) {
        Ok(target) => tool_result(Ok(serde_json::json!({
            "found": target.is_some(),
            "entity_iri": target,
        }))),
        Err(error) => tool_result(Err(error)),
    }
}

/// The name is retained for existing MCP callers. The transform supplies
/// the outcome explicitly, independently of the human-readable reason.
pub fn datasync_mark_raw_error(conn: &mut Connection, args: &Value) -> ToolResult {
    use crate::core_ontology::data_sync::raw_outcome::{self, Outcome, Reconcile};
    tool_result((|| {
        let required = |key: &str| args[key].as_str().map(str::trim)
            .filter(|v| !v.is_empty()).ok_or_else(|| format!("{key} is required"));
        let source = required("data_source_iri")?;
        let raw = required("raw_record_iri")?;
        let reason = required("reason")?;
        if reason.len() > 512 { return Err("reason must be at most 512 bytes".into()); }
        let outcome = if args["outcome"].is_null() {
            Outcome::Error
        } else {
            serde_json::from_value::<Outcome>(args["outcome"].clone())
                .map_err(|_| "outcome must be error, deferred or ignored")?
        };
        if args.get("dry_run").is_some() || args.get("snapshot_tx").is_some() {
            return Err("Pass dry_run and snapshot_tx inside reconcile".into());
        }
        if args["reconcile"].get("attempts").is_some() {
            if args["outcome"].is_null() { return Err("An explicit review outcome is required".into()); }
            let review = serde_json::from_value(args["reconcile"].clone())
                .map_err(|_| "Invalid workflow review")?;
            return crate::core_ontology::data_sync::attempt_review::reconcile(
                conn, source, raw, reason, outcome, review,
            );
        }
        let review = serde_json::from_value::<Option<Reconcile>>(args["reconcile"].clone())
            .map_err(|_| "reconcile requires snapshot_tx and dry_run")?;
        let receipt = raw_outcome::record(conn, source, raw, reason, outcome, review)?;
        Ok(serde_json::json!({"marked":receipt.marked,"would_change":receipt.would_change}))
    })())
}

/// Requeue only retryable dependency errors from one source.
pub fn datasync_requeue_deferred(conn: &mut Connection, args: &Value) -> ToolResult {
    let data_source_iri = match args["data_source_iri"].as_str().filter(|value| !value.is_empty()) {
        Some(value) => value.to_string(),
        None => return tool_result(Err("data_source_iri is required".into())),
    };
    let result = (|| -> Result<usize, String> {
        let records = crate::core_ontology::data_sync::error_records_of_source(conn, &data_source_iri)?;
        let mut requeued = 0usize;
        for raw_iri in records {
            let changed = crate::owl::with_transaction(conn, |conn| {
                let detail = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_iri)?;
                if detail.data_source_iri.as_deref() != Some(data_source_iri.as_str())
                    || detail.transform_status.as_deref() != Some(crate::core_ontology::data_sync::STATUS_ERROR)
                    || detail.raw_source_ref.as_deref() == Some(wa_recovery::RECOVERY_RAW_SOURCE)
                    || !detail.transform_error.as_deref().is_some_and(|r| r.starts_with("deferred_dependency:"))
                {
                    return Ok(false);
                }
                if !crate::core_ontology::data_sync::attempts::retry_allowed(conn, &data_source_iri, &raw_iri)? {
                    return Ok(false);
                }
                requeue_raw_for_retry(conn, &raw_iri)?;
                Ok(true)
            })?;
            requeued += usize::from(changed);
        }
        Ok(requeued)
    })();
    tool_result(result.map(|requeued| serde_json::json!({"requeued_count": requeued})))
}

pub async fn datasync_create_source_tool(args: &Value, app: Option<&AppHandle>) -> ToolResult {
    let app = match app {
        Some(a) => a,
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("AppHandle required for datasync_create_source".to_string()),
                concept: None,
            }
        }
    };

    let connector_iri = match args["connector_iri"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("connector_iri is required".to_string()),
                concept: None,
            }
        }
    };
    let sync_namespace = match args["sync_namespace"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("sync_namespace is required".to_string()),
                concept: None,
            }
        }
    };
    let sync_schedule = match args["sync_schedule"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("sync_schedule is required".to_string()),
                concept: None,
            }
        }
    };
    let label = match args["label"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("label is required".to_string()),
                concept: None,
            }
        }
    };
    let target_endpoint = args["target_endpoint"].as_str().unwrap_or("").to_string();
    let item_path = args["item_path"].as_str().unwrap_or("").to_string();
    let external_id_path = args["external_id_path"].as_str().filter(|s| !s.trim().is_empty()).map(str::to_string);
    let transform_script = args["transform_script"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let executor = app.state::<crate::owl::DbExecutor>();

    match crate::data_sync::source::create_data_source(
        &executor,
        crate::data_sync::source::CreateDataSourceParams {
            connector_iri,
            sync_namespace,
            sync_schedule,
            target_endpoint,
            item_path,
            external_id_path,
            label,
            transform_script,
        },
    )
    .await
    {
        Ok(ds_iri) => {
            let status = executor
                .read({
                    let ds_iri_clone = ds_iri.clone();
                    move |conn| {
                        crate::owl::get_iri_property(conn, &ds_iri_clone, "foundation:hasStatus")
                            .map_err(|e| e.to_string())
                    }
                })
                .await
                .ok()
                .flatten()
                .unwrap_or_default();

            ToolResult {
                success: true,
                result: Some(serde_json::json!({
                    "data_source_iri": ds_iri,
                    "status": status,
                })),
                error: None,
                concept: None,
            }
        }
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e),
            concept: None,
        },
    }
}

/// Finalize only the policy recorded on this run, once all members are ready.
pub async fn datasync_finalize_run_tool(args: &Value, app: Option<&AppHandle>) -> ToolResult {
    let Some(run) = args.get("sync_run_iri").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return tool_result(Err("sync_run_iri is required".into()));
    };
    let Some(app) = app else { return tool_result(Err("AppHandle required".into())); };
    let run = run.to_owned();
    let executor = app.state::<crate::owl::DbExecutor>();
    let result = executor.write(move |conn| {
        use crate::core_ontology::data_sync::{finalize_saved_catalog_plan, SyncRunFinalizationOutcome};
        let status = match finalize_saved_catalog_plan(conn, &run)? {
            SyncRunFinalizationOutcome::NotReady => "not_ready",
            SyncRunFinalizationOutcome::AlreadyFinalized => "already_finalized",
            SyncRunFinalizationOutcome::Finalized => "finalized",
        };
        Ok(status.to_owned())
    }).await;
    tool_result(result.map(|status| serde_json::json!({"status": status})))
}

pub async fn datasync_run_tool(args: &Value, app: Option<&AppHandle>) -> ToolResult {
    let app = match app {
        Some(a) => a,
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("AppHandle required".to_string()),
                concept: None,
            }
        }
    };

    let ds_iri = match args["data_source_iri"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("data_source_iri is required".to_string()),
                concept: None,
            }
        }
    };
    let run_transform = args["run_transform"].as_bool().unwrap_or(false);

    match crate::data_sync::request_worker::run_extract_cycle(app, &ds_iri).await {
        Ok(outcome) => {
            let staged = outcome.staged_iris;
            let transform_result = if run_transform && outcome.partial_error.is_none() {
                trigger_transform_automation(app, &ds_iri).await
            } else {
                None
            };

            ToolResult {
                success: outcome.partial_error.is_none(),
                result: Some(serde_json::json!({
                    "staged_count": staged.len(),
                    "staged_iris_sample": staged.iter().take(50).collect::<Vec<_>>(),
                    "transform_triggered": transform_result.is_some(),
                    "transform_result": transform_result,
                })),
                error: outcome.partial_error,
                concept: None,
            }
        }
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e),
            concept: None,
        },
    }
}

/// Lists SyncRuns, newest first, optionally narrowed to one source and one outcome.
///
/// This is the "did yesterday's sync work?" question. Answering it from the raw
/// records alone is impossible: they carry the state of each item, never the shape
/// of the pass that produced them, so a cycle that fetched nothing and a cycle that
/// never ran look identical.
pub fn datasync_list_runs(conn: &Connection, args: &Value) -> ToolResult {
    let ds_filter = args["data_source_iri"].as_str().filter(|s| !s.is_empty());
    let status_filter = args["status"].as_str().filter(|s| !s.is_empty());
    let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 200) as usize;
    tool_result(
        crate::core_ontology::data_sync::list_sync_runs(conn, ds_filter, status_filter, limit)
            .map(|runs| serde_json::json!({ "count": runs.len(), "runs": runs })),
    )
}

/// Retry Error records only. Pending belongs to the scheduler and Ignored is terminal.
pub async fn datasync_retry_transform_tool(args: &Value, app: Option<&AppHandle>) -> ToolResult {
    // @story foundation:UserStory_1780503991532
    // @ac foundation:AcceptanceCriterion_1780782436979
    // @ac foundation:AcceptanceCriterion_1780782437021
    // @ac foundation:AcceptanceCriterion_1780782437058
    let app = match app {
        Some(a) => a,
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("AppHandle required".to_string()),
                concept: None,
            }
        }
    };

    let ds_arg = args["data_source_iri"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let explicit: Vec<String> = args["raw_record_iris"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();

    let executor = app.state::<crate::owl::DbExecutor>();

    // Two modes: named records (validated one by one, so a bad IRI is reported
    // instead of silently doing nothing) or every Error record of one source.
    let named = !explicit.is_empty();
    if !named && ds_arg.is_none() {
        return ToolResult {
            success: false,
            result: None,
            error: Some("pass raw_record_iris to retry specific records, or data_source_iri to retry every Error record of a source".to_string()),
            concept: None,
        };
    }
    let requested_source = ds_arg.clone();
    let resolved = executor
        .read(move |conn| {
            let records = if named {
                explicit
            } else {
                crate::core_ontology::data_sync::error_records_of_source(
                    conn,
                    requested_source.as_deref().ok_or("Missing retry source")?,
                )?
            };
            let mut retryable = Vec::new();
            let mut skipped = Vec::new();
            for iri in records {
                match retry_lane(conn, &iri, named, requested_source.as_deref()) {
                    Ok(route) => retryable.push((iri, route)),
                    Err(reason) => skipped.push(serde_json::json!({"iri":iri, "reason":reason})),
                }
            }
            Ok::<_, String>((retryable, skipped))
        })
        .await;
    let (retryable, skipped) = match resolved {
        Ok(v) => v,
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(e),
                concept: None,
            }
        }
    };

    let mut count = 0usize;
    let mut write_failures = 0usize;
    let mut sources = std::collections::BTreeSet::new();
    let mut ordinary = std::collections::BTreeSet::new();
    let mut selected = Vec::new();
    for (raw, lane) in retryable {
        let expected = lane.clone();
        let iri = raw.clone();
        let requested_source = ds_arg.clone();
        let result = executor
            .write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    if retry_lane(conn, &iri, named, requested_source.as_deref())? != expected {
                        return Err("RAW changed retry scope".to_owned());
                    }
                    requeue_raw_for_retry(conn, &iri)
                })
            })
            .await;
        if result.is_err() {
            write_failures += 1;
            continue;
        }
        count += 1;
        match lane {
            RetryLane::Ordinary(source) => {
                sources.insert(source.clone());
                ordinary.insert(source);
            }
            RetryLane::History(source) => {
                sources.insert(source.clone());
                selected.push((source, raw));
            }
        }
    }
    let mut triggered = 0usize;
    for (source, iri) in selected {
        if trigger_transform_automation_for_raws(app, &source, vec![iri])
            .await
            .is_some()
        {
            triggered += 1;
        }
    }
    for ds_iri in &ordinary {
        if trigger_transform_automation(app, ds_iri).await.is_some() {
            triggered += 1;
        }
    }

    ToolResult {
        success: write_failures == 0,
        result: Some(serde_json::json!({
            "reset_count": count,
            "write_failures": write_failures,
            "skipped": skipped,
            "data_sources": sources,
            "transform_triggered": triggered > 0,
        })),
        error: (write_failures > 0).then(|| "One or more retry writes failed".to_string()),
        concept: None,
    }
}

// @ac foundation:AcceptanceCriterion_1798319939894
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RetryLane {
    Ordinary(String),
    History(String),
}

pub(crate) fn retry_lane(
    conn: &Connection,
    raw: &str,
    named: bool,
    expected: Option<&str>,
) -> Result<RetryLane, String> {
    let ds = crate::core_ontology::data_sync::validate_retryable(conn, raw)?;
    let origin = crate::owl::get_literal_property(conn, raw, "foundation:rawSourceRef")
        .map_err(|e| e.to_string())?;
    if origin.as_deref() != Some(wa_recovery::RECOVERY_RAW_SOURCE) {
        return Ok(RetryLane::Ordinary(ds));
    }
    if !named || expected.is_some_and(|source| source != ds) {
        return Err("Explicit history requires its authorized page".into());
    }
    wa_recovery::authorized_chat(conn, &ds, raw)?;
    Ok(RetryLane::History(ds))
}

pub(crate) fn requeue_raw_for_retry(conn: &mut Connection, raw_iri: &str) -> Result<String, String> {
    crate::core_ontology::data_sync::validate_retryable(conn, raw_iri)?;
    Individual::clear_property(conn, raw_iri, "foundation:rawNextRetryAt", "data_sync")
        .map_err(|error| error.to_string())?;
    // A record heading back to Pending carries no verdict yet — leaving the
    // old error behind makes a queued record read as still-failed.
    Individual::clear_property(conn, raw_iri, "foundation:transformError", "data_sync")
        .map_err(|error| error.to_string())?;
    Individual::new(raw_iri)
        .add_property(
            conn,
            "foundation:hasStatus",
            vec![crate::owl::Object::Iri("foundation:Pending".to_string())],
            "data_sync",
        )
        .map_err(|error| error.to_string())?;
    Ok(String::new())
}

pub async fn trigger_transform(app: &AppHandle, ds_iri: &str) -> bool {
    trigger_transform_automation(app, ds_iri).await.is_some()
}

pub(crate) fn transform_failure_reason(error: Option<&str>) -> &'static str {
    let detail = error.unwrap_or("").to_ascii_lowercase();
    if detail.contains("datasync_identity_conflict") {
        "datasync_identity_conflict"
    } else if detail.contains("timeout") || detail.contains("timed out") {
        "transform_execution_timeout"
    } else if detail.contains("not found") {
        "transform_execution_not_found"
    } else {
        "transform_execution_failed"
    }
}

// @ac foundation:AcceptanceCriterion_1798398227034
// @ac foundation:AcceptanceCriterion_1798398227054
async fn trigger_automatic_checked(app: &AppHandle, ds_iri: &str, trigger: Trigger) -> Result<bool, String> {
    let sources = app.try_state::<AutomaticSources>().ok_or("DataSync scheduler is not initialized")?;
    let check = sources.track(ds_iri);
    let mut previous = check.previous.lock().await;
    if trigger == Trigger::ConfigurationChanged {
        // A commit during this check can queue another pass. Both see the
        // latest durable configuration after taking the per-source lock.
        check.begin_wake();
    }
    let db = app.state::<crate::owl::DbExecutor>();
    let source = ds_iri.to_string();
    let readiness = db.read(move |conn| {
        crate::owl::with_read_snapshot(conn, |conn, _| automatic_transform::readiness(conn, &source))
    }).await?;
    let decision = automatic_transform::decide(previous.as_ref(), &readiness, trigger);
    if let Decision::Report(issue) = decision {
        crate::commands::log_backend(
            "error",
            &format!("[datasync] DataSource {ds_iri}: {}. Automatic transform is waiting for configuration.", issue.action()),
        );
    }
    let resume_history = matches!(
        &readiness,
        Readiness::Ready(config) if config.integrated_library
    ) && !matches!(trigger, Trigger::Event);
    if decision == Decision::Run
        && trigger_transform_automation_inner(app, ds_iri, None, TransformOrigin::Automatic).await.is_none()
    {
        return Err(format!("DataSource {ds_iri}: transform admission changed"));
    }
    SourceCheck::remember(&mut previous, readiness, &decision, trigger);
    if decision != Decision::Run {
        return Ok(false);
    }
    if resume_history {
        let source = ds_iri.to_owned();
        let is_wa = db.read(move |conn| {
            crate::owl::get_literal_property(conn, &source, "foundation:integratedLibraryProvider")
                .map(|v| v.as_deref() == Some("whatsapp")).map_err(|e| e.to_string())
        }).await?;
        if is_wa {
            for page in wa_recovery::resume_pages(&db, ds_iri).await? {
                trigger_transform_automation_inner(app, ds_iri, Some(page), TransformOrigin::Automatic).await;
            }
        }
    }
    Ok(true)
}

async fn resume_automatic_transform(app: &AppHandle, source: String, trigger: Trigger) {
    if let Err(error) = trigger_automatic_checked(app, &source, trigger).await {
        crate::commands::log_backend("error", &format!("[datasync] DataSource {source}: automatic transform check failed: {error}"));
        schedule_datasync_retry(app.clone(), source, std::time::Duration::from_secs(60));
    }
}

pub(crate) fn notify_datasync_configuration_changed(app: &AppHandle, source: &str, predicates: &[String]) {
    let Some(sources) = app.try_state::<AutomaticSources>() else { return };
    if sources.changed(source, predicates) {
        let app = app.clone();
        let source = source.to_owned();
        tauri::async_runtime::spawn(async move {
            resume_automatic_transform(&app, source, Trigger::ConfigurationChanged).await;
        });
    }
}

pub async fn trigger_transform_after_event(app: &AppHandle, ds_iri: &str) -> bool {
    trigger_automatic_checked(app, ds_iri, Trigger::Event).await.unwrap_or(false)
}

/// Trigger a completed extraction only when the DataSource requests that mode.
pub async fn trigger_transform_after_extract(app: &AppHandle, ds_iri: &str) -> bool {
    trigger_automatic_checked(app, ds_iri, Trigger::Extraction).await.unwrap_or(false)
}

/// Resume due DataSync work after startup and while the app remains open.
/// Sources still opt in through their configured trigger mode.
pub fn start_datasync_retry_scheduler(app: AppHandle) {
    app.manage(AutomaticSources::default());
    tauri::async_runtime::spawn(async move {
        loop {
            let executor = app.state::<crate::owl::DbExecutor>();
            let sources = executor.read(|conn| {
                let mut offset = 0;
                let mut result = Vec::new();
                loop {
                    let page = crate::core_ontology::data_sync::list_data_sources(conn, 100, offset)?;
                    result.extend(page.sources.into_iter().map(|source| source.iri));
                    if !page.has_more { break; }
                    offset += 100;
                }
                Ok(result)
            }).await;
            match sources {
                Ok(sources) => {
                    for source in sources {
                        resume_automatic_transform(&app, source, Trigger::Resume).await;
                    }
                    break;
                }
                Err(error) => {
                    crate::commands::log_backend("error", &format!("[datasync] retry startup source lookup failed: {error}"));
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                }
            }
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransformOrigin {
    Automatic,
    Explicit,
}

#[derive(Default)]
struct TransformRunGate(
    std::sync::Mutex<std::collections::HashMap<String, Option<TransformOrigin>>>,
);

impl TransformRunGate {
    /// Returns true only to the caller that owns the current run.
    fn request(&self, data_source_iri: &str, origin: TransformOrigin) -> bool {
        let mut active = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(dirty) = active.get_mut(data_source_iri) {
            if *dirty != Some(TransformOrigin::Explicit) {
                *dirty = Some(origin);
            }
            false
        } else {
            active.insert(data_source_iri.to_string(), None);
            true
        }
    }

    /// Acquire without dirtying an active source run. Conversation-scoped
    /// callers wait for the source gate so their RAW allowlist is not widened.
    fn try_request(&self, data_source_iri: &str) -> bool {
        let mut active = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if active.contains_key(data_source_iri) {
            false
        } else {
            active.insert(data_source_iri.to_string(), None);
            true
        }
    }

    /// Preserve the origin of one coalesced follow-up, or release the source.
    fn finish_run(&self, data_source_iri: &str) -> Option<TransformOrigin> {
        let mut active = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let next = active.get_mut(data_source_iri).and_then(Option::take);
        if next.is_none() {
            active.remove(data_source_iri);
        }
        next
    }

    fn live_waiting(&self, source: &str) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(source).is_some_and(Option::is_some)
    }

    fn release(&self, data_source_iri: &str) -> Option<TransformOrigin> {
        let mut active = self.0.lock().unwrap_or_else(|error| error.into_inner());
        active.remove(data_source_iri).flatten()
    }

    fn release_scoped(&self, source: &str, pending: TransformOrigin) -> TransformOrigin {
        self.release(source)
            .filter(|origin| *origin == TransformOrigin::Explicit)
            .unwrap_or(pending)
    }
}

static ACTIVE_TRANSFORMS: std::sync::OnceLock<TransformRunGate> = std::sync::OnceLock::new();

// Replace an existing timer for the same source instead of accumulating tasks.
static DATASYNC_RETRY_TIMERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (tokio::time::Instant, u64, tokio::task::JoinHandle<()>)>>> = std::sync::OnceLock::new();
static DATASYNC_RETRY_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn remove_retry_timer_if_current<T>(
    timers: &mut std::collections::HashMap<String, (tokio::time::Instant, u64, T)>,
    source: &str,
    generation: u64,
) -> bool {
    if timers.get(source).map(|(_, current, _)| *current) != Some(generation) { return false; }
    timers.remove(source);
    true
}

fn schedule_datasync_retry(app: AppHandle, source: String, delay: std::time::Duration) {
    let timers = DATASYNC_RETRY_TIMERS.get_or_init(Default::default);
    let mut timers = timers.lock().unwrap_or_else(|error| error.into_inner());
    let deadline = tokio::time::Instant::now() + delay.max(std::time::Duration::from_secs(1));
    if timers.get(&source).is_some_and(|(existing, _, handle)| !handle.is_finished() && *existing <= deadline) { return; }
    if let Some((_, _, previous)) = timers.remove(&source) { previous.abort(); }
    let generation = DATASYNC_RETRY_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let source_for_task = source.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep_until(deadline).await;
        {
            let timers = DATASYNC_RETRY_TIMERS.get_or_init(Default::default);
            let mut timers = timers.lock().unwrap_or_else(|error| error.into_inner());
            // Remove only our own generation before triggering. A new timer may
            // now be scheduled immediately, without being lost or aborted here.
            if !remove_retry_timer_if_current(&mut timers, &source_for_task, generation) { return; }
        }
        resume_automatic_transform(&app, source_for_task, Trigger::Resume).await;
    });
    timers.insert(source, (deadline, generation, handle));
}

fn schedule_transform_retry(
    app: AppHandle,
    source: String,
    target_raws: Option<Vec<String>>,
    origin: TransformOrigin,
    delay: std::time::Duration,
) {
    if let Some(raws) = target_raws {
        if raws.is_empty() { return; }
        tokio::spawn(async move {
            tokio::time::sleep(delay.max(std::time::Duration::from_secs(1))).await;
            let _ = trigger_transform_automation_inner(&app, &source, Some(raws), origin).await;
        });
    } else {
        schedule_datasync_retry(app, source, delay);
    }
}

#[cfg(test)]
#[test]
fn retry_timer_generation_never_removes_a_replacement() {
    let mut timers = std::collections::HashMap::new();
    let now = tokio::time::Instant::now();
    timers.insert("source".to_string(), (now, 7, ()));
    // Old task awakens after a new generation was installed.
    timers.insert("source".to_string(), (now, 8, ()));
    assert!(!remove_retry_timer_if_current(&mut timers, "source", 7));
    assert_eq!(timers.get("source").map(|entry| entry.1), Some(8));
    assert!(remove_retry_timer_if_current(&mut timers, "source", 8));
    // Current task removes itself before its trigger can schedule the next timer.
    timers.insert("source".to_string(), (now, 9, ()));
    assert_eq!(timers.get("source").map(|entry| entry.1), Some(9));
}

fn trigger_transform_automation<'a>(
    app: &'a AppHandle,
    ds_iri: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
    trigger_transform_automation_inner(app, ds_iri, None, TransformOrigin::Explicit)
}

pub(crate) fn trigger_transform_automation_for_raws<'a>(
    app: &'a AppHandle,
    ds_iri: &'a str,
    raw_iris: Vec<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
    trigger_transform_automation_inner(app, ds_iri, Some(raw_iris), TransformOrigin::Explicit)
}

fn trigger_transform_automation_inner<'a>(
    app: &'a AppHandle,
    ds_iri: &'a str,
    target_raws: Option<Vec<String>>,
    origin: TransformOrigin,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
    Box::pin(async move {
    let executor = app.state::<crate::owl::DbExecutor>();
    let ds_iri_clone = ds_iri.to_string();
    executor
        .read(move |conn| {
            crate::owl::get_iri_property(conn, &ds_iri_clone, "foundation:transformAutomation")
                .map_err(|e| e.to_string())
        })
        .await
        .ok()
        .flatten()?;

    let active_transforms = ACTIVE_TRANSFORMS.get_or_init(TransformRunGate::default);
    if target_raws.as_ref().is_some_and(Vec::is_empty) { return None; }
    if target_raws.is_none() && !active_transforms.request(ds_iri, origin) {
        return Some("coalesced".to_string());
    }

    let app_clone = app.clone();
    let source_key = ds_iri.to_string();
    let target_raw_set = target_raws.as_ref().map(|raws| raws.iter().cloned().collect::<std::collections::HashSet<_>>());
    tauri::async_runtime::spawn(async move {
        if target_raws.is_some() {
            while !active_transforms.try_request(&source_key) {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
        // Each invocation receives exactly one eligible RAW; keep the source
        // gate for the entire pass and coalesce events arriving during it.
        let mut origin = origin;
        let mut attempted = std::collections::HashSet::new();
        loop {
            let automatic = origin == TransformOrigin::Automatic;
            let executor = app_clone.state::<crate::owl::DbExecutor>();
            let source = source_key.clone();
            let previously_attempted = attempted.clone();
            let allowed_raw_iris = target_raw_set.clone();
            let (items, invalid_deadlines, selected_automation) = match executor.read(move |conn| {
                let automation = if automatic {
                    match automatic_transform::readiness(conn, &source)? {
                        Readiness::Ready(config) => config.automation,
                        _ => return Ok(None),
                    }
                } else {
                    match crate::owl::get_iri_property(conn, &source, "foundation:transformAutomation")
                        .map_err(|error| error.to_string())?
                    {
                        Some(automation) => automation,
                        None => return Ok(None),
                    }
                };
                let (items, invalid_deadlines) = crate::core_ontology::data_sync::list_eligible_raw_iris_for_raws(
                    conn, &source, 100, chrono::Utc::now(), &previously_attempted,
                    allowed_raw_iris.as_ref(),
                )?;
                Ok(Some((items, invalid_deadlines, automation)))
            }).await {
                Ok(Some(items)) => items,
                Ok(None) => {
                    if let Some(next) = active_transforms.finish_run(&source_key) {
                        if target_raws.is_none() {
                            origin = next;
                            attempted.clear();
                            continue;
                        }
                        // A pending source-wide request must leave this page's
                        // allowlist and must not change the page's origin.
                        let next = active_transforms.release_scoped(&source_key, next);
                        let _ = trigger_transform_automation_inner(&app_clone, &source_key, None, next).await;
                    }
                    // The source may have become active again while the
                    // current pass was releasing the gate. Check once after
                    // releasing it. A disabled source does not rearm a timer.
                    if automatic {
                        schedule_datasync_retry(app_clone.clone(), source_key.clone(), std::time::Duration::from_secs(1));
                    }
                    return;
                }
                Err(error) => {
                    crate::commands::log_backend("error", &format!("[datasync] DataSource {source_key}: cannot select eligible RAW records: {error}"));
                    let dirty = active_transforms.release(&source_key);
                    if let Some(next) = dirty.filter(|_| target_raws.is_some()) {
                        let _ = trigger_transform_automation_inner(&app_clone, &source_key, None, next).await;
                    }
                    // Preserve a coalesced arrival; otherwise retry the read failure later.
                    schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(if dirty.is_some() { 1 } else { 60 }));
                    return;
                }
            };
            for (invalid_raw, observed_deadline) in invalid_deadlines {
                let _invalid_guard = match crate::process_automation::executor::try_acquire_datasync_raw_guard(&invalid_raw) {
                    Ok(Some(guard)) => guard,
                    Ok(None) => {
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(1));
                        continue;
                    }
                    Err(error) => {
                        crate::commands::log_backend("error", &format!("[datasync] RAW {invalid_raw}: gate unavailable: {error}"));
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(60));
                        continue;
                    }
                };
                let source = source_key.clone();
                let raw_for_log = invalid_raw.clone();
                let result = app_clone.state::<crate::owl::DbExecutor>().write(move |conn| {
                    crate::owl::with_transaction(conn, |conn| {
                        crate::core_ontology::data_sync::mark_invalid_retry_deadline_in_transaction(
                            conn, &source, &invalid_raw, &observed_deadline,
                        ).map(|_| String::new())
                    })
                }).await;
                if let Err(error) = result {
                    crate::commands::log_backend("error", &format!("[datasync] RAW {raw_for_log}: cannot record invalid retry deadline: {error}"));
                    schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(60));
                }
            }
            if items.is_empty() {
                if let Some(first) = target_raws.as_ref().and_then(|v| v.first()) {
                    if wa_recovery::finish_page(&executor, &source_key, first).await.is_err() {
                        crate::commands::log_backend("warn", "[datasync] history proof deferred");
                        schedule_datasync_retry(app_clone.clone(), source_key.clone(), std::time::Duration::from_secs(60));
                    }
                }
                if let Some(next) = active_transforms.finish_run(&source_key) {
                    if target_raws.is_some() {
                        let next = active_transforms.release_scoped(&source_key, next);
                        let _ = trigger_transform_automation_inner(&app_clone, &source_key, None, next).await;
                        // Keep the selected page's media backoff independent of live work.
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(1));
                        return;
                    }
                    origin = next;
                    attempted.clear();
                    continue;
                }
                let executor = app_clone.state::<crate::owl::DbExecutor>();
                let source = source_key.clone();
                let attempted_for_deadlines = attempted.clone();
                let allowed_raw_iris = target_raw_set.clone();
                match executor.read(move |conn| {
                    crate::core_ontology::data_sync::next_raw_retry_at_for_raws(
                        conn, &source, chrono::Utc::now(), &attempted_for_deadlines,
                        allowed_raw_iris.as_ref(),
                    )
                }).await {
                    Ok(Some(deadline)) => {
                        let delay = (deadline - chrono::Utc::now()).to_std().unwrap_or_default();
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, delay);
                    }
                    Ok(None) if !attempted.is_empty() => {
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(60));
                    }
                    Ok(None) => {},
                    Err(error) => {
                        crate::commands::log_backend("error", &format!("[datasync] retry deadline lookup failed: {error}"));
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(60));
                    }
                }
                if target_raws.is_some() { return; }
                return;
            }
            for raw_iri in items {
                // Yield between items. A later page retry can only consume the same allowlist.
                if target_raws.is_some() && active_transforms.live_waiting(&source_key) {
                    if let Some(next) = active_transforms.release(&source_key) {
                        let _ = trigger_transform_automation_inner(&app_clone, &source_key, None, next).await;
                    }
                    schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(1));
                    return;
                }
                if !attempted.insert(raw_iri.clone()) {
                    continue;
                }
                // Revalidate immediately before invoking the per-source-gated worker.
                let executor = app_clone.state::<crate::owl::DbExecutor>();
                let candidate = raw_iri.clone();
                let scoped_history = target_raws.is_some();
                let expected_source = source_key.clone();
                let eligible = executor.read(move |conn| {
                    if scoped_history { wa_recovery::authorized_chat(conn, &expected_source, &candidate)?; }
                    let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, &candidate)?;
                    let next = crate::owl::get_literal_property(conn, &candidate, "foundation:rawNextRetryAt")
                        .map_err(|error| error.to_string())?;
                    Ok(raw.data_source_iri.as_deref() == Some(expected_source.as_str())
                        && raw.transform_status.as_deref() == Some("foundation:Pending")
                        && crate::core_ontology::data_sync::raw_retry_is_eligible(next.as_deref(), chrono::Utc::now()).unwrap_or(false))
                }).await;
                match eligible {
                    Ok(true) => {},
                    Ok(false) => continue,
                    Err(error) => {
                        crate::commands::log_backend("error", &format!("[datasync] RAW {raw_iri}: eligibility check failed: {error}"));
                        continue;
                    }
                }
                let call = crate::ai::functions::ToolCall {
                    name: "run_automation".to_string(),
                    arguments: serde_json::json!({
                        "automation_iri": selected_automation,
                        "input_iri": raw_iri.clone(),
                        "dry_run": false
                    }),
                };
                let result = if automatic {
                    super::run_automation_tool_async(
                        &call.arguments, Some(&app_clone), None, Some(source_key.clone()),
                    ).await
                } else {
                    crate::ai::functions::execute_async_tool(&call, Some(&app_clone)).await
                };
                // The executor propagates this dedicated code verbatim. Do not
                // mutate an item whose transformation was already in progress,
                // even if its owner releases the gate before this task resumes.
                if result.error.as_deref() == Some(crate::process_automation::executor::DATASYNC_RAW_BUSY_ERROR) {
                    schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(30));
                    continue;
                }
                // Automatic executions settle real attempts in the executor.
                // An invocation refused before reservation has no RAW outcome.
                if automatic { continue; }
                // Reacquire the same per-RAW gate before inspecting or changing
                // outcome; manual execution may have acquired it after return.
                let _outcome_guard = match crate::process_automation::executor::try_acquire_datasync_raw_guard(&raw_iri) {
                    Ok(Some(guard)) => guard,
                    Ok(None) => {
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(30));
                        continue;
                    }
                    Err(error) => {
                        crate::commands::log_backend("error", &format!("[datasync] RAW {raw_iri}: gate unavailable: {error}"));
                        schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(60));
                        continue;
                    }
                };
                // Normally settled by the executor before releasing ownership.
                // Preflight failures did not start a workflow and must not spend
                // an attempt. Never replace a committed decision or deadline.
                if result.success { continue; }
                let reason = transform_failure_reason(result.error.as_deref());
                let checked_raw = raw_iri.clone();
                let checked_source = source_key.clone();
                let outcome = app_clone.state::<crate::owl::DbExecutor>().write(move |conn| {
                    crate::owl::with_transaction(conn, |conn| {
                        crate::core_ontology::data_sync::attempts::finish_pending(
                            conn, &checked_source, &checked_raw, reason,
                        ).map(|_| String::new())
                    })
                }).await;
                if let Err(error) = outcome {
                    crate::commands::log_backend("error", &format!("[datasync] RAW {raw_iri}: outcome check failed: {error}"));
                    schedule_transform_retry(app_clone.clone(), source_key.clone(), target_raws.clone(), origin, std::time::Duration::from_secs(60));
                }
            }
        }
    });

    Some("triggered".to_string())
    })
}

use crate::owl::{Individual, Object};

fn select_transform_code_task(
    mut code_task_iris: Vec<String>,
    requested: Option<&str>,
    automation_iri: &str,
) -> Result<String, String> {
    code_task_iris.sort();
    code_task_iris.dedup();
    if let Some(requested) = requested {
        return code_task_iris
            .into_iter()
            .find(|candidate| candidate == requested)
            .ok_or_else(|| format!(
                "CodeTask {requested} is not part of transformAutomation {automation_iri}"
            ));
    }
    match code_task_iris.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(format!("transformAutomation {automation_iri} has no CodeTask node")),
        _ => Err(format!(
            "transformAutomation {automation_iri} has multiple CodeTask nodes; pass code_task_iri to select one: {}",
            code_task_iris.join(", ")
        )),
    }
}

#[derive(Clone)]
struct DataSyncUniqueResolution {
    criteria: Vec<DataSyncUniqueCriterion>,
    legacy_property_iri: Option<String>,
    legacy_value: Option<Object>,
    create_iri: String,
    create_class_iri: Option<String>,
    require_single_value: bool,
    create_on_ambiguous: bool,
    preserve_existing_on_reuse: bool,
}

#[derive(Clone)]
struct DataSyncUniqueCriterion {
    property_path: Vec<String>,
    value: DataSyncUniqueValue,
}

impl From<crate::core_ontology::data_sync::UniqueEntityCriterion> for DataSyncUniqueCriterion {
    fn from(criterion: crate::core_ontology::data_sync::UniqueEntityCriterion) -> Self {
        Self { property_path: criterion.property_path, value: DataSyncUniqueValue::Object(criterion.value) }
    }
}

#[derive(Clone)]
enum DataSyncUniqueValue {
    Object(Object),
    EntityReference { class_iri: String, external_id: String },
}

#[derive(Clone)]
struct DataSyncEntityWrite {
    class_iri: String,
    external_id: String,
    properties: Value,
    target_iri: Option<String>,
    resolve_unique: Option<DataSyncUniqueResolution>,
    replace_properties: Vec<String>,
    require_compatible_existing_properties: Vec<String>,
    revision_guard: Option<(String, String)>,
}

fn parse_datasync_entity_write(value: &Value) -> Result<DataSyncEntityWrite, String> {
    let parsed_value;
    let value = match value {
        Value::String(encoded) => {
            parsed_value = serde_json::from_str::<Value>(encoded)
                .map_err(|_| "each entity string must contain a JSON object".to_string())?;
            &parsed_value
        }
        other => other,
    };
    if !value.is_object() {
        return Err("each entity must be a JSON object".to_string());
    }
    let class_iri = value["class_iri"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "each entity requires class_iri".to_string())?;
    let external_id = value["external_id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "each entity requires external_id".to_string())?;
    let properties = value.get("properties").cloned().unwrap_or_else(|| serde_json::json!({}));
    if !properties.is_object() {
        return Err("entity properties must be an object".to_string());
    }
    let replace_properties = match value.get("replace_properties") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| "replace_properties entries must be nonempty property IRIs".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("replace_properties must be an array of property IRIs".into()),
        None => Vec::new(),
    };
    let require_compatible_existing_properties = match value.get("require_compatible_existing_properties") {
        Some(Value::Array(items)) => items.iter().map(|item| {
            let predicate = item.as_str().filter(|predicate| !predicate.trim().is_empty())
                .ok_or_else(|| "require_compatible_existing_properties entries must be nonempty property IRIs".to_string())?;
            if ["label", "rdfs:label", "rdf:type"].contains(&predicate) {
                return Err(format!("guarded property {predicate} is managed by entity creation and is not supported"));
            }
            if !properties.as_object().is_some_and(|properties| properties.contains_key(predicate)) {
                return Err(format!("guarded property {predicate} is missing from entity properties"));
            }
            Ok(predicate.to_string())
        }).collect::<Result<Vec<_>, String>>()?,
        Some(_) => return Err("require_compatible_existing_properties must be an array of property IRIs".into()),
        None => Vec::new(),
    };
    let target_iri = value["target_iri"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let resolve_unique = match value.get("resolve_unique") {
        Some(descriptor) => {
            if target_iri.is_some() {
                return Err("resolve_unique cannot be combined with target_iri".into());
            }
            let create_iri = descriptor["create_iri"]
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "resolve_unique requires a cross-source create_iri fallback".to_string())?;
            let create_class_iri = descriptor["create_class_iri"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let legacy_property_iri = descriptor["property_iri"].as_str().filter(|value| !value.is_empty()).map(str::to_string);
            if create_class_iri.is_some() && legacy_property_iri.is_some() {
                return Err("create_class_iri requires criteria-based resolve_unique".into());
            }
            let legacy_value = if legacy_property_iri.is_some() {
                let value_json = descriptor.get("value").ok_or_else(|| "resolve_unique requires a value".to_string())?;
                let objects = json_property_objects(value_json, &std::collections::HashMap::new())?;
                if objects.len() != 1 || objects[0].as_iri().is_none() {
                    return Err("resolve_unique value must be one @iri reference".into());
                }
                let resolution_value = objects[0].clone();
                let property_value = properties.get(legacy_property_iri.as_ref().expect("legacy property present"))
                    .ok_or_else(|| "entity properties must include the resolve_unique property and value".to_string())?;
                let configured_objects = json_property_objects(property_value, &std::collections::HashMap::new())?;
                if configured_objects.is_empty() || configured_objects.iter().all(|object| object != &resolution_value) {
                    return Err("entity properties must include the exact resolve_unique value".into());
                }
                if descriptor["require_single_value"].as_bool().unwrap_or(false)
                    && configured_objects.as_slice() != [resolution_value.clone()]
                {
                    return Err("resolve_unique requires exactly one configured property value".into());
                }
                Some(resolution_value)
            } else {
                None
            };
            let criteria = if let Some(criteria_json) = descriptor.get("criteria") {
                if legacy_property_iri.is_some() {
                    return Err("resolve_unique cannot combine legacy property_iri/value with criteria".into());
                }
                let values = criteria_json.as_array().ok_or_else(|| "resolve_unique criteria must be an array".to_string())?;
                if values.is_empty() || values.len() > 16 {
                    return Err("resolve_unique criteria must contain between 1 and 16 entries".into());
                }
                values.iter().map(|criterion| {
                    let path = criterion.get("path").and_then(Value::as_array)
                        .ok_or_else(|| "resolve_unique criterion requires a path array".to_string())?
                        .iter().map(|item| item.as_str().filter(|value| !value.is_empty()).map(str::to_string)
                            .ok_or_else(|| "resolve_unique path entries must be nonempty property IRIs".to_string()))
                        .collect::<Result<Vec<_>, _>>()?;
                    if path.len() != 1 && path.len() != 2 {
                        return Err("resolve_unique criterion path must contain one or two properties".to_string());
                    }
                    let value_json = criterion.get("value").ok_or_else(|| "resolve_unique criterion requires value".to_string())?;
                    let entity_reference = value_json.as_object()
                        .filter(|fields| fields.len() == 1)
                        .and_then(|fields| fields.get("@entity"));
                    let value = if let Some(reference_value) = entity_reference {
                        let reference = reference_value.as_object()
                            .ok_or_else(|| "@entity must contain class_iri and external_id".to_string())?;
                        if reference.len() != 2 {
                            return Err("@entity accepts only class_iri and external_id".into());
                        }
                        let class_iri = reference.get("class_iri").and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .ok_or_else(|| "@entity requires a nonempty class_iri".to_string())?;
                        let external_id = reference.get("external_id").and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .ok_or_else(|| "@entity requires a nonempty external_id".to_string())?;
                        DataSyncUniqueValue::EntityReference {
                            class_iri: class_iri.to_string(),
                            external_id: external_id.to_string(),
                        }
                    } else {
                        let objects = json_property_objects(value_json, &std::collections::HashMap::new())?;
                        if objects.len() != 1 {
                            return Err("resolve_unique criterion value must be one exact typed value".to_string());
                        }
                        let value = objects.into_iter().next().expect("one criterion object");
                        if path.len() == 2 && value.datatype().is_none() {
                            return Err("two-property resolve_unique criteria require a typed literal value".to_string());
                        }
                        DataSyncUniqueValue::Object(value)
                    };
                    Ok(DataSyncUniqueCriterion { property_path: path, value })
                }).collect::<Result<Vec<_>, String>>()?
            } else {
                let property_iri = legacy_property_iri.as_ref().ok_or_else(|| "resolve_unique requires property_iri or criteria".to_string())?;
                vec![DataSyncUniqueCriterion {
                    property_path: vec![property_iri.clone()],
                    value: DataSyncUniqueValue::Object(legacy_value.clone().expect("legacy value was parsed")),
                }]
            };
            let require_single_value = descriptor["require_single_value"].as_bool().unwrap_or(false);
            let create_on_ambiguous = descriptor["create_on_ambiguous"].as_bool().unwrap_or(false);
            Some(DataSyncUniqueResolution {
                criteria,
                legacy_property_iri,
                legacy_value,
                create_iri: create_iri.to_string(),
                create_class_iri,
                require_single_value,
                create_on_ambiguous,
                preserve_existing_on_reuse: descriptor.get("criteria").is_some(),
            })
        }
        None => None,
    };
    let revision_guard = match value.get("only_if_newer") {
        Some(guard) => {
            let property = guard["property"].as_str().filter(|value| !value.is_empty())
                .ok_or_else(|| "only_if_newer requires a property IRI".to_string())?;
            let revision = match guard["value"].as_str() {
                Some(value) if !value.is_empty() => value.to_string(),
                None => guard["value"].as_i64()
                    .and_then(|millis| chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis))
                    .map(|date| date.to_rfc3339())
                    .ok_or_else(|| "only_if_newer value must be RFC3339 or epoch milliseconds".to_string())?,
                _ => return Err("only_if_newer requires a nonempty value".to_string()),
            };
            if !replace_properties.iter().any(|value| value == property) {
                return Err("only_if_newer property must also be listed in replace_properties".into());
            }
            chrono::DateTime::parse_from_rfc3339(&revision)
                .map_err(|_| "only_if_newer value must be RFC3339 dateTime".to_string())?;
            Some((property.to_string(), revision))
        }
        None => None,
    };
    Ok(DataSyncEntityWrite {
        class_iri: class_iri.to_string(),
        external_id: external_id.to_string(),
        properties,
        target_iri,
        resolve_unique,
        replace_properties,
        require_compatible_existing_properties,
        revision_guard,
    })
}

fn parse_datasync_upsert_entities(args: &Value) -> Result<Vec<DataSyncEntityWrite>, String> {
    if let Some(items) = args["entities"].as_array() {
        if args.get("class_iri").is_some() || args.get("external_id").is_some() {
            return Err("use either entities or the legacy single-entity fields".into());
        }
        if items.is_empty() {
            return Err("at least one entity is required".into());
        }
        items.iter().map(parse_datasync_entity_write).collect()
    } else {
        let legacy = serde_json::json!({
            "class_iri": args["class_iri"],
            "external_id": args["external_id"],
            "properties": args.get("properties").cloned().unwrap_or_else(|| serde_json::json!({})),
            "target_iri": args["target_iri"],
        });
        Ok(vec![parse_datasync_entity_write(&legacy)?])
    }
}

/// Validate the source-neutral shape of a Data Sync upsert before dry-run mocks it.
pub(crate) fn validate_datasync_upsert_shape(args: &Value) -> Result<(), String> {
    if args["data_source_iri"].as_str().filter(|value| !value.is_empty()).is_none() {
        return Err("data_source_iri is required".into());
    }
    if args["raw_record_iri"].as_str().filter(|value| !value.is_empty()).is_none() {
        return Err("raw_record_iri is required".into());
    }
    let _ = parse_datasync_upsert_entities(args)?;
    Ok(())
}

fn data_sync_entity_key(entity: &DataSyncEntityWrite) -> (String, String) {
    (entity.class_iri.clone(), entity.external_id.clone())
}

fn resolve_datasync_unique_criteria(
    criteria: &[DataSyncUniqueCriterion],
    entity_refs: &std::collections::HashMap<(String, String), String>,
) -> Result<Vec<crate::core_ontology::data_sync::UniqueEntityCriterion>, String> {
    criteria.iter().map(|criterion| {
        let value = match &criterion.value {
            DataSyncUniqueValue::Object(value) => value.clone(),
            DataSyncUniqueValue::EntityReference { class_iri, external_id } => {
                let key = (class_iri.clone(), external_id.clone());
                let iri = entity_refs.get(&key).ok_or_else(|| {
                    format!(
                        "resolve_unique @entity reference is unresolved: {class_iri} / {external_id}"
                    )
                })?;
                Object::Iri(iri.clone())
            }
        };
        Ok(crate::core_ontology::data_sync::UniqueEntityCriterion {
            property_path: criterion.property_path.clone(),
            value,
        })
    }).collect()
}

fn unique_reference_dependencies(
    entity: &DataSyncEntityWrite,
) -> Vec<(String, String)> {
    entity.resolve_unique.as_ref().into_iter()
        .flat_map(|resolution| resolution.criteria.iter())
        .filter_map(|criterion| match &criterion.value {
            DataSyncUniqueValue::EntityReference { class_iri, external_id } => {
                Some((class_iri.clone(), external_id.clone()))
            }
            DataSyncUniqueValue::Object(_) => None,
        })
        .collect()
}

fn ensure_unique_reference_shells(
    conn: &mut Connection,
    entity: &DataSyncEntityWrite,
    entity_refs: &std::collections::HashMap<(String, String), String>,
    entities: &[DataSyncEntityWrite],
    seeded_shells: &mut std::collections::HashSet<String>,
) -> Result<(), String> {
    let mut referenced_iris = std::collections::BTreeSet::new();
    if let Some(properties) = entity.properties.as_object() {
        for value in properties.values() { collect_planned_iri_references(value, entity_refs, &mut referenced_iris); }
    }
    let referenced = entity_refs.iter().filter(|(_, iri)| referenced_iris.contains(*iri))
        .map(|(key, iri)| (key.clone(), iri.clone())).collect::<Vec<_>>();
    for (dependency, iri) in referenced {
        let planned = entities.iter().find(|candidate| data_sync_entity_key(candidate) == dependency)
            .ok_or_else(|| format!("DataSync reference target is not declared in entities: {} / {}", dependency.0, dependency.1))?;
        if crate::owl::get_iri_property(conn, &iri, "rdf:type").map_err(|error| error.to_string())?.is_none() {
            let label = planned.properties.get("label").and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty()).unwrap_or(&planned.external_id);
            Individual::new(&iri).assert(conn, &planned.class_iri, label, "sync_alt", "data_sync")
                .map_err(|error| format!("assert planned reference entity: {error}"))?;
            let status = data_sync_initial_status_iri(conn, &planned.class_iri,
                planned.properties.get("foundation:hasStatus"), entity_refs)?;
            Individual::new(&iri).add_property(conn, "foundation:hasStatus", vec![Object::Iri(status)], "data_sync")
                .map_err(|error| format!("status planned reference entity: {error}"))?;
            seeded_shells.insert(iri.clone());
        } else if !crate::owl::is_instance_of(conn, &iri, &planned.class_iri) {
            return Err(format!("planned DataSync reference IRI {iri} is occupied by the wrong class"));
        }
    }
    Ok(())
}

fn json_scalar_object(value: &Value) -> Option<Object> {
    const IRI_PREFIXES: &[&str] = &[
        "foundation:", "anthropic:", "owl:", "rdf:", "rdfs:", "xsd:", "qudt:",
    ];
    if let Some(text) = value.as_str() {
        return Some(if !text.contains(' ') && IRI_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
            Object::Iri(text.to_string())
        } else {
            Object::Literal { value: text.to_string(), datatype: Some("xsd:string".to_string()), language: None }
        });
    }
    if let Some(boolean) = value.as_bool() {
        return Some(Object::Boolean(boolean));
    }
    if let Some(integer) = value.as_i64() {
        return Some(Object::Literal { value: integer.to_string(), datatype: Some("xsd:integer".to_string()), language: None });
    }
    value.as_f64().map(|number| Object::Literal {
        value: format!("{:.10}", number).trim_end_matches('0').trim_end_matches('.').to_string(),
        datatype: Some("xsd:decimal".to_string()),
        language: None,
    })
}

fn json_property_objects(
    value: &Value,
    entity_refs: &std::collections::HashMap<(String, String), String>,
) -> Result<Vec<Object>, String> {
    fn one(
        value: &Value,
        entity_refs: &std::collections::HashMap<(String, String), String>,
    ) -> Result<Object, String> {
        if let Some(object) = json_scalar_object(value) {
            return Ok(object);
        }
        if let Some(fields) = value.as_object() {
            if fields.len() == 1 {
                if let Some(iri) = fields.get("@iri").and_then(Value::as_str) {
                    if !iri.is_empty() { return Ok(Object::Iri(iri.to_string())); }
                }
                if let Some(reference) = fields.get("@entity").and_then(Value::as_object) {
                    let class = reference.get("class_iri").and_then(Value::as_str)
                        .ok_or_else(|| "@entity requires class_iri".to_string())?;
                    let external_id = reference.get("external_id").and_then(Value::as_str)
                        .ok_or_else(|| "@entity requires external_id".to_string())?;
                    return entity_refs.get(&(class.to_string(), external_id.to_string()))
                        .map(|iri| Object::Iri(iri.clone()))
                        .ok_or_else(|| "@entity reference must identify another result in this atomic batch".to_string());
                }
            }
            if let Some(literal) = fields.get("@value").and_then(Value::as_str) {
                let datatype = fields.get("@type").and_then(Value::as_str)
                    .ok_or_else(|| "typed literal requires @type".to_string())?;
                if fields.keys().any(|key| !["@value", "@type", "@language"].contains(&key.as_str())) {
                    return Err("typed literal accepts only @value, @type, and optional @language".to_string());
                }
                return Ok(Object::Literal {
                    value: literal.to_string(),
                    datatype: Some(datatype.to_string()),
                    language: fields.get("@language").and_then(Value::as_str).map(str::to_string),
                });
            }
            if let Some(millis) = fields.get("@value").and_then(Value::as_i64) {
                let datatype = fields.get("@type").and_then(Value::as_str)
                    .ok_or_else(|| "typed literal requires @type".to_string())?;
                if datatype != "xsd:dateTime" {
                    return Err("numeric @value is supported only for xsd:dateTime epoch milliseconds".to_string());
                }
                if fields.keys().any(|key| !["@value", "@type"].contains(&key.as_str())) {
                    return Err("numeric dateTime literal accepts only @value and @type".to_string());
                }
                let date = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
                    .ok_or_else(|| "dateTime epoch milliseconds are out of range".to_string())?;
                return Ok(Object::Literal {
                    value: date.to_rfc3339(),
                    datatype: Some(datatype.to_string()),
                    language: None,
                });
            }
            return Err("property object must use @iri or @value/@type".to_string());
        }
        Err("property value must be a scalar, array, @iri, or typed literal".to_string())
    }
    match value {
        Value::Array(values) => values.iter().map(|value| one(value, entity_refs)).collect(),
        _ => one(value, entity_refs).map(|object| vec![object]),
    }
}

fn guarded_object_equal(left: &Object, right: &Object) -> bool {
    let language = |value: &Object| match value {
        Object::Literal { language, .. } => language.clone(),
        _ => None,
    };
    left.object_type() == right.object_type()
        && left.as_iri() == right.as_iri()
        && left.as_literal() == right.as_literal()
        && left.datatype() == right.datatype()
        && language(left) == language(right)
}

/// Check the current complete value set inside the write transaction.
/// An absent property may be initialized; an existing one must match exactly.
fn validate_compatible_existing_properties(
    conn: &Connection,
    entity: &DataSyncEntityWrite,
    entity_iri: &str,
    entity_refs: &std::collections::HashMap<(String, String), String>,
) -> Result<(), String> {
    if entity.require_compatible_existing_properties.is_empty() { return Ok(()); }
    if crate::owl::get_iri_property(conn, entity_iri, "rdf:type")
        .map_err(|error| error.to_string())?.is_some()
        && !crate::owl::is_instance_of(conn, entity_iri, &entity.class_iri)
    {
        return Err(format!("datasync_identity_conflict: target {entity_iri} has an unexpected class"));
    }
    for predicate in &entity.require_compatible_existing_properties {
        let value = entity.properties.get(predicate)
            .ok_or_else(|| format!("guarded property {predicate} is missing from entity properties"))?;
        let requested = json_property_objects(value, entity_refs)?;
        let existing = crate::owl::query_by_entity_predicate(conn, entity_iri, predicate)
            .map_err(|error| error.to_string())?.triples.into_iter()
            .map(|triple| triple.object).collect::<Vec<_>>();
        if !existing.is_empty()
            && (existing.iter().any(|object| !requested.iter().any(|value| guarded_object_equal(object, value)))
                || requested.iter().any(|object| !existing.iter().any(|value| guarded_object_equal(object, value))))
        {
            return Err(format!("datasync_identity_conflict: incompatible property {predicate} on {entity_iri}"));
        }
    }
    Ok(())
}

fn collect_planned_iri_references(
    value: &Value,
    planned_refs: &std::collections::HashMap<(String, String), String>,
    output: &mut std::collections::BTreeSet<String>,
) {
    match value {
        Value::Array(values) => {
            for value in values { collect_planned_iri_references(value, planned_refs, output); }
        }
        Value::Object(fields) => {
            if let Some(iri) = fields.get("@iri").and_then(Value::as_str).filter(|iri| !iri.is_empty()) {
                output.insert(iri.to_string());
            } else if let Some(reference) = fields.get("@entity").and_then(Value::as_object) {
                if let (Some(class), Some(external_id)) = (
                    reference.get("class_iri").and_then(Value::as_str),
                    reference.get("external_id").and_then(Value::as_str),
                ) {
                    if let Some(iri) = planned_refs.get(&(class.to_string(), external_id.to_string())) {
                        output.insert(iri.clone());
                    }
                }
            }
        }
        _ => {
            if let Some(Object::Iri(iri)) = json_scalar_object(value) { output.insert(iri); }
        }
    }
}

fn requested_unique_criterion_matches(
    conn: &Connection,
    owner: &DataSyncEntityWrite,
    criterion: &crate::core_ontology::data_sync::UniqueEntityCriterion,
    planned_refs: &std::collections::HashMap<(String, String), String>,
    planned_iris: &std::collections::HashMap<String, &DataSyncEntityWrite>,
) -> Result<bool, String> {
    let Some(first_value) = owner.properties.get(&criterion.property_path[0]) else { return Ok(false) };
    let first_objects = json_property_objects(first_value, planned_refs)?;
    if criterion.property_path.len() == 1 {
        return Ok(first_objects.iter().any(|value| value == &criterion.value));
    }
    for intermediate in first_objects.iter().filter_map(Object::as_iri) {
        if let Some(planned) = planned_iris.get(intermediate) {
            if let Some(leaf_value) = planned.properties.get(&criterion.property_path[1]) {
                if json_property_objects(leaf_value, planned_refs)?.iter().any(|value| value == &criterion.value) {
                    return Ok(true);
                }
            }
        }
        let current_leaf = crate::owl::query_by_entity_predicate(conn, intermediate, &criterion.property_path[1])
            .map_err(|error| error.to_string())?.triples;
        if current_leaf.iter().any(|triple| triple.object == criterion.value) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_requested_unique_criterion(
    conn: &Connection,
    owner: &DataSyncEntityWrite,
    criterion: &crate::core_ontology::data_sync::UniqueEntityCriterion,
    require_single_value: bool,
    planned_refs: &std::collections::HashMap<(String, String), String>,
    planned_iris: &std::collections::HashMap<String, &DataSyncEntityWrite>,
) -> Result<(), String> {
    if !requested_unique_criterion_matches(conn, owner, criterion, planned_refs, planned_iris)? {
        return Err("every resolve_unique criterion must match the requested entity properties exactly".into());
    }
    if !require_single_value { return Ok(()); }
    let configured = owner.properties.get(&criterion.property_path[0])
        .ok_or_else(|| "resolve_unique requires exactly one configured property value".to_string())?;
    let configured_objects = json_property_objects(configured, planned_refs)?;
    if configured_objects.len() != 1 {
        return Err("resolve_unique requires exactly one configured property value".into());
    }
    if criterion.property_path.len() == 1 {
        if configured_objects[0] != criterion.value {
            return Err("resolve_unique requires exactly one configured property value".into());
        }
        return Ok(());
    }
    let intermediate = configured_objects[0].as_iri()
        .ok_or_else(|| "resolve_unique two-property path requires exactly one object reference".to_string())?;
    let leaf_objects = if let Some(planned) = planned_iris.get(intermediate) {
        match planned.properties.get(&criterion.property_path[1]) {
            Some(value) => json_property_objects(value, planned_refs)?,
            None => crate::owl::query_by_entity_predicate(conn, intermediate, &criterion.property_path[1])
                .map_err(|error| error.to_string())?.triples.into_iter().map(|triple| triple.object).collect(),
        }
    } else {
        crate::owl::query_by_entity_predicate(conn, intermediate, &criterion.property_path[1])
            .map_err(|error| error.to_string())?.triples.into_iter().map(|triple| triple.object).collect()
    };
    if leaf_objects.len() != 1 || leaf_objects[0] != criterion.value {
        return Err("resolve_unique two-property path requires exactly one configured leaf value".into());
    }
    Ok(())
}

/// Atomically materialize all entities from one staged item. The legacy one-entity
/// tool shape is normalized to the same path, so its contract remains unchanged.
fn write_datasync_entities(
    conn: &mut Connection,
    data_source_iri: &str,
    raw_record_iri: &str,
    entities: &[DataSyncEntityWrite],
    complete_raw: bool,
) -> Result<String, String> {
    if entities.is_empty() {
        return Err("at least one entity is required".to_string());
    }
    crate::owl::with_transaction(conn, |conn| {
        let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, raw_record_iri)?;
        if raw.data_source_iri.as_deref() != Some(data_source_iri) {
            return Err("RawDataRecord does not belong to the supplied DataSource".to_string());
        }
        let status = raw.transform_status.as_deref();
        if (!complete_raw && status != Some(crate::core_ontology::data_sync::STATUS_PENDING))
            || (complete_raw
                && status != Some(crate::core_ontology::data_sync::STATUS_PENDING)
                && status != Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED))
        {
            return Err("RawDataRecord is not Pending".to_string());
        }
        let sync_namespace = crate::owl::get_literal_property(
            conn, data_source_iri, "foundation:syncNamespace",
        ).map_err(|error| error.to_string())?.unwrap_or_else(|| "foundation".to_string());

        // @solution foundation:Solution_1798584977684
        // Resolve the peer once, before any placeholders from this batch are created.
        let direct = whatsapp_direct::Direct::plan(conn, data_source_iri, &raw, entities)?;
        let direct_label = |entity: &DataSyncEntityWrite| direct.as_ref().and_then(|d| d.label(entity));

        // Decide stale catalog identities before seeding or resolving any shells.
        let catalog_run = if crate::owl::get_literal_property(conn, data_source_iri, "foundation:transportKind").map_err(|e| e.to_string())?.as_deref().unwrap_or("request") == "request" {
            let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?;
            !crate::owl::get_backlinks_page(conn, raw_record_iri, "foundation:syncRunRawRecord", Some("foundation:SyncRun"), None, 1, snapshot)?.is_empty()
        } else { false };
        let mut stale_targets = std::collections::HashMap::<(String, String), String>::new();
        let mut known_targets = std::collections::HashMap::<(String, String), String>::new();
        let mut sync_identities = std::collections::HashMap::<String, (String, String)>::new();
        let guarded_batch = entities.iter().any(|entity| !entity.require_compatible_existing_properties.is_empty());
        for entity in entities {
            let identity = (entity.class_iri.clone(), entity.external_id.clone());
            let candidate = crate::core_ontology::data_sync::sync_record_identity_candidate(&sync_namespace, &entity.external_id);
            if catalog_run || guarded_batch {
                if let Some(existing) = sync_identities.insert(candidate, identity.clone()) {
                    if existing != identity {
                        let conflict = if guarded_batch { "datasync_identity_conflict: " } else { "" };
                        return Err(format!("{conflict}atomic result identities conflict in SyncRecord namespace"));
                    }
                }
            }
            if catalog_run || guarded_batch || whatsapp_titles::group(data_source_iri, entity, &raw).is_some() {
                let target = crate::core_ontology::data_sync::lookup_sync_record_target(conn, data_source_iri, &entity.external_id)
                    .map_err(|error| if guarded_batch { format!("datasync_identity_conflict: {error}") } else { error })?;
                if let Some(target) = target {
                    let conflict = if guarded_batch { "datasync_identity_conflict: " } else { "" };
                    if !crate::owl::is_instance_of(conn, &target, &entity.class_iri) { return Err(format!("{conflict}SyncRecord target {target} has an unexpected class")); }
                    if entity.target_iri.as_ref().is_some_and(|requested| requested != &target) { return Err(format!("{conflict}requested target conflicts with SyncRecord target {target}")); }
                    known_targets.insert(identity.clone(), target);
                }
            }
            if let Some(target) = crate::core_ontology::data_sync::stale_catalog_target(conn, data_source_iri, &sync_namespace, &entity.class_iri, &entity.external_id, raw_record_iri)? {
                stale_targets.insert(identity, target);
            }
        }

        // Resolve entity identities before unique criteria. A unique criterion
        // can point to another entity in this same atomic item. The referenced
        // identity must use the target found by the same transaction, not its
        // create_iri fallback.
        let declared = entities.iter().map(data_sync_entity_key).collect::<std::collections::HashSet<_>>();
        if declared.len() != entities.len() {
            return Err("atomic result identities must be unique by class_iri and external_id".into());
        }
        let mut entity_refs = std::collections::HashMap::with_capacity(entities.len());
        let mut seeded_reference_shells = std::collections::HashSet::new();
        for entity in entities.iter().filter(|entity| entity.resolve_unique.is_none()) {
            let key = data_sync_entity_key(entity);
            let class_local = entity.class_iri.rsplit(':').next().unwrap_or(&entity.class_iri);
            let iri = stale_targets.get(&key).or_else(|| known_targets.get(&key)).cloned().or_else(|| entity.target_iri.clone()).unwrap_or_else(|| {
                crate::core_ontology::data_sync::build_deterministic_iri(&sync_namespace, class_local, &entity.external_id)
            });
            entity_refs.insert(key, iri);
        }
        for (key, iri) in &known_targets { entity_refs.insert(key.clone(), iri.clone()); }
        for (key, iri) in &stale_targets { entity_refs.insert(key.clone(), iri.clone()); }
        let mut resolved_unique_targets = std::collections::HashMap::<(String, String), (String, bool)>::new();
        let mut unresolved = entities.iter()
            .filter(|entity| entity.resolve_unique.is_some() && !stale_targets.contains_key(&data_sync_entity_key(entity)))
            .map(data_sync_entity_key)
            .collect::<std::collections::BTreeSet<_>>();
        while !unresolved.is_empty() {
            let ready = unresolved.iter().find(|key| {
                let entity = entities.iter().find(|entity| data_sync_entity_key(entity) == **key).expect("declared unique entity");
                unique_reference_dependencies(entity).iter().all(|dependency| entity_refs.contains_key(dependency))
            }).cloned();
            let Some(key) = ready else {
                for entity in entities.iter().filter(|entity| unresolved.contains(&data_sync_entity_key(entity))) {
                    for dependency in unique_reference_dependencies(entity) {
                        if !declared.contains(&dependency) {
                            return Err(format!("resolve_unique @entity reference is not declared in entities: {} / {}", dependency.0, dependency.1));
                        }
                    }
                }
                return Err("resolve_unique @entity references contain a cycle or unresolved dependency".into());
            };
            let entity = entities.iter().find(|entity| data_sync_entity_key(entity) == key).expect("ready unique entity");
            let resolution = entity.resolve_unique.as_ref().expect("ready entity has unique resolution");
            let create_class_iri = resolution.create_class_iri.as_deref().unwrap_or(&entity.class_iri);
            if !crate::owl::Class::exists(conn, create_class_iri) {
                return Err(format!("resolve_unique create class {create_class_iri} does not exist"));
            }
            if !crate::core_ontology::data_sync::is_subclass_or_equal_checked(
                conn,
                create_class_iri,
                &entity.class_iri,
            )? {
                return Err(format!(
                    "resolve_unique create class {create_class_iri} is not a subclass of {}",
                    entity.class_iri
                ));
            }
            ensure_unique_reference_shells(conn, entity, &entity_refs, entities, &mut seeded_reference_shells)?;
            let criteria = resolve_datasync_unique_criteria(&resolution.criteria, &entity_refs)?;
            let (iri, reused) = if let Some(target) = stale_targets.get(&key).or_else(|| known_targets.get(&key)) {
                (target.clone(), entity.resolve_unique.is_some() && known_targets.contains_key(&key))
            } else if let Some(existing) = crate::core_ontology::data_sync::find_unique_entity_by_criteria_in_transaction(
                conn, &entity.class_iri, &criteria, resolution.require_single_value, resolution.create_on_ambiguous,
            )? {
                (existing, true)
            } else {
                (resolution.create_iri.clone(), false)
            };
            entity_refs.insert(key.clone(), iri.clone());
            resolved_unique_targets.insert(key.clone(), (iri, reused));
            unresolved.remove(&key);
        }

        // A unique resolver may point at a new entity in the same atomic
        // result (for example, Conversation.conversationDirectPeer → Person).
        // Seed only those referenced entities' class/status first, still in
        // this transaction, so range validation is real and the final upsert
        // can add all remaining properties and links atomically.
        let planned_iris = entities.iter().filter_map(|entity| {
            entity_refs.get(&data_sync_entity_key(entity)).map(|iri| (iri.clone(), entity))
        }).collect::<std::collections::HashMap<_, _>>();
        let planned_refs = entity_refs.clone();
        let mut referenced_planned_iris = std::collections::BTreeSet::new();
        for entity in entities.iter() {
            let Some(properties) = entity.properties.as_object() else { continue };
            for value in properties.values() {
                let mut references = std::collections::BTreeSet::new();
                collect_planned_iri_references(value, &planned_refs, &mut references);
                for target_iri in references {
                    if planned_iris.contains_key(&target_iri) { referenced_planned_iris.insert(target_iri); }
                }
            }
        }
        for planned_iri in referenced_planned_iris {
            let entity = planned_iris.get(&planned_iri).ok_or_else(|| "planned DataSync reference was lost".to_string())?;
            let identity = data_sync_entity_key(entity);
            if entity.resolve_unique.is_some()
                && !known_targets.contains_key(&identity)
                && !stale_targets.contains_key(&identity)
            {
                continue;
            }
            if crate::owl::get_iri_property(conn, &planned_iri, "rdf:type").map_err(|error| error.to_string())?.is_none() {
                // A message may reference its group before the normal entity pass.
                // Never seed that conversation with a technical key or sender name.
                let label = if whatsapp_titles::group(data_source_iri, entity, &raw).is_some() {
                    whatsapp_titles::GENERIC
                } else if let Some(name) = direct_label(entity) {
                    name
                } else {
                    entity.properties.get("label").and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty()).unwrap_or(&entity.external_id)
                };
                Individual::new(&planned_iri).assert(conn, &entity.class_iri, label, "sync_alt", "data_sync")
                    .map_err(|error| format!("assert planned reference entity: {error}"))?;
                let status = data_sync_initial_status_iri(conn, &entity.class_iri,
                    entity.properties.get("foundation:hasStatus"), &std::collections::HashMap::new())?;
                Individual::new(&planned_iri).add_property(conn, "foundation:hasStatus", vec![Object::Iri(status)], "data_sync")
                    .map_err(|error| format!("status planned reference entity: {error}"))?;
                seeded_reference_shells.insert(planned_iri.clone());
            } else if !crate::owl::is_instance_of(conn, &planned_iri, &entity.class_iri) {
                let conflict = if guarded_batch { "datasync_identity_conflict: " } else { "" };
                return Err(format!("{conflict}planned DataSync reference IRI {planned_iri} is occupied by the wrong class"));
            }
        }
        // Validate requested unique criteria without creating shells first.
        for entity in entities {
            let identity = (entity.class_iri.clone(), entity.external_id.clone());
            if !stale_targets.contains_key(&identity) {
                if let Some(resolution) = &entity.resolve_unique {
                    let criteria = resolve_datasync_unique_criteria(&resolution.criteria, &planned_refs)?;
                    for criterion in &criteria {
                        validate_requested_unique_criterion(conn, entity, criterion, resolution.require_single_value, &planned_refs, &planned_iris)?;
                    }
                    if known_targets.contains_key(&identity) {
                    let actual = crate::core_ontology::data_sync::find_unique_entity_by_criteria_in_transaction(conn, &entity.class_iri, &criteria, resolution.require_single_value, resolution.create_on_ambiguous)?;
                    let expected = known_targets.get(&identity).expect("known target checked");
                    if actual.as_ref().is_some_and(|target| target != expected) {
                        let conflict = if entity.require_compatible_existing_properties.is_empty() { "" } else { "datasync_identity_conflict: " };
                        return Err(format!("{conflict}resolve_unique conflicts with SyncRecord target {expected}"));
                    }
                    }
                }
            }
        }
        for left_index in 0..entities.len() {
            if stale_targets.contains_key(&(entities[left_index].class_iri.clone(), entities[left_index].external_id.clone())) { continue; }
            let Some(left_resolution) = &entities[left_index].resolve_unique else { continue };
            for right_index in (left_index + 1)..entities.len() {
                if stale_targets.contains_key(&(entities[right_index].class_iri.clone(), entities[right_index].external_id.clone())) { continue; }
                let Some(right_resolution) = &entities[right_index].resolve_unique else { continue };
                let left_class = &entities[left_index].class_iri;
                let right_class = &entities[right_index].class_iri;
                let left_criteria = resolve_datasync_unique_criteria(&left_resolution.criteria, &planned_refs)?;
                let right_criteria = resolve_datasync_unique_criteria(&right_resolution.criteria, &planned_refs)?;
                let left_can_match_right = crate::core_ontology::data_sync::is_subclass_or_equal_checked(conn, right_class, left_class)?;
                let right_can_match_left = crate::core_ontology::data_sync::is_subclass_or_equal_checked(conn, left_class, right_class)?;
                let shared_candidate = (left_can_match_right && left_criteria.iter().map(|criterion| {
                    requested_unique_criterion_matches(conn, &entities[right_index], criterion, &planned_refs, &planned_iris)
                }).collect::<Result<Vec<_>, _>>()?.into_iter().any(|matches| matches))
                    || (right_can_match_left && right_criteria.iter().map(|criterion| {
                        requested_unique_criterion_matches(conn, &entities[left_index], criterion, &planned_refs, &planned_iris)
                    }).collect::<Result<Vec<_>, _>>()?.into_iter().any(|matches| matches));
                if shared_candidate {
                    return Err("resolve_unique batch contains multiple entities claiming the same exact identity candidate".into());
                }
            }
        }
        let mut entity_iris = Vec::with_capacity(entities.len());
        let mut entity_refs = entity_refs.clone();
        let mut preserve_existing_entities = std::collections::HashSet::new();
        for entity in entities {
            let class_local = entity.class_iri.rsplit(':').next().unwrap_or(&entity.class_iri);
            let (entity_iri, reused_unique_entity) = if let Some(target) = stale_targets.get(&(entity.class_iri.clone(), entity.external_id.clone())) {
                (target.clone(), false)
            } else if let Some(target) = known_targets.get(&(entity.class_iri.clone(), entity.external_id.clone())) {
                (target.clone(), entity.resolve_unique.is_some())
            } else if let Some(resolution) = &entity.resolve_unique {
                let (target, reused) = resolved_unique_targets.get(&(entity.class_iri.clone(), entity.external_id.clone()))
                    .cloned().ok_or_else(|| "resolved unique identity is missing".to_string())?;
                if reused || seeded_reference_shells.contains(&target) {
                    (target, reused)
                } else {
                    let label = direct_label(entity).or_else(|| entity.properties.get("label").and_then(Value::as_str))
                        .filter(|value| !value.trim().is_empty()).unwrap_or(&entity.external_id);
                    let create_class_iri = resolution.create_class_iri.as_deref().unwrap_or(&entity.class_iri);
                    let initial_status = data_sync_initial_status_iri(conn, create_class_iri,
                        entity.properties.get("foundation:hasStatus"), &entity_refs)?;
                    if let (Some(property_iri), Some(value)) = (&resolution.legacy_property_iri, &resolution.legacy_value) {
                        (crate::core_ontology::data_sync::resolve_or_create_unique_entity_in_transaction(
                            conn, &entity.class_iri, property_iri, value, &resolution.create_iri, label,
                            resolution.require_single_value, &initial_status,
                        )?, false)
                    } else {
                        (crate::core_ontology::data_sync::create_unique_entity_shell_in_transaction(
                            conn, create_class_iri, &target, label, &initial_status,
                        )?, false)
                    }
                }
            } else {
                (entity.target_iri.clone().unwrap_or_else(|| {
                    crate::core_ontology::data_sync::build_deterministic_iri(
                        &sync_namespace, class_local, &entity.external_id,
                    )
                }), false)
            };
            let identity = (entity.class_iri.clone(), entity.external_id.clone());
            if reused_unique_entity
                && entity.resolve_unique.as_ref().is_some_and(|resolution| resolution.preserve_existing_on_reuse)
            {
                if !entity.replace_properties.is_empty() {
                    return Err("replace_properties is not allowed when preserving an entity reused by resolve_unique".into());
                }
                preserve_existing_entities.insert(identity.clone());
            }
            if let Some(existing) = entity_refs.get(&identity) {
                if existing != &entity_iri {
                    return Err("resolved entity identity changed during atomic upsert".to_string());
                }
            } else {
                entity_refs.insert(identity, entity_iri);
            }
        }
        for entity in entities {
            let entity_iri = entity_refs
                .get(&(entity.class_iri.clone(), entity.external_id.clone()))
                .cloned()
                .ok_or_else(|| "atomic result identity resolution was lost".to_string())?;
            validate_compatible_existing_properties(conn, entity, &entity_iri, &entity_refs)?;
            if stale_targets.contains_key(&(entity.class_iri.clone(), entity.external_id.clone())) {
                eprintln!("[DATASYNC] RAW {raw_record_iri}: skipped stale catalog update for {entity_iri}");
                entity_iris.push(entity_iri);
                continue;
            }
            let preserve_existing = preserve_existing_entities.contains(&(entity.class_iri.clone(), entity.external_id.clone()));
            let group = whatsapp_titles::group(data_source_iri, entity, &raw);
            let peer_title = direct.as_ref().filter(|d| d.label(entity).is_some());
            let label = if group.is_some() {
                whatsapp_titles::GENERIC.to_string()
            } else if let Some(name) = direct_label(entity) {
                name.to_owned()
            } else {
                entity.properties.get("label").and_then(Value::as_str).filter(|value| !value.trim().is_empty())
                    .unwrap_or(&entity.external_id).to_string()
            };
            let already_exists = crate::owl::get_iri_property(conn, &entity_iri, "rdf:type")
                .map_err(|error| error.to_string())?.is_some();
            let skip_older_revision = if already_exists {
                if let Some((property, incoming_revision)) = &entity.revision_guard {
                    let existing = crate::owl::query_by_entity_predicate(conn, &entity_iri, property)
                        .map_err(|error| error.to_string())?
                        .triples
                        .into_iter()
                        .filter_map(|triple| triple.object.as_literal())
                        .collect::<Vec<_>>();
                    if existing.len() > 1 {
                        return Err(format!("revision property {} has multiple values", property));
                    }
                    if let Some(current) = existing.first() {
                        let current = chrono::DateTime::parse_from_rfc3339(current)
                            .map_err(|_| format!("existing revision property {} is not RFC3339", property))?;
                        let incoming = chrono::DateTime::parse_from_rfc3339(incoming_revision)
                            .map_err(|_| format!("incoming revision property {} is not RFC3339", property))?;
                        current >= incoming
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if skip_older_revision {
                crate::core_ontology::data_sync::upsert_sync_record(
                    conn, data_source_iri, &sync_namespace, &entity.external_id, &entity_iri,
                ).map_err(|error| format!("upsert_sync_record: {}", error))?;
                crate::core_ontology::data_sync::set_sync_record_raw_provenance(conn, data_source_iri, &sync_namespace, &entity.external_id, raw_record_iri, false)?;
                entity_iris.push(entity_iri);
                continue;
            }
            if !already_exists {
                Individual::new(&entity_iri).assert(
                    conn, &entity.class_iri, &label, "sync_alt", "data_sync",
                ).map_err(|error| format!("assert entity: {}", error))?;
                let initial_status = data_sync_initial_status_iri(
                    conn,
                    &entity.class_iri,
                    entity.properties.get("foundation:hasStatus"),
                    &entity_refs,
                )?;
                Individual::new(&entity_iri).add_property(
                    conn, "foundation:hasStatus", vec![Object::Iri(initial_status)], "data_sync",
                ).map_err(|error| format!("entity hasStatus: {}", error))?;
            } else {
                if !preserve_existing {
                    // An explicit target may be linked without changing its label.
                    // Only update it when the caller supplied a label.
                    if group.is_none() && peer_title.is_none() && (entity.target_iri.is_none() || entity.properties.get("label").is_some()) {
                        Individual::new(&entity_iri).add_property(
                            conn, "rdfs:label", vec![Object::Literal {
                                value: label, datatype: Some("xsd:string".to_string()), language: None,
                            }], "data_sync",
                        ).map_err(|error| format!("update label: {}", error))?;
                    }
                    if let Some(status_value) = entity.properties.get("foundation:hasStatus") {
                        let status = data_sync_initial_status_iri(
                            conn,
                            &entity.class_iri,
                            Some(status_value),
                            &entity_refs,
                        )?;
                        crate::owl::replace_all_property_iris(
                            conn,
                            &entity_iri,
                            "foundation:hasStatus",
                            &[status.as_str()],
                            "data_sync",
                        )
                        .map_err(|error| format!("update entity hasStatus: {error}"))?;
                    }
                } else {
                    let existing_labels = crate::owl::query_by_entity_predicate(conn, &entity_iri, "rdfs:label")
                        .map_err(|error| error.to_string())?.triples;
                    if existing_labels.is_empty() {
                        Individual::new(&entity_iri).add_property(
                            conn, "rdfs:label", vec![Object::Literal {
                                value: label, datatype: Some("xsd:string".to_string()), language: None,
                            }], "data_sync",
                        ).map_err(|error| format!("set missing label: {error}"))?;
                    }
                    if entity.properties.get("foundation:hasStatus").is_some()
                        && crate::owl::query_by_entity_predicate(conn, &entity_iri, "foundation:hasStatus")
                        .map_err(|error| error.to_string())?.triples.is_empty()
                    {
                        let status = data_sync_initial_status_iri(
                            conn, &entity.class_iri, entity.properties.get("foundation:hasStatus"), &entity_refs,
                        )?;
                        Individual::new(&entity_iri).add_property(conn, "foundation:hasStatus", vec![Object::Iri(status)], "data_sync")
                            .map_err(|error| format!("set missing entity hasStatus: {error}"))?;
                    }
                }
            }
            if let Some(properties) = entity.properties.as_object() {
                for (predicate, value) in properties {
                    if predicate == "label" || predicate == "foundation:hasStatus" { continue; }
                    let objects = json_property_objects(value, &entity_refs)
                        .map_err(|error| format!("property {}: {}", predicate, error))?;
                    if preserve_existing && !crate::owl::query_by_entity_predicate(conn, &entity_iri, predicate)
                        .map_err(|error| error.to_string())?.triples.is_empty()
                    {
                        continue;
                    }
                    let replace = entity.replace_properties.iter().any(|property| property == predicate);
                    if replace && objects.iter().all(|object| object.as_iri().is_some()) {
                        let iris = objects.iter().filter_map(Object::as_iri).collect::<Vec<_>>();
                        crate::owl::replace_all_property_iris(conn, &entity_iri, predicate, &iris, "data_sync")
                            .map_err(|error| format!("replace property {}: {}", predicate, error))?;
                    } else if replace && objects.iter().all(Object::is_literal) {
                        Individual::new(&entity_iri)
                            .replace_property_literals(conn, predicate, objects, "data_sync")
                            .map_err(|error| format!("replace property {}: {}", predicate, error))?;
                    } else if replace {
                        return Err(format!("replacement property {} has mixed or unsupported object types", predicate));
                    } else if !objects.is_empty() {
                        Individual::new(&entity_iri).add_property(
                            conn, predicate, objects, "data_sync",
                        ).map_err(|error| format!("set property {}: {}", predicate, error))?;
                    }
                }
                if group.is_none() && peer_title.is_none() && entity.replace_properties.iter().any(|property| property == "label" || property == "rdfs:label") {
                    let label_value = entity.properties.get("label").and_then(Value::as_str).unwrap_or(&entity.external_id);
                    Individual::new(&entity_iri)
                        .replace_property_literals(conn, "rdfs:label", vec![Object::Literal {
                            value: label_value.to_string(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        }], "data_sync")
                        .map_err(|error| format!("replace label: {}", error))?;
                }
            }
            let record = crate::core_ontology::data_sync::upsert_sync_record(
                conn, data_source_iri, &sync_namespace, &entity.external_id, &entity_iri,
            ).map_err(|error| format!("upsert_sync_record: {}", error))?;
            if let Some(chat) = group {
                whatsapp_titles::apply(conn, &raw, chat, &entity_iri, &record)?;
            } else if let Some(peer) = peer_title {
                peer.refine(conn, &entity_iri)?;
            }
            crate::core_ontology::data_sync::set_sync_record_raw_provenance(conn, data_source_iri, &sync_namespace, &entity.external_id, raw_record_iri, true)?;
            entity_iris.push(entity_iri);
        }
        // Another result in the same batch may resolve to the same target.
        // Recheck after all entity writes before committing the RAW state.
        for entity in entities.iter().filter(|entity| !entity.require_compatible_existing_properties.is_empty()) {
            let entity_iri = entity_refs.get(&data_sync_entity_key(entity))
                .ok_or_else(|| "atomic result identity resolution was lost".to_string())?;
            validate_compatible_existing_properties(conn, entity, entity_iri, &entity_refs)?;
        }
        if complete_raw {
            let entity_refs: Vec<&str> = entity_iris.iter().map(String::as_str).collect();
            crate::core_ontology::data_sync::mark_raw_transformed(conn, raw_record_iri, &entity_refs)
                .map_err(|error| format!("mark_raw_transformed: {}", error))?;
        } else {
            // Keep the exact durable result linked while the source still needs
            // acknowledgement. The RAW stays Pending and can be retried.
            let mut linked = crate::owl::query_by_entity_predicate(
                conn,
                raw_record_iri,
                "foundation:transformedInto",
            )
            .map_err(|error| error.to_string())?
            .triples
            .into_iter()
            .filter_map(|triple| triple.object.as_iri().map(str::to_string))
            .collect::<std::collections::BTreeSet<_>>();
            linked.extend(entity_iris.iter().cloned());
            let linked = linked.iter().map(String::as_str).collect::<Vec<_>>();
            crate::owl::replace_all_property_iris(
                conn,
                raw_record_iri,
                "foundation:transformedInto",
                &linked,
                "data_sync",
            )
            .map_err(|error| format!("link pending RawDataRecord result: {error}"))?;
        }
        serde_json::to_string(&entity_iris).map_err(|error| error.to_string())
    })
}

/// Complete a staged item after its source confirms acknowledgement.
pub(crate) fn complete_raw_after_source_ack(
    conn: &mut Connection,
    data_source_iri: &str,
    raw_record_iri: &str,
) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, raw_record_iri)?;
        if raw.data_source_iri.as_deref() != Some(data_source_iri) {
            return Err("RawDataRecord does not belong to the acknowledgement DataSource".into());
        }
        if raw.transform_status.as_deref()
            == Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)
        {
            return Ok(());
        }
        if raw.transform_status.as_deref()
            != Some(crate::core_ontology::data_sync::STATUS_PENDING)
        {
            return Err("RawDataRecord is not Pending after source acknowledgement".into());
        }
        let results = crate::owl::query_by_entity_predicate(
            conn,
            raw_record_iri,
            "foundation:transformedInto",
        )
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .filter_map(|triple| triple.object.as_iri().map(str::to_string))
        .collect::<std::collections::BTreeSet<_>>();
        if results.is_empty() {
            return Err("RawDataRecord has no durable domain result after source acknowledgement".into());
        }
        let result_refs = results.iter().map(String::as_str).collect::<Vec<_>>();
        crate::core_ontology::data_sync::mark_raw_transformed(
            conn,
            raw_record_iri,
            &result_refs,
        )
    })
}

/// Store a retry deadline after source acknowledgement fails.
pub(crate) fn defer_raw_after_source_ack_failure(
    conn: &mut Connection,
    data_source_iri: &str,
    raw_record_iri: &str,
) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, raw_record_iri)?;
        if raw.data_source_iri.as_deref() != Some(data_source_iri) {
            return Err("RawDataRecord does not belong to the acknowledgement DataSource".into());
        }
        if raw.transform_status.as_deref()
            != Some(crate::core_ontology::data_sync::STATUS_PENDING)
        {
            return Ok(());
        }
        crate::core_ontology::data_sync::defer_raw_retry_in_transaction(
            conn,
            data_source_iri,
            raw_record_iri,
            "source_acknowledgement_failed",
            chrono::Utc::now(),
        )
    })
}

fn data_sync_initial_status_iri(
    conn: &Connection,
    class_iri: &str,
    configured_value: Option<&Value>,
    entity_refs: &std::collections::HashMap<(String, String), String>,
) -> Result<String, String> {
    let allowed = crate::owl::get_all_iri_properties(conn, class_iri, "foundation:allowedStatus")
        .map_err(|error| error.to_string())?;
    if allowed.is_empty() {
        return Err(format!(
            "DataSync cannot create {class_iri}: no foundation:allowedStatus is configured"
        ));
    }
    let status = if let Some(value) = configured_value {
        let values = json_property_objects(value, entity_refs)?;
        if values.len() != 1 {
            return Err("foundation:hasStatus must contain exactly one status IRI".into());
        }
        values[0]
            .as_iri()
            .ok_or_else(|| "foundation:hasStatus must reference a Status IRI".to_string())?
            .to_string()
    } else if allowed.iter().any(|iri| iri == "foundation:Pending") {
        "foundation:Pending".to_string()
    } else if allowed.len() == 1 {
        allowed[0].clone()
    } else {
        return Err(format!(
            "DataSync create for {class_iri} requires an explicit foundation:hasStatus because multiple statuses are allowed"
        ));
    };
    crate::core_ontology::status::validate_allowed_status(conn, class_iri, &status)
        .map_err(|error| format!("DataSync status validation: {error}"))?;
    Ok(status)
}

/// Upsert a domain entity from a RawDataRecord.
///
/// Without `target_iri`, builds a deterministic IRI via `build_deterministic_iri`;
/// with `target_iri`, adopts the existing individual in-place (preserves relationships
/// like `usesModel`). Runs `upsert_sync_record` and `mark_raw_transformed` in the same
/// write — all inside DbExecutor::write so the notify path fires normally.
pub async fn datasync_upsert_item_tool(args: &Value, app: Option<&AppHandle>) -> ToolResult {
    // @story foundation:UserStory_1773780719015
    // @ac foundation:AcceptanceCriterion_1780671708586
    // @ac foundation:AcceptanceCriterion_1780671708631
    // @ac foundation:AcceptanceCriterion_1780671708675
    // @ac foundation:AcceptanceCriterion_1780671708715
    let app = match app {
        Some(a) => a,
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("AppHandle required for datasync_upsert_item".to_string()),
                concept: None,
            }
        }
    };

    let data_source_iri = match args["data_source_iri"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("data_source_iri is required".to_string()),
                concept: None,
            }
        }
    };
    let raw_record_iri = match args["raw_record_iri"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("raw_record_iri is required".to_string()),
                concept: None,
            }
        }
    };
    let complete_raw = args.get("complete_raw").and_then(Value::as_bool).unwrap_or(true);
    let entities = match parse_datasync_upsert_entities(args) {
        Ok(entities) => entities,
        Err(error) => return tool_result(Err(error)),
    };

    let executor = app.state::<crate::owl::DbExecutor>();

    let raw_for_finalization = raw_record_iri.clone();
    let source_for_finalization = data_source_iri.clone();
    let result = executor
        .write(move |conn| write_datasync_entities(conn, &data_source_iri, &raw_record_iri, &entities, complete_raw))
        .await;
    if result.is_ok() && complete_raw {
        crate::data_sync::request_worker::retry_finalizations_for_raw(app, &raw_for_finalization, &source_for_finalization).await;
    }

    match result {
        Ok(entity_iris_json) => match serde_json::from_str::<Vec<String>>(&entity_iris_json) {
            Ok(entity_iris) => ToolResult {
                success: true,
                result: Some(serde_json::json!({
                    "entity_iri": entity_iris.first(),
                    "entity_iris": entity_iris,
                })),
                error: None,
                concept: None,
            },
            Err(error) => tool_result(Err(format!("invalid result from DataSync write: {}", error))),
        },
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e),
            concept: None,
        },
    }
}

/// Resolve and materialize media for an integrated-library event through that
/// source's authenticated adapter. The returned File IRIs are still linked only
/// by the subsequent atomic DataSync upsert.
pub async fn datasync_materialize_attachment_tool(
    args: &Value,
    app: Option<&AppHandle>,
) -> ToolResult {
    let Some(app) = app else {
        return tool_result(Err("AppHandle required for datasync_materialize_attachment".into()));
    };
    let source = match args["data_source_iri"].as_str().filter(|value| !value.is_empty()) {
        Some(value) => value,
        None => return tool_result(Err("data_source_iri is required".into())),
    };
    let raw = match args["raw_record_iri"].as_str().filter(|value| !value.is_empty()) {
        Some(value) => value,
        None => return tool_result(Err("raw_record_iri is required".into())),
    };
    let Some(executor) = app.try_state::<crate::owl::DbExecutor>() else {
        return tool_result(Err("data_sync_storage_unavailable".into()));
    };

    let source_iri = source.to_string();
    let provider = match executor.read(move |conn| {
        crate::owl::get_literal_property(
            conn,
            &source_iri,
            "foundation:integratedLibraryProvider",
        )
        .map_err(|error| error.to_string())
    }).await {
        Ok(Some(provider)) => provider,
        Ok(None) => return tool_result(Err("integrated_library_provider_missing".into())),
        Err(error) => return tool_result(Err(error)),
    };

    let result = match IntegratedLibraryAttachmentProvider::parse(&provider) {
        Ok(IntegratedLibraryAttachmentProvider::WhatsApp) => {
            let Some(service) = app.try_state::<crate::commands::whatsapp::WhatsAppService>() else {
                return tool_result(Err("integrated_library_adapter_unavailable".into()));
            };
            service
                .data_sync_materialize_staged_media(executor.inner(), source, raw)
                .await
        }
        Ok(IntegratedLibraryAttachmentProvider::Imap) => crate::imap::sync_worker::materialize_staged_attachments(
            executor.inner(),
            source,
            raw,
        )
        .await,
        Err(error) => return tool_result(Err(error.into())),
    };
    match result {
        Ok(file_iris) => tool_result(Ok(serde_json::json!({"file_iris": file_iris}))),
        Err(error) => tool_result(Err(error)),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum IntegratedLibraryAttachmentProvider {
    WhatsApp,
    Imap,
}

impl IntegratedLibraryAttachmentProvider {
    fn parse(value: &str) -> Result<Self, &'static str> {
        match value {
            "whatsapp" => Ok(Self::WhatsApp),
            "imap" => Ok(Self::Imap),
            _ => Err("integrated_library_provider_unsupported"),
        }
    }
}

#[cfg(test)]
mod integrated_library_attachment_provider_tests {
    #[test]
    fn provider_dispatch_is_explicit_and_rejects_unknown_values() {
        use super::IntegratedLibraryAttachmentProvider as Provider;
        assert_eq!(Provider::parse("whatsapp"), Ok(Provider::WhatsApp));
        assert_eq!(Provider::parse("imap"), Ok(Provider::Imap));
        assert_eq!(Provider::parse("email"), Err("integrated_library_provider_unsupported"));
        assert_eq!(Provider::parse(""), Err("integrated_library_provider_unsupported"));
    }
}

/// Set (and optionally dry-run) the transform script for a DataSource's CodeTask.
///
/// Flow:
///   1. Resolve DataSource → `foundation:transformAutomation` → CodeTask node.
///   2. Compile the candidate script with the same stubs as `script_validator`.
///      Invalid → return compile error, prior script is untouched.
///   3. `dry_run=true` → execute against real data with writes mocked; return
///      script output + intercepted write calls.  Nothing is persisted.
///   4. No `dry_run` → persist the new script via `DbExecutor::write` so the
///      notify path fires `foundation:script` and `script_validator` revalidates.
pub async fn datasync_set_transform_tool(args: &Value, app: Option<&AppHandle>) -> ToolResult {
    // @story foundation:UserStory_1780503991654
    // @ac foundation:AcceptanceCriterion_1780782437094
    // @ac foundation:AcceptanceCriterion_1780782437134
    // @ac foundation:AcceptanceCriterion_1780782437170
    // @ac foundation:AcceptanceCriterion_1780782437206
    let app = match app {
        Some(a) => a,
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("AppHandle required for datasync_set_transform".to_string()),
                concept: None,
            }
        }
    };

    let ds_iri = match args["data_source_iri"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("data_source_iri is required".to_string()),
                concept: None,
            }
        }
    };

    let script = match args["script"].as_str() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("script is required".to_string()),
                concept: None,
            }
        }
    };

    let dry_run = args["dry_run"].as_bool().unwrap_or(false);

    let requested_code_task_iri = args["code_task_iri"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    // Resolve DataSource → transformAutomation → the explicitly selected CodeTask.
    let executor = app.state::<crate::owl::DbExecutor>();
    let ds_iri_clone = ds_iri.clone();
    let requested_code_task_iri_for_lookup = requested_code_task_iri.clone();

    let resolve_result = executor
        .read(move |conn| {
            let auto_iri =
                crate::owl::get_iri_property(conn, &ds_iri_clone, "foundation:transformAutomation")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| {
                        format!("DataSource {} has no transformAutomation", ds_iri_clone)
                    })?;

            let node_iris = crate::owl::find_entities_with_property(
                conn,
                "foundation:partOfProcess",
                &auto_iri,
            )
            .map_err(|e| e.to_string())?;

            let code_task_iris = node_iris.into_iter().filter(|node_iri| {
                crate::owl::get_iri_property(conn, node_iri, "rdf:type")
                    .ok()
                    .flatten()
                    .as_deref()
                    == Some("foundation:automation_CodeTask")
            }).collect();

            select_transform_code_task(
                code_task_iris,
                requested_code_task_iri_for_lookup.as_deref(),
                &auto_iri,
            )
        })
        .await;

    let code_task_iri = match resolve_result {
        Ok(iri) => iri,
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(e),
                concept: None,
            }
        }
    };

    // Validate the candidate script with the same stubs as script_validator — guard is synchronous.
    if let Err(compile_err) = crate::process_automation::script_validator::compile_script(&script) {
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!("Script compilation error: {}", compile_err)),
            concept: None,
        };
    }

    if dry_run {
        // Execute the candidate script against real data with writes mocked.
        // We do NOT use run_automation (which persists control instances).
        let source_for_sample = ds_iri.clone();
        let sample_result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            executor.read(move |conn| {
                let (eligible, _) = crate::core_ontology::data_sync::list_eligible_raw_iris(
                    conn,
                    &source_for_sample,
                    1,
                    chrono::Utc::now(),
                    &std::collections::HashSet::new(),
                )?;
                Ok(eligible.into_iter().next())
            }),
        ).await;
        let sample_result = match sample_result {
            Ok(result) => result,
            Err(_) => return ToolResult {
                success: false,
                result: None,
                error: Some("Dry run timed out while selecting a pending RAW record. Retry or inspect Data Sync staging.".into()),
                concept: None,
            },
        };
        let raw_record_iri = match sample_result {
            Ok(Some(iri)) => iri,
            Ok(None) => {
                return ToolResult {
                    success: true,
                    result: Some(serde_json::json!({
                        "dry_run": true,
                        "script_output": null,
                        "intercepted_writes": [],
                        "note": "No eligible pending RawDataRecord is available for this DataSource",
                    })),
                    error: None,
                    concept: None,
                };
            }
            Err(error) => {
                return ToolResult {
                    success: false,
                    result: None,
                    error: Some(format!("Could not select a pending RawDataRecord: {error}")),
                    concept: None,
                };
            }
        };
        let script_clone = script.clone();
        let app_clone = app.clone();
        let handle = tokio::runtime::Handle::current();

        let execution = tokio::task::spawn_blocking(move || {
            let ctx = data_sync_transform_dry_run_context(&raw_record_iri);
            crate::process_automation::code_task::run_script_dry_run_collect(
                &script_clone,
                &ctx,
                &app_clone,
                &handle,
            )
        });
        let exec_result = match tokio::time::timeout(
            std::time::Duration::from_secs(30), execution
        ).await {
            Ok(result) => result.map_err(|e| e.to_string()),
            Err(_) => return ToolResult {
                success: false,
                result: None,
                error: Some("Dry run timed out during script evaluation. Inspect the script and its read operations.".into()),
                concept: None,
            },
        };

        return match exec_result {
            Ok(Ok((output, intercepted))) => {
                if intercepted.is_empty() && output.is_empty() {
                    ToolResult {
                        success: true,
                        result: Some(serde_json::json!({
                            "dry_run": true,
                            "script_output": null,
                            "intercepted_writes": [],
                            "note": "Script is valid but no pending records found to exercise",
                        })),
                        error: None,
                        concept: None,
                    }
                } else {
                    ToolResult {
                        success: true,
                        result: Some(serde_json::json!({
                            "dry_run": true,
                            "script_output": output,
                            "intercepted_writes": intercepted,
                        })),
                        error: None,
                        concept: None,
                    }
                }
            }
            Ok(Err(e)) => ToolResult {
                success: false,
                result: None,
                error: Some(format!("dry_run execution error: {}", e)),
                concept: None,
            },
            Err(e) => ToolResult {
                success: false,
                result: None,
                error: Some(format!("dry_run task error: {}", e)),
                concept: None,
            },
        };
    }

    // Persist the validated script on the CodeTask via DbExecutor::write so the
    // notify path fires foundation:script and script_validator revalidates.
    let code_task_iri_clone = code_task_iri.clone();
    let script_clone = script.clone();
    let write_result = executor
        .write(move |conn| {
            Individual::new(&code_task_iri_clone)
                .add_property(
                    conn,
                    "foundation:script",
                    vec![Object::Literal {
                        value: script_clone,
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "datasync_set_transform",
                )
                .map_err(|e| e.to_string())?;
            Ok(code_task_iri_clone)
        })
        .await;

    match write_result {
        Ok(iri) => {
            crate::commands::log_backend(
                "info",
                &format!("[datasync] set_transform: persisted new script on {}", iri),
            );
            ToolResult {
                success: true,
                result: Some(serde_json::json!({
                    "code_task_iri": iri,
                    "persisted": true,
                })),
                error: None,
                concept: None,
            }
        }
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e),
            concept: None,
        },
    }
}

#[cfg(test)]
mod transform_dry_run_context_tests {
    use super::*;

    #[test]
    fn transform_script_selection_requires_explicit_choice_for_multiple_code_tasks() {
        let tasks = vec!["foundation:CodeTask_transform".to_string(), "foundation:CodeTask_ack".to_string()];
        let error = select_transform_code_task(tasks.clone(), None, "foundation:Automation_fixture").unwrap_err();
        assert!(error.contains("multiple CodeTask nodes"), "{error}");
        assert_eq!(
            select_transform_code_task(tasks.clone(), Some("foundation:CodeTask_ack"), "foundation:Automation_fixture").unwrap(),
            "foundation:CodeTask_ack"
        );
        assert!(select_transform_code_task(tasks, Some("foundation:CodeTask_outside"), "foundation:Automation_fixture").unwrap_err().contains("is not part of transformAutomation"));
    }

    #[test]
    fn dry_run_context_preserves_the_raw_record_input() {
        let context = data_sync_transform_dry_run_context("foundation:RawDataRecord_fixture");
        assert_eq!(
            context.get("inputIRIs").map(String::as_str),
            Some("foundation:RawDataRecord_fixture")
        );
        assert_eq!(context.get("dryRun").map(String::as_str), Some("true"));
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::owl::{Individual, Object};

    const STATUS_ERROR: &str = "foundation:Status_1781300928559";
    const STATUS_TRANSFORMED: &str = "foundation:Status_1781300928585";

    /// Object properties refuse to point at an IRI that isn't in the graph, so the
    /// DataSource and the status individuals have to exist before a record links them.
    fn ensure(conn: &mut Connection, iri: &str, class: &str) {
        if crate::owl::get_iri_property(conn, iri, "rdf:type")
            .ok()
            .flatten()
            .is_none()
        {
            Individual::new(iri)
                .assert(conn, class, iri, "https://example.com/icon.png", "test")
                .expect("ensure");
        }
    }

    fn record(conn: &mut Connection, iri: &str, class: &str, ds: &str, status: &str) {
        ensure(conn, ds, "foundation:DataSource");
        ensure(conn, status, "foundation:Status");
        let ind = Individual::new(iri);
        ind.assert(conn, class, iri, "https://example.com/icon.png", "test")
            .expect("assert");
        ind.add_property(
            conn,
            "foundation:belongsToDataSource",
            vec![Object::Iri(ds.to_string())],
            "test",
        )
        .expect("ds link");
        ind.add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri(status.to_string())],
            "test",
        )
        .expect("status");
    }

    fn setup(conn: &mut Connection) {
        for (iri, ptype, range) in [
            ("foundation:belongsToDataSource", "object", "owl:Thing"),
            ("foundation:hasStatus", "object", "owl:Thing"),
            ("foundation:rawPayload", "datatype", "xsd:string"),
            ("foundation:transformError", "datatype", "xsd:string"),
        ] {
            let call = crate::ai::functions::ToolCall {
                name: "define_property".to_string(),
                arguments: serde_json::json!({"operations": [
                    {"iri": iri, "label": iri, "property_type": ptype, "range": range}
                ]}),
            };
            let r = crate::ai::functions::execute_tool(conn, &call, None, None);
            assert!(r.success, "define_property {}: {:?}", iri, r.error);
        }
        for class in [
            "foundation:RawDataRecord",
            "foundation:SyncRecord",
            "foundation:DataSource",
            "foundation:Status",
        ] {
            let call = crate::ai::functions::ToolCall {
                name: "define_class".to_string(),
                arguments: serde_json::json!({"operations": [{
                    "iri": class, "label": class, "icon": "https://example.com/icon.png", "super_classes": ["owl:Thing"],
                    "add_properties": ["foundation:belongsToDataSource", "foundation:hasStatus"]
                }]}),
            };
            let r = crate::ai::functions::execute_tool(conn, &call, None, None);
            assert!(r.success, "define_class {}: {:?}", class, r.error);
        }
    }

    #[test]
    fn scan_skips_a_sync_record_that_is_also_in_error() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let ds = "foundation:DataSource_scan";
        record(
            &mut conn,
            "foundation:RawDataRecord_bad",
            "foundation:RawDataRecord",
            ds,
            STATUS_ERROR,
        );
        record(
            &mut conn,
            "foundation:SyncRecord_bad",
            "foundation:SyncRecord",
            ds,
            STATUS_ERROR,
        );

        let found =
            crate::core_ontology::data_sync::error_records_of_source(&conn, ds).expect("scan");

        assert_eq!(
            found,
            vec!["foundation:RawDataRecord_bad".to_string()],
            "a failed SyncRecord must never be requeued as raw data"
        );
    }

    #[test]
    fn scan_ignores_records_that_already_transformed() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let ds = "foundation:DataSource_ok";
        record(
            &mut conn,
            "foundation:RawDataRecord_done",
            "foundation:RawDataRecord",
            ds,
            STATUS_TRANSFORMED,
        );

        assert!(
            crate::core_ontology::data_sync::error_records_of_source(&conn, ds)
                .expect("scan")
                .is_empty()
        );
    }

    #[test]
    fn validate_retryable_accepts_an_error_record_and_returns_its_source() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let ds = "foundation:DataSource_v";
        record(
            &mut conn,
            "foundation:RawDataRecord_v",
            "foundation:RawDataRecord",
            ds,
            STATUS_ERROR,
        );

        let resolved = crate::core_ontology::data_sync::validate_retryable(
            &conn,
            "foundation:RawDataRecord_v",
        )
        .expect("retryable");

        assert_eq!(resolved, ds);
    }

    #[test]
    fn validate_retryable_refuses_a_healthy_record() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let ds = "foundation:DataSource_v2";
        record(
            &mut conn,
            "foundation:RawDataRecord_ok",
            "foundation:RawDataRecord",
            ds,
            STATUS_TRANSFORMED,
        );

        let err = crate::core_ontology::data_sync::validate_retryable(
            &conn,
            "foundation:RawDataRecord_ok",
        )
        .expect_err("must refuse");

        assert!(err.contains("only Error records"), "{}", err);
    }

    #[test]
    fn validate_retryable_refuses_something_that_is_not_a_raw_record() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let ds = "foundation:DataSource_v3";
        record(
            &mut conn,
            "foundation:SyncRecord_x",
            "foundation:SyncRecord",
            ds,
            STATUS_ERROR,
        );

        let err =
            crate::core_ontology::data_sync::validate_retryable(&conn, "foundation:SyncRecord_x")
                .expect_err("must refuse");

        assert!(err.contains("is not a RawDataRecord"), "{}", err);
    }

    #[test]
    fn raw_record_page_preserves_counts_filter_and_cursor() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        for mut operation in [
            serde_json::json!({
                "iri": "foundation:externalId",
                "label": "External ID",
                "property_type": "datatype",
                "range": "xsd:string",
                "domains": ["foundation:RawDataRecord"]
            }),
            serde_json::json!({
                "iri": "foundation:receivedAt",
                "label": "Received At",
                "property_type": "datatype",
                "range": "xsd:dateTime",
                "domains": ["foundation:RawDataRecord"]
            }),
            serde_json::json!({
                "iri": "foundation:retryCount",
                "label": "Retry Count",
                "property_type": "datatype",
                "range": "xsd:integer",
                "domains": ["foundation:RawDataRecord"]
            }),
        ] {
            if operation["range"] == "xsd:integer" {
                operation["unit"] = serde_json::json!("unit:UNITLESS");
            }
            let call = crate::ai::functions::ToolCall {
                name: "define_property".to_string(),
                arguments: serde_json::json!({"operations": [operation]}),
            };
            let result = crate::ai::functions::execute_tool(&mut conn, &call, None, None);
            assert!(result.success, "define raw summary property: {:?}", result.error);
        }
        let ds = "foundation:DataSource_page";
        record(
            &mut conn,
            "foundation:RawDataRecord_1",
            "foundation:RawDataRecord",
            ds,
            STATUS_ERROR,
        );
        record(
            &mut conn,
            "foundation:RawDataRecord_2",
            "foundation:RawDataRecord",
            ds,
            STATUS_TRANSFORMED,
        );
        let second = Individual::new("foundation:RawDataRecord_2");
        second
            .add_property(
                &mut conn,
                "foundation:externalId",
                vec![Object::Literal {
                    value: "fixture-2".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "test",
            )
            .expect("external ID");
        second
            .add_property(
                &mut conn,
                "foundation:receivedAt",
                vec![Object::DateTime("2026-12-20T00:00:00+00:00".into())],
                "test",
            )
            .expect("received at");
        second
            .add_property(
                &mut conn,
                "foundation:retryCount",
                vec![Object::Integer(3)],
                "test",
            )
            .expect("retry count");
        second
            .add_property(
                &mut conn,
                "foundation:externalId",
                vec![Object::Literal {
                    value: "fixture-2-alternate".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "test",
            )
            .expect("second external ID");
        second
            .replace_property_literals(
                &mut conn,
                "foundation:receivedAt",
                vec![Object::DateTime("2026-12-21T00:00:00+00:00".into())],
                "test",
            )
            .expect("replace received at");
        let expected_external_id =
            crate::owl::get_literal_property(&conn, "foundation:RawDataRecord_2", "foundation:externalId")
                .expect("read legacy external ID");
        let expected_received_at =
            crate::owl::get_literal_property(&conn, "foundation:RawDataRecord_2", "foundation:receivedAt")
                .expect("read current received at");
        record(
            &mut conn,
            "foundation:RawDataRecord_3",
            "foundation:RawDataRecord",
            ds,
            STATUS_ERROR,
        );

        let first =
            crate::core_ontology::data_sync::list_raw_records(&conn, ds, None, 2, None, None)
                .expect("first page");
        assert_eq!(first.records.len(), 2);
        assert!(first.has_more);
        assert!(first.next_cursor.is_some());
        assert_eq!(first.counts_by_status.get(STATUS_ERROR), Some(&2));
        assert_eq!(first.counts_by_status.get(STATUS_TRANSFORMED), Some(&1));
        let projected = first
            .records
            .iter()
            .find(|record| record.iri == "foundation:RawDataRecord_2")
            .expect("second record in first page");
        assert_eq!(projected.external_id, expected_external_id);
        assert_eq!(projected.received_at, expected_received_at);
        assert_eq!(projected.retry_count, Some(3));

        let second = crate::core_ontology::data_sync::list_raw_records(
            &conn,
            ds,
            None,
            2,
            Some(first.snapshot_tx),
            first.next_cursor,
        )
        .expect("second page");
        assert_eq!(second.snapshot_tx, first.snapshot_tx);
        assert_eq!(second.records.len(), 1);
        assert!(!second.has_more);

        let errors = crate::core_ontology::data_sync::list_raw_records(
            &conn,
            ds,
            Some(STATUS_ERROR),
            10,
            Some(first.snapshot_tx),
            None,
        )
        .expect("filtered page");
        assert_eq!(errors.records.len(), 2);
        assert!(errors
            .records
            .iter()
            .all(|record| record.transform_status == STATUS_ERROR));
        assert_eq!(errors.counts_by_status, first.counts_by_status);
    }

    #[test]
    fn raw_record_page_propagates_missing_status() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let ds = "foundation:DataSource_invalid";
        ensure(&mut conn, ds, "foundation:DataSource");
        let raw = Individual::new("foundation:RawDataRecord_without_status");
        raw.assert(
            &mut conn,
            "foundation:RawDataRecord",
            "invalid",
            "https://example.com/icon.png",
            "test",
        )
        .expect("assert raw");
        raw.add_property(
            &mut conn,
            "foundation:belongsToDataSource",
            vec![Object::Iri(ds.to_string())],
            "test",
        )
        .expect("source");

        let error =
            crate::core_ontology::data_sync::list_raw_records(&conn, ds, None, 10, None, None)
                .expect_err("missing status must not become an empty string");
        assert!(error.contains("foundation:hasStatus"), "{}", error);
    }
}

#[cfg(test)]
mod sync_run_tests {
    use super::*;
    use crate::core_ontology::data_sync::{finish_sync_run, start_sync_run};
    use crate::eavto::test_helpers::setup_test_db;

    fn setup(conn: &mut Connection) {
        let props: &[(&str, &str, &str)] = &[
            ("foundation:belongsToDataSource", "object", "owl:Thing"),
            ("foundation:hasStatus", "object", "owl:Thing"),
            ("foundation:hasStartTime", "datatype", "xsd:dateTime"),
            ("foundation:hasEndTime", "datatype", "xsd:dateTime"),
            ("foundation:runStagedCount", "datatype", "xsd:integer"),
            ("foundation:runFailedCount", "datatype", "xsd:integer"),
            ("foundation:runError", "datatype", "xsd:string"),
        ];
        for (iri, ptype, range) in props {
            let mut op = serde_json::json!(
                {"iri": iri, "label": iri, "property_type": ptype, "range": range}
            );
            // Numeric properties are required to declare a unit.
            if *range == "xsd:integer" {
                op["unit"] = serde_json::json!("unit:UNITLESS");
            }
            let call = crate::ai::functions::ToolCall {
                name: "define_property".to_string(),
                arguments: serde_json::json!({"operations": [op]}),
            };
            let r = crate::ai::functions::execute_tool(conn, &call, None, None);
            assert!(r.success, "define_property {}: {:?}", iri, r.error);
        }
        for class in [
            "foundation:SyncRun",
            "foundation:DataSource",
            "foundation:Status",
        ] {
            let call = crate::ai::functions::ToolCall {
                name: "define_class".to_string(),
                arguments: serde_json::json!({"operations": [{
                    "iri": class, "label": class, "icon": "https://example.com/icon.png",
                    "super_classes": ["owl:Thing"],
                    "add_properties": props.iter().map(|(i, _, _)| *i).collect::<Vec<_>>()
                }]}),
            };
            let r = crate::ai::functions::execute_tool(conn, &call, None, None);
            assert!(r.success, "define_class {}: {:?}", class, r.error);
        }
        // Icon names are validated against seeded icon entities; the bare test DB
        // has none, so the one this code uses has to exist here.
        conn.execute(
            "INSERT INTO triples (subject, predicate, object_value, object_type, tx, origin_id, created_at, retracted, is_current) \
             VALUES ('foundation:icon-material-symbols-name-sync', 'foundation:iconKey', 'sync', 'literal', 1, 1, 0, 0, 1)",
            [],
        ).expect("seed icon");

        for (iri, class) in [
            ("foundation:DataSource_t", "foundation:DataSource"),
            ("foundation:InProgress", "foundation:Status"),
            ("foundation:Completed", "foundation:Status"),
            ("foundation:Status_1781300928559", "foundation:Status"),
        ] {
            crate::owl::Individual::new(iri)
                .assert(conn, class, iri, "https://example.com/icon.png", "test")
                .expect("seed");
        }
    }

    #[test]
    fn a_run_is_visible_while_it_is_still_going() {
        let mut conn = setup_test_db();
        setup(&mut conn);

        start_sync_run(&mut conn, "foundation:DataSource_t").expect("start");

        let out = datasync_list_runs(&conn, &serde_json::json!({}))
            .result
            .expect("runs");
        assert_eq!(out["count"].as_u64().unwrap(), 1,
            "a run must be listed before it finishes — a crashed cycle is exactly what needs to show");
        assert_eq!(
            out["runs"][0]["status"].as_str().unwrap(),
            "foundation:InProgress"
        );
    }

    #[test]
    fn a_finished_run_carries_its_counts_and_outcome() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let run = start_sync_run(&mut conn, "foundation:DataSource_t").expect("start");

        finish_sync_run(&mut conn, &run, 42, 3, None).expect("finish");

        let out = datasync_list_runs(&conn, &serde_json::json!({}))
            .result
            .expect("runs");
        let first = &out["runs"][0];
        assert_eq!(first["status"].as_str().unwrap(), "foundation:Status_1781300928559");
        assert_eq!(first["staged_count"].as_i64().unwrap(), 42);
        assert_eq!(first["failed_count"].as_i64().unwrap(), 3);
        assert!(first["finished_at"].as_str().is_some());
        assert!(first["error"].is_null(), "no run-level error text was supplied");
    }

    #[test]
    fn a_failed_run_keeps_its_reason() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let run = start_sync_run(&mut conn, "foundation:DataSource_t").expect("start");

        finish_sync_run(&mut conn, &run, 0, 0, Some("HTTP 503 from the endpoint")).expect("finish");

        let out = datasync_list_runs(&conn, &serde_json::json!({}))
            .result
            .expect("runs");
        assert_eq!(
            out["runs"][0]["status"].as_str().unwrap(),
            "foundation:Status_1781300928559"
        );
        assert_eq!(
            out["runs"][0]["error"].as_str().unwrap(),
            "HTTP 503 from the endpoint"
        );
    }

    #[test]
    fn filtering_by_outcome_returns_only_that_outcome() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        let ok = start_sync_run(&mut conn, "foundation:DataSource_t").expect("start");
        finish_sync_run(&mut conn, &ok, 5, 0, None).expect("finish ok");
        let bad = start_sync_run(&mut conn, "foundation:DataSource_t").expect("start");
        finish_sync_run(&mut conn, &bad, 0, 0, Some("boom")).expect("finish bad");

        let failed = datasync_list_runs(
            &conn,
            &serde_json::json!({
                "status": "foundation:Status_1781300928559"
            }),
        )
        .result
        .expect("runs");

        assert_eq!(failed["count"].as_u64().unwrap(), 1);
        assert_eq!(failed["runs"][0]["error"].as_str().unwrap(), "boom");
    }

    #[test]
    fn filtering_by_source_excludes_other_sources() {
        let mut conn = setup_test_db();
        setup(&mut conn);
        crate::owl::Individual::new("foundation:DataSource_other")
            .assert(
                &mut conn,
                "foundation:DataSource",
                "other",
                "https://example.com/icon.png",
                "test",
            )
            .expect("seed");
        start_sync_run(&mut conn, "foundation:DataSource_t").expect("start");

        let out = datasync_list_runs(
            &conn,
            &serde_json::json!({
                "data_source_iri": "foundation:DataSource_other"
            }),
        )
        .result
        .expect("runs");

        assert_eq!(out["count"].as_u64().unwrap(), 0);
    }

    #[test]
    fn scoped_history_yields_only_to_live_work_on_its_source() {
        let gate = super::TransformRunGate::default();
        assert!(gate.try_request("wa"));
        assert!(!gate.try_request("wa"));
        assert!(gate.request("another", TransformOrigin::Automatic));
        assert!(!gate.live_waiting("wa"));
        assert!(!gate.request("wa", TransformOrigin::Automatic));
        assert!(gate.live_waiting("wa"));
        assert!(!gate.request("wa", TransformOrigin::Explicit));
        assert_eq!(gate.release("wa"), Some(TransformOrigin::Explicit));
        assert!(gate.request("wa", TransformOrigin::Automatic));
        assert!(!gate.try_request("wa"));
        assert!(gate.finish_run("wa").is_none());
        assert!(gate.try_request("wa"));
    }

    #[test]
    fn manual_arrival_during_scoped_release_retains_explicit_origin() {
        let gate = TransformRunGate::default();
        assert!(gate.try_request("source"));
        assert!(!gate.request("source", TransformOrigin::Automatic));
        let pending = gate.finish_run("source").unwrap();
        assert_eq!(pending, TransformOrigin::Automatic);
        assert!(!gate.request("source", TransformOrigin::Explicit));
        assert_eq!(gate.release_scoped("source", pending), TransformOrigin::Explicit);
        assert!(gate.request("source", TransformOrigin::Explicit));
    }

    #[test]
    fn transform_run_gate_coalesces_same_source_and_releases_for_resume() {
        let gate = TransformRunGate::default();
        assert!(gate.request("source-a", TransformOrigin::Automatic));
        assert!(!gate.request("source-a", TransformOrigin::Automatic));
        assert!(gate.request("source-b", TransformOrigin::Automatic));
        assert!(gate.finish_run("source-a").is_some());
        assert!(gate.finish_run("source-a").is_none());
        assert!(gate.request("source-a", TransformOrigin::Automatic));
        assert!(gate.finish_run("source-a").is_none());
        assert!(gate.finish_run("source-b").is_none());
    }

    #[test]
    fn transform_run_gate_preserves_event_arriving_during_no_progress_retry() {
        let gate = TransformRunGate::default();
        assert!(gate.request("source-a", TransformOrigin::Automatic));
        assert!(!gate.request("source-a", TransformOrigin::Automatic));
        assert!(gate.finish_run("source-a").is_some(), "first arrival requests one bounded retry");
        assert!(!gate.request("source-a", TransformOrigin::Automatic));
        assert!(gate.release("source-a").is_some(), "second arrival is returned to the caller for a follow-up run");
        assert!(gate.request("source-a", TransformOrigin::Automatic), "follow-up can acquire the released source gate");
        assert!(gate.finish_run("source-a").is_none());
    }
}

#[cfg(test)]
pub(crate) mod multi_entity_transform_tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;

    pub(crate) fn define(conn: &mut Connection, name: &str, args: Value) {
        let result = crate::ai::functions::execute_tool(
            conn,
            &crate::ai::functions::ToolCall { name: name.to_string(), arguments: args },
            None,
            None,
        );
        assert!(result.success, "{} failed: {:?}", name, result.error);
    }

    pub(crate) fn setup() -> (Connection, &'static str, &'static str) {
        let mut conn = setup_test_db();
        let properties = [
            ("foundation:belongsToDataSource", "object", "owl:Thing"),
            ("foundation:hasStatus", "object", "owl:Thing"),
            ("foundation:rawPayload", "datatype", "xsd:string"),
            ("foundation:transformError", "datatype", "xsd:string"),
            ("foundation:transformedInto", "object", "owl:Thing"),
            ("foundation:externalId", "datatype", "xsd:string"),
            ("foundation:rawNextRetryAt", "datatype", "xsd:dateTime"),
            ("foundation:mapsToThing", "object", "owl:Thing"),
            ("foundation:lastSyncedAt", "datatype", "xsd:dateTime"),
            ("foundation:syncStatus", "object", "owl:Thing"),
            ("test:linksTo", "object", "owl:Thing"),
            ("test:when", "datatype", "xsd:dateTime"),
        ];
        for (iri, property_type, range) in properties {
            define(&mut conn, "define_property", serde_json::json!({"operations": [{
                "iri": iri, "label": iri, "property_type": property_type, "range": range
            }]}));
        }
        define(&mut conn, "define_property", serde_json::json!({"operations": [{
            "iri": "foundation:retryCount", "label": "Retry Count", "property_type": "datatype",
            "range": "xsd:integer", "unit": "unit:UNITLESS"
        }]}));
        conn.execute(
            "INSERT INTO triples (subject, predicate, object_value, object_type, tx, origin_id, created_at, retracted, is_current) VALUES ('foundation:icon-material-symbols-name-sync_alt', 'foundation:iconKey', 'sync_alt', 'literal', 1, 1, 0, 0, 1)",
            [],
        ).expect("seed synthetic icon");
        for class in ["foundation:DataSource", "foundation:RawDataRecord", "foundation:SyncRecord", "foundation:Status", "test:Thing"] {
            let mut class_properties = properties.iter().map(|(iri, _, _)| *iri).collect::<Vec<_>>();
            if class == "foundation:RawDataRecord" {
                class_properties.push("foundation:retryCount");
            }
            define(&mut conn, "define_class", serde_json::json!({"operations": [{
                "iri": class, "label": class, "icon": "sync_alt", "super_classes": ["owl:Thing"],
                "add_properties": class_properties
            }]}));
        }
        for (iri, class) in [
            ("foundation:Pending", "foundation:Status"),
            ("foundation:Status_1781300928559", "foundation:Status"),
            ("foundation:Status_1781300928585", "foundation:Status"),
            ("foundation:Status_1781300928637", "foundation:Status"),
            ("foundation:Status_1773183515321", "foundation:Status"),
            ("foundation:Status_1797789231006", "foundation:Status"),
            ("foundation:DataSource_fixture", "foundation:DataSource"),
            ("foundation:RawDataRecord_fixture", "foundation:RawDataRecord"),
        ] {
            Individual::new(iri).assert(&mut conn, class, iri, "sync_alt", "fixture").expect("seed individual");
        }
        define(&mut conn, "define_class", serde_json::json!({"operations": [{
            "iri": "test:Thing", "label": "test:Thing", "icon": "sync_alt",
            "super_classes": ["owl:Thing"],
            "add_properties": properties.iter().map(|(iri, _, _)| *iri).collect::<Vec<_>>(),
            "allowed_statuses": ["foundation:Pending"]
        }]}));
        Individual::new("foundation:RawDataRecord_fixture").add_property(
            &mut conn, "foundation:belongsToDataSource", vec![Object::Iri("foundation:DataSource_fixture".into())], "fixture",
        ).expect("raw source");
        Individual::new("foundation:RawDataRecord_fixture").add_property(
            &mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture",
        ).expect("raw status");
        Individual::new("foundation:RawDataRecord_fixture").add_property(
            &mut conn, "foundation:rawPayload", vec![Object::Literal {
                value: "{\"synthetic\":true}".into(), datatype: Some("xsd:string".into()), language: None,
            }], "fixture",
        ).expect("raw payload");
        (conn, "foundation:DataSource_fixture", "foundation:RawDataRecord_fixture")
    }

    fn configure_direct_conversation_resolution(conn: &mut Connection) {
        for (iri, parent) in [
            ("foundation:AgentCapacity", "owl:Thing"),
            ("foundation:Person", "foundation:AgentCapacity"),
            ("foundation:Conversation", "owl:Thing"),
        ] {
            define(conn, "define_class", serde_json::json!({"operations": [{
                "iri": iri, "label": iri, "icon": "sync_alt", "super_classes": [parent],
                "add_properties": if iri == "foundation:Person" || iri == "foundation:Conversation" {
                    vec!["foundation:hasStatus"]
                } else { Vec::<&str>::new() },
                "allowed_statuses": if iri == "foundation:Person" {
                    vec!["foundation:Status_1797789231006"]
                } else if iri == "foundation:Conversation" {
                    vec!["foundation:Status_1773183515321"]
                } else { Vec::<&str>::new() }
            }]}));
        }
        define(conn, "define_property", serde_json::json!({"operations": [{
            "iri": "foundation:conversationDirectPeer", "label": "Direct peer",
            "property_type": "object", "range": "foundation:Person",
            "domains": ["foundation:Conversation"]
        }]}));
        define(conn, "define_property", serde_json::json!({"operations": [{
            "iri": "foundation:hasParticipant", "label": "Participant",
            "property_type": "object", "range": "foundation:Person",
            "domains": ["foundation:Conversation"]
        }]}));
        define(conn, "define_property", serde_json::json!({"operations": [{
            "iri": "foundation:name", "label": "Name",
            "property_type": "datatype", "range": "xsd:string",
            "domains": ["foundation:Person"]
        }]}));
        define(conn, "define_class", serde_json::json!({"operations": [{
            "iri": "foundation:Person", "label": "Person", "icon": "sync_alt",
            "super_classes": ["foundation:AgentCapacity"],
            "add_properties": ["foundation:hasStatus", "foundation:name"],
            "allowed_statuses": ["foundation:Status_1797789231006"]
        }]}));
        // Re-assert the Conversation class after defining its new property so
        // its allowlist and property domain are explicit in this fixture.
        define(conn, "define_class", serde_json::json!({"operations": [{
            "iri": "foundation:Conversation", "label": "Conversation", "icon": "sync_alt",
            "super_classes": ["owl:Thing"],
            "add_properties": ["foundation:conversationDirectPeer", "foundation:hasParticipant", "foundation:hasStatus"],
            "allowed_statuses": ["foundation:Status_1773183515321"]
        }]}));
        for person in [
            "foundation:Person_confirmed_a",
            "foundation:Person_confirmed_b",
            "foundation:Person_confirmed_c",
            "foundation:Person_confirmed_d",
        ] {
            Individual::new(person)
                .assert(conn, "foundation:Person", person, "sync_alt", "fixture")
                .expect("create confirmed synthetic Person");
        }
    }

    fn add_source_raw(conn: &mut Connection, source: &str, raw: &str) {
        Individual::new(source)
            .assert(conn, "foundation:DataSource", source, "sync_alt", "fixture")
            .unwrap();
        Individual::new(raw)
            .assert(conn, "foundation:RawDataRecord", raw, "sync_alt", "fixture")
            .unwrap();
        Individual::new(raw)
            .add_property(conn, "foundation:belongsToDataSource", vec![Object::Iri(source.into())], "fixture")
            .unwrap();
        Individual::new(raw)
            .add_property(conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture")
            .unwrap();
        Individual::new(raw)
            .add_property(conn, "foundation:rawPayload", vec![Object::Literal {
                value: "{\"synthetic\":true}".into(), datatype: Some("xsd:string".into()), language: None,
            }], "fixture")
            .unwrap();
    }

    mod whatsapp_title_tests {
        include!("whatsapp_title_tests.rs");
    }

    fn add_guard_raw(conn: &mut Connection, source: &str, raw: &str) {
        Individual::new(raw).assert(conn, "foundation:RawDataRecord", raw, "sync_alt", "fixture").unwrap();
        Individual::new(raw).add_property(conn, "foundation:belongsToDataSource", vec![Object::Iri(source.into())], "fixture").unwrap();
        Individual::new(raw).add_property(conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
    }

    fn guarded_message(conversation: &str, thread: &str, target: Option<&str>) -> Vec<DataSyncEntityWrite> {
        [
            serde_json::json!({"class_iri":"test:Thing", "external_id":conversation,
                "properties":{"label":conversation}}),
            serde_json::json!({"class_iri":"test:Thing", "external_id":thread,
                "properties":{"label":thread}}),
            serde_json::json!({"class_iri":"test:Thing", "external_id":"message",
                "target_iri":target,
                "properties":{"label":"message",
                    "test:linksTo":{"@entity":{"class_iri":"test:Thing","external_id":conversation}},
                    "test:thread":{"@entity":{"class_iri":"test:Thing","external_id":thread}}},
                "require_compatible_existing_properties":["test:linksTo", "test:thread"]}),
        ].iter().map(|value| parse_datasync_entity_write(value).unwrap()).collect()
    }

    fn configure_guard_fixture(conn: &mut Connection) {
        define(conn, "define_property", serde_json::json!({"operations":[{"iri":"test:thread",
            "label":"Thread", "property_type":"object", "range":"owl:Thing", "domains":["test:Thing"]}]}));
    }

    #[test]
    fn guarded_upsert_preserves_sync_target_and_rejects_conflicting_links_atomically() {
        let (mut conn, source, raw) = setup();
        configure_guard_fixture(&mut conn);
        let first = guarded_message("conversation-a", "thread-a", Some("test:existing-message"));
        let result: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, raw, &first, false).unwrap()).unwrap();
        assert_eq!(result[2], "test:existing-message");
        let retry = guarded_message("conversation-a", "thread-a", None);
        let repeated: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, raw, &retry, false).unwrap()).unwrap();
        assert_eq!(repeated, result, "source-scoped SyncRecord must select the existing target");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));

        for (raw_id, conversation, thread, predicate) in [
            ("test:raw-guard-conversation", "conversation-b", "thread-a", "test:linksTo"),
            ("test:raw-guard-thread", "conversation-a", "thread-b", "test:thread"),
        ] {
            add_guard_raw(&mut conn, source, raw_id);
            let error = write_datasync_entities(&mut conn, source, raw_id, &guarded_message(conversation, thread, None), true).unwrap_err();
            assert!(error.starts_with("datasync_identity_conflict:"), "{error}");
            assert!(error.contains(predicate), "{error}");
            assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw_id).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
            assert!(crate::owl::query_by_entity_predicate(&conn, raw_id, "foundation:transformedInto").unwrap().triples.is_empty());
        }
        assert_eq!(crate::owl::get_iri_property(&conn, "test:existing-message", "test:linksTo").unwrap().as_deref(), Some(result[0].as_str()));
        assert_eq!(crate::owl::get_iri_property(&conn, "test:existing-message", "test:thread").unwrap().as_deref(), Some(result[1].as_str()));
        let conflict_conversation = crate::core_ontology::data_sync::build_deterministic_iri("foundation", "Thing", "conversation-b");
        assert!(crate::owl::get_iri_property(&conn, &conflict_conversation, "rdf:type").unwrap().is_none(), "the prior shell must roll back");
    }

    #[test]
    fn guarded_upsert_keeps_source_identities_separate() {
        let (mut conn, source, raw) = setup();
        configure_guard_fixture(&mut conn);
        define(&mut conn, "define_property", serde_json::json!({"operations":[{
            "iri":"foundation:syncNamespace", "label":"Namespace", "property_type":"datatype",
            "range":"xsd:string", "domains":["foundation:DataSource"]}]}));
        let first: Vec<String> = serde_json::from_str(&write_datasync_entities(
            &mut conn, source, raw, &guarded_message("conversation-a", "thread-a", None), true,
        ).unwrap()).unwrap();
        let other_source = "test:guard-source-b";
        let other_raw = "test:guard-raw-b";
        add_source_raw(&mut conn, other_source, other_raw);
        Individual::new(other_source).add_property(&mut conn, "foundation:syncNamespace", vec![Object::Literal {
            value:"other".into(), datatype:Some("xsd:string".into()), language:None,
        }], "fixture").unwrap();
        let second: Vec<String> = serde_json::from_str(&write_datasync_entities(
            &mut conn, other_source, other_raw, &guarded_message("conversation-b", "thread-b", None), true,
        ).unwrap()).unwrap();
        assert_ne!(first[2], second[2]);
        assert_eq!(crate::core_ontology::data_sync::lookup_sync_record_target(&conn, source, "message").unwrap().as_deref(), Some(first[2].as_str()));
        assert_eq!(crate::core_ontology::data_sync::lookup_sync_record_target(&conn, other_source, "message").unwrap().as_deref(), Some(second[2].as_str()));
    }

    #[test]
    fn guarded_upsert_rejects_invalid_shape_and_wrong_existing_target() {
        let (mut conn, source, raw) = setup();
        configure_guard_fixture(&mut conn);
        let invalid = serde_json::json!({"class_iri":"test:Thing", "external_id":"bad", "properties":{},
            "require_compatible_existing_properties":["test:linksTo"]});
        assert!(parse_datasync_entity_write(&invalid).err().unwrap().contains("missing"));
        let label_guard = serde_json::json!({"class_iri":"test:Thing", "external_id":"bad", "properties":{"label":"name"},
            "require_compatible_existing_properties":["label"]});
        assert!(parse_datasync_entity_write(&label_guard).err().unwrap().contains("not supported"));
        let wrong = "test:guard-wrong-type";
        Individual::new(wrong).assert(&mut conn, "foundation:Status", wrong, "sync_alt", "fixture").unwrap();
        let error = write_datasync_entities(&mut conn, source, raw, &guarded_message("conversation-a", "thread-a", Some(wrong)), true).unwrap_err();
        assert!(error.starts_with("datasync_identity_conflict:"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
    }

    #[test]
    fn guarded_upsert_rolls_back_when_another_result_mutates_the_same_target() {
        let (mut conn, source, raw) = setup();
        configure_guard_fixture(&mut conn);
        let mut entities = guarded_message("conversation-a", "thread-a", Some("test:shared-message"));
        entities.push(parse_datasync_entity_write(&serde_json::json!({
            "class_iri":"test:Thing", "external_id":"later-write", "target_iri":"test:shared-message",
            "properties":{"label":"later", "test:linksTo":{"@iri":"foundation:Pending"}}
        })).unwrap());
        let error = write_datasync_entities(&mut conn, source, raw, &entities, true).unwrap_err();
        assert!(error.starts_with("datasync_identity_conflict:"), "{error}");
        assert!(crate::owl::get_iri_property(&conn, "test:shared-message", "rdf:type").unwrap().is_none());
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
    }

    #[test]
    fn guarded_upsert_checks_deterministic_target_without_sync_record() {
        let (mut conn, source, raw) = setup();
        configure_guard_fixture(&mut conn);
        let target = crate::core_ontology::data_sync::build_deterministic_iri("foundation", "Thing", "message");
        Individual::new(&target).assert(&mut conn, "test:Thing", "original", "sync_alt", "fixture").unwrap();
        Individual::new(&target).add_property(&mut conn, "test:linksTo", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
        assert!(crate::core_ontology::data_sync::lookup_sync_record_target(&conn, source, "message").unwrap().is_none());
        let error = write_datasync_entities(&mut conn, source, raw, &guarded_message("conversation-a", "thread-a", None), true).unwrap_err();
        assert!(error.starts_with("datasync_identity_conflict:"), "{error}");
        assert_eq!(crate::owl::get_iri_property(&conn, &target, "test:linksTo").unwrap().as_deref(), Some("foundation:Pending"));
        assert!(crate::core_ontology::data_sync::lookup_sync_record_target(&conn, source, "message").unwrap().is_none());
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
    }

    #[test]
    fn guarded_upsert_compares_literal_sets_without_order() {
        let (mut conn, source, raw) = setup();
        define(&mut conn, "define_property", serde_json::json!({"operations":[{
            "iri":"test:values", "label":"Values", "property_type":"datatype",
            "range":"xsd:string", "domains":["test:Thing"]}]}));
        let entity = |values: Vec<&str>| parse_datasync_entity_write(&serde_json::json!({
            "class_iri":"test:Thing", "external_id":"literal-guard",
            "properties":{"label":"literal", "test:values":values},
            "require_compatible_existing_properties":["test:values"]
        })).unwrap();
        write_datasync_entities(&mut conn, source, raw, &[entity(vec!["a", "b"])], false).unwrap();
        write_datasync_entities(&mut conn, source, raw, &[entity(vec!["b", "a"])], false).unwrap();
        let error = write_datasync_entities(&mut conn, source, raw, &[entity(vec!["a", "c"])], false).unwrap_err();
        assert!(error.starts_with("datasync_identity_conflict:"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
    }

    #[test]
    fn guarded_upsert_serializes_competing_writers() {
        use std::sync::{Arc, Barrier};
        let (mut conn, source, _) = setup();
        configure_guard_fixture(&mut conn);
        let raws = ["test:guard-concurrent-a", "test:guard-concurrent-b"];
        for raw in raws { add_guard_raw(&mut conn, source, raw); }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("guard.sqlite");
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let barrier = Arc::new(Barrier::new(2));
        let threads = raws.into_iter().enumerate().map(|(index, raw)| {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut conn = Connection::open(path).unwrap();
                conn.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
                let entities = if index == 0 { guarded_message("conversation-a", "thread-a", None) }
                    else { guarded_message("conversation-b", "thread-b", None) };
                barrier.wait();
                write_datasync_entities(&mut conn, source, raw, &entities, true)
            })
        }).collect::<Vec<_>>();
        let results = threads.into_iter().map(|thread| thread.join().unwrap()).collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1, "{results:?}");
        assert!(results.iter().filter_map(|result| result.as_ref().err()).all(|error| error.starts_with("datasync_identity_conflict:")), "{results:?}");
        let conn = Connection::open(path).unwrap();
        let states = raws.into_iter().map(|raw| crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status).collect::<Vec<_>>();
        assert_eq!(states.iter().filter(|status| status.as_deref() == Some(crate::core_ontology::data_sync::STATUS_PENDING)).count(), 1);
        assert_eq!(states.iter().filter(|status| status.as_deref() == Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)).count(), 1);
    }

    fn conversation_and_message_entities(
        source: &str,
        person: &str,
        create_iri: &str,
        message_external_id: &str,
    ) -> Vec<DataSyncEntityWrite> {
        let conversation_external_id = format!("direct:{source}:{person}");
        let values = vec![
            serde_json::json!({
                "class_iri": "foundation:Conversation",
                "external_id": conversation_external_id,
                "properties": {
                    "label": "Direct conversation",
                    "foundation:conversationDirectPeer": {"@iri": person}
                },
                "resolve_unique": {
                    "property_iri": "foundation:conversationDirectPeer",
                    "value": {"@iri": person},
                    "create_iri": create_iri,
                    "require_single_value": true
                }
            }),
            serde_json::json!({
                "class_iri": "test:Thing",
                "external_id": message_external_id,
                "properties": {
                    "label": "Synthetic message",
                    "test:linksTo": {"@entity": {
                        "class_iri": "foundation:Conversation",
                        "external_id": conversation_external_id
                    }}
                }
            }),
        ];
        values.iter().map(parse_datasync_entity_write).collect::<Result<Vec<_>, _>>().unwrap()
    }

    fn configure_contact_resolution(conn: &mut Connection) {
        for (class, properties) in [
            ("test:Contact", vec!["foundation:hasStatus"]),
            ("test:Organization", vec!["foundation:hasStatus"]),
            ("test:ContactMethod", vec!["foundation:hasStatus"]),
        ] {
            define(conn, "define_class", serde_json::json!({"operations": [{
                "iri": class, "label": class, "icon": "sync_alt", "super_classes": ["owl:Thing"],
                "add_properties": properties, "allowed_statuses": ["foundation:Pending", "foundation:Status_1781300928559"]
            }]}));
        }
        for (iri, property_type, range, domains) in [
            ("test:contactEmail", "datatype", "xsd:string", vec!["test:Contact", "test:Organization"]),
            ("test:contactMethod", "object", "test:ContactMethod", vec!["test:Contact"]),
            ("test:contactValue", "datatype", "xsd:string", vec!["test:ContactMethod", "test:Organization"]),
            ("test:contactName", "datatype", "xsd:string", vec!["test:Contact"]),
            ("test:contactRegion", "datatype", "xsd:string", vec!["test:Contact"]),
        ] {
            define(conn, "define_property", serde_json::json!({"operations": [{
                "iri": iri, "label": iri, "property_type": property_type, "range": range, "domains": domains
            }]}));
        }
        for (iri, properties) in [
            ("test:Contact", vec!["foundation:hasStatus", "test:contactEmail", "test:contactMethod", "test:contactName", "test:contactRegion"]),
            ("test:Organization", vec!["foundation:hasStatus", "test:contactEmail", "test:contactValue"]),
            ("test:ContactMethod", vec!["foundation:hasStatus", "test:contactValue"]),
        ] {
            define(conn, "define_class", serde_json::json!({"operations": [{
                "iri": iri, "label": iri, "icon": "sync_alt", "super_classes": ["owl:Thing"],
                "add_properties": properties, "allowed_statuses": ["foundation:Pending", "foundation:Status_1781300928559"]
            }]}));
        }
    }

    fn configure_agent_email_resolution(conn: &mut Connection) {
        for (iri, parent, allowed_statuses) in [
            ("test:AgentCapacity", "owl:Thing", vec!["foundation:Pending"]),
            ("test:Person", "test:AgentCapacity", vec!["foundation:Pending"]),
            ("test:EmailAddress", "owl:Thing", vec!["foundation:Pending"]),
        ] {
            define(conn, "define_class", serde_json::json!({"operations": [{
                "iri": iri,
                "label": iri,
                "icon": "sync_alt",
                "super_classes": [parent],
                "add_properties": ["foundation:hasStatus"],
                "allowed_statuses": allowed_statuses
            }]}));
        }
        define(conn, "define_property", serde_json::json!({"operations": [{
            "iri": "test:hasEmailAddress",
            "label": "Email address",
            "property_type": "object",
            "range": "test:EmailAddress",
            "domains": ["test:AgentCapacity"]
        }]}));
        define(conn, "define_property", serde_json::json!({"operations": [{
            "iri": "test:emailAddress",
            "label": "Email address value",
            "property_type": "datatype",
            "range": "xsd:string",
            "domains": ["test:EmailAddress"]
        }]}));
    }

    fn agent_email_resolution_entity(address: &str, address_iri: &str, fallback: &str) -> DataSyncEntityWrite {
        parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:AgentCapacity",
            "external_id": format!("email:{address}"),
            "properties": {
                "label": address,
                "foundation:hasStatus": "foundation:Pending",
                "test:hasEmailAddress": {"@iri": address_iri}
            },
            "resolve_unique": {
                "criteria": [{
                    "path": ["test:hasEmailAddress", "test:emailAddress"],
                    "value": {"@value": address, "@type": "xsd:string"}
                }],
                "create_iri": fallback,
                "create_class_iri": "test:Person",
                "require_single_value": true
            }
        })).unwrap()
    }

    fn add_email_address(conn: &mut Connection, iri: &str, value: &str) {
        Individual::new(iri).assert(conn, "test:EmailAddress", value, "sync_alt", "fixture").unwrap();
        Individual::new(iri).add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri("foundation:Pending".into())],
            "fixture",
        ).unwrap();
        Individual::new(iri).add_property(
            conn,
            "test:emailAddress",
            vec![Object::Literal { value: value.into(), datatype: Some("xsd:string".into()), language: None }],
            "fixture",
        ).unwrap();
    }

    #[test]
    fn resolve_unique_can_create_declared_subclass_and_reject_ambiguous_matches() {
        let (mut conn, source, _) = setup();
        configure_agent_email_resolution(&mut conn);

        let unique_address = "known@example.invalid";
        let unique_address_iri = "test:EmailAddress_unique";
        let existing_person = "test:Person_existing";
        add_email_address(&mut conn, unique_address_iri, unique_address);
        Individual::new(existing_person).assert(&mut conn, "test:Person", existing_person, "sync_alt", "fixture").unwrap();
        Individual::new(existing_person).add_property(
            &mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture",
        ).unwrap();
        Individual::new(existing_person).add_property(
            &mut conn, "test:hasEmailAddress", vec![Object::Iri(unique_address_iri.into())], "fixture",
        ).unwrap();
        add_source_raw(&mut conn, source, "foundation:RawDataRecord_unique_agent");
        let existing = agent_email_resolution_entity(unique_address, unique_address_iri, "test:Person_unused_unique_fallback");
        let result = write_datasync_entities(
            &mut conn, source, "foundation:RawDataRecord_unique_agent", &[existing], false,
        ).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&result).unwrap(), vec![existing_person]);
        assert!(crate::owl::get_iri_property(&conn, "test:Person_unused_unique_fallback", "rdf:type").unwrap().is_none());

        let new_address = "new@example.invalid";
        let new_address_iri = "test:EmailAddress_new";
        add_email_address(&mut conn, new_address_iri, new_address);
        add_source_raw(&mut conn, source, "foundation:RawDataRecord_new_agent");
        let fallback = "test:Person_new_fallback";
        let created = agent_email_resolution_entity(new_address, new_address_iri, fallback);
        let result = write_datasync_entities(
            &mut conn, source, "foundation:RawDataRecord_new_agent", &[created], false,
        ).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&result).unwrap(), vec![fallback]);
        assert!(crate::owl::is_instance_of(&conn, fallback, "test:Person"));
        assert_eq!(crate::owl::get_all_iri_properties(&conn, fallback, "test:hasEmailAddress").unwrap(), vec![new_address_iri]);

        let ambiguous_address = "ambiguous@example.invalid";
        let ambiguous_address_iri = "test:EmailAddress_ambiguous";
        add_email_address(&mut conn, ambiguous_address_iri, ambiguous_address);
        for person in ["test:Person_ambiguous_a", "test:Person_ambiguous_b"] {
            Individual::new(person).assert(&mut conn, "test:Person", person, "sync_alt", "fixture").unwrap();
            Individual::new(person).add_property(
                &mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture",
            ).unwrap();
            Individual::new(person).add_property(
                &mut conn, "test:hasEmailAddress", vec![Object::Iri(ambiguous_address_iri.into())], "fixture",
            ).unwrap();
        }
        add_source_raw(&mut conn, source, "foundation:RawDataRecord_ambiguous_agent");
        let ambiguous = agent_email_resolution_entity(ambiguous_address, ambiguous_address_iri, "test:Person_ambiguous_fallback");
        let error = write_datasync_entities(
            &mut conn, source, "foundation:RawDataRecord_ambiguous_agent", &[ambiguous], false,
        ).unwrap_err();
        assert!(error.contains("resolve_unique found multiple test:AgentCapacity matches"), "{error}");
        assert!(crate::owl::get_iri_property(&conn, "test:Person_ambiguous_fallback", "rdf:type").unwrap().is_none());
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_ambiguous_agent").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
    }

    fn add_contact(conn: &mut Connection, contact: &str, email: Option<&str>, method: Option<&str>, value: Option<&str>) {
        Individual::new(contact).assert(conn, "test:Contact", contact, "sync_alt", "fixture").unwrap();
        Individual::new(contact).add_property(conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
        if let Some(email) = email {
            Individual::new(contact).add_property(conn, "test:contactEmail", vec![Object::Literal {
                value: email.to_string(), datatype: Some("xsd:string".into()), language: None,
            }], "fixture").unwrap();
        }
        if let Some(method) = method {
            Individual::new(method).assert(conn, "test:ContactMethod", method, "sync_alt", "fixture").unwrap();
            Individual::new(method).add_property(conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
            if let Some(value) = value {
                Individual::new(method).add_property(conn, "test:contactValue", vec![Object::Literal {
                    value: value.to_string(), datatype: Some("xsd:string".into()), language: None,
                }], "fixture").unwrap();
            }
            Individual::new(contact).add_property(conn, "test:contactMethod", vec![Object::Iri(method.into())], "fixture").unwrap();
        }
    }

    #[test]
    fn resolve_unique_criteria_reuse_preserves_existing_values_and_rejects_replace() {
        let (mut conn, source, _) = setup();
        configure_contact_resolution(&mut conn);
        let raw_reuse = "foundation:RawDataRecord_preserve_reuse";
        add_source_raw(&mut conn, source, raw_reuse);
        let contact = "test:Contact_preserve_existing";
        add_contact(&mut conn, contact, Some("preserve-key"), None, None);
        Individual::new(contact).replace_property_literals(
            &mut conn,
            "rdfs:label",
            vec![Object::Literal { value: "Original contact".into(), datatype: Some("xsd:string".into()), language: None }],
            "fixture",
        ).unwrap();
        Individual::new(contact).add_property(&mut conn, "test:contactName", vec![Object::Literal {
            value: "Original name".into(), datatype: Some("xsd:string".into()), language: None,
        }], "fixture").unwrap();

        let reuse = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "incoming-contact",
            "properties": {
                "label": "Incoming label",
                "foundation:hasStatus": "foundation:Status_1781300928559",
                "test:contactEmail": {"@value": "preserve-key", "@type": "xsd:string"},
                "test:contactName": {"@value": "Incoming name", "@type": "xsd:string"},
                "test:contactRegion": {"@value": "north", "@type": "xsd:string"}
            },
            "resolve_unique": {"create_iri": "test:Contact_preserve_fallback", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "preserve-key", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let result = write_datasync_entities(&mut conn, source, raw_reuse, &[reuse], true).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&result).unwrap(), vec![contact]);
        assert_eq!(crate::owl::get_all_literal_properties(&conn, contact, "rdfs:label").unwrap(), vec!["Original contact"]);
        assert_eq!(crate::owl::get_all_iri_properties(&conn, contact, "foundation:hasStatus").unwrap(), vec!["foundation:Pending"]);
        assert_eq!(crate::owl::get_all_literal_properties(&conn, contact, "test:contactName").unwrap(), vec!["Original name"]);
        assert_eq!(crate::owl::get_all_literal_properties(&conn, contact, "test:contactRegion").unwrap(), vec!["north"]);

        let raw_replace = "foundation:RawDataRecord_preserve_replace";
        add_source_raw(&mut conn, source, raw_replace);
        let replace = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "incoming-contact-replace",
            "properties": {
                "label": "Replacement label",
                "test:contactEmail": {"@value": "preserve-key", "@type": "xsd:string"},
                "test:contactRegion": {"@value": "south", "@type": "xsd:string"}
            },
            "replace_properties": ["test:contactRegion", "rdfs:label"],
            "resolve_unique": {"create_iri": "test:Contact_preserve_replace_fallback", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "preserve-key", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let error = write_datasync_entities(&mut conn, source, raw_replace, &[replace], true).unwrap_err();
        assert!(error.contains("replace_properties is not allowed"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw_replace).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert_eq!(crate::owl::get_all_literal_properties(&conn, contact, "rdfs:label").unwrap(), vec!["Original contact"]);
        assert_eq!(crate::owl::get_all_literal_properties(&conn, contact, "test:contactRegion").unwrap(), vec!["north"]);
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_preserve_replace_fallback", "rdf:type").unwrap().is_none());
    }

    #[test]
    fn resolve_unique_typed_criteria_unions_and_rejects_ambiguous_candidates_atomically() {
        let (mut conn, source, raw) = setup();
        configure_contact_resolution(&mut conn);
        add_contact(&mut conn, "test:Contact_email", Some("shared"), None, None);
        add_contact(&mut conn, "test:Contact_path", None, Some("test:Method_path"), Some("shared"));
        let payload = serde_json::json!({
            "class_iri": "test:Contact", "external_id": "provider-contact-1",
            "properties": {
                "label": "Synthetic contact",
                "test:contactEmail": {"@value": "shared", "@type": "xsd:string"},
                "test:contactMethod": {"@iri": "test:Method_path"}
            },
            "resolve_unique": {"create_iri": "test:Contact_fallback_ambiguous", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "shared", "@type": "xsd:string"}},
                {"path": ["test:contactMethod", "test:contactValue"], "value": {"@value": "shared", "@type": "xsd:string"}}
            ]}
        });
        let entity = parse_datasync_entity_write(&payload).expect("new generic descriptor parses");
        let error = write_datasync_entities(&mut conn, source, raw, &[entity], true).unwrap_err();
        assert!(error.contains("multiple"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_fallback_ambiguous", "rdf:type").unwrap().is_none());

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_ambiguous_create");
        let create_on_ambiguous = serde_json::json!({
            "class_iri": "test:Contact", "external_id": "provider-contact-ambiguous",
            "properties": {
                "label": "Deterministic fallback contact",
                "test:contactEmail": {"@value": "shared", "@type": "xsd:string"},
                "test:contactMethod": {"@iri": "test:Method_path"}
            },
            "resolve_unique": {"create_iri": "test:Contact_fallback_on_ambiguous", "create_on_ambiguous": true, "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "shared", "@type": "xsd:string"}},
                {"path": ["test:contactMethod", "test:contactValue"], "value": {"@value": "shared", "@type": "xsd:string"}}
            ]}
        });
        let create_entity = parse_datasync_entity_write(&create_on_ambiguous).expect("explicit ambiguity fallback parses");
        let create_result = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_ambiguous_create", &[create_entity], true).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&create_result).unwrap(), vec!["test:Contact_fallback_on_ambiguous"]);
        assert_eq!(crate::owl::get_iri_property(&conn, "test:Contact_fallback_on_ambiguous", "rdf:type").unwrap().as_deref(), Some("test:Contact"));

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_dedup_union");
        add_contact(&mut conn, "test:Contact_both", Some("both"), Some("test:Method_both"), Some("both"));
        Individual::new("test:Organization_same_email").assert(&mut conn, "test:Organization", "Synthetic organization", "sync_alt", "fixture").unwrap();
        Individual::new("test:Organization_same_email").add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
        Individual::new("test:Organization_same_email").add_property(&mut conn, "test:contactEmail", vec![Object::Literal {
            value: "both".into(), datatype: Some("xsd:string".into()), language: None,
        }], "fixture").unwrap();
        Individual::new("test:Organization_same_email").add_property(&mut conn, "test:contactValue", vec![Object::Literal {
            value: "both".into(), datatype: Some("xsd:string".into()), language: None,
        }], "fixture").unwrap();
        let dedup = serde_json::json!({
            "class_iri": "test:Contact", "external_id": "provider-contact-2",
            "properties": {
                "label": "Synthetic contact",
                "test:contactEmail": {"@value": "both", "@type": "xsd:string"},
                "test:contactMethod": {"@iri": "test:Method_both"}
            },
            "resolve_unique": {"create_iri": "test:Contact_unused", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "both", "@type": "xsd:string"}},
                {"path": ["test:contactMethod", "test:contactValue"], "value": {"@value": "both", "@type": "xsd:string"}}
            ]}
        });
        let entity = parse_datasync_entity_write(&dedup).unwrap();
        let result = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_dedup_union", &[entity], true).unwrap();
        let iris: Vec<String> = serde_json::from_str(&result).unwrap();
        assert_eq!(iris, vec!["test:Contact_both"]);

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_divergent_properties");
        let divergent = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "provider-contact-divergent",
            "properties": {"label": "Synthetic contact", "test:contactEmail": {"@value": "different", "@type": "xsd:string"}},
            "resolve_unique": {"create_iri": "test:Contact_unused_divergent", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "both", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let error = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_divergent_properties", &[divergent], true).unwrap_err();
        assert!(error.contains("must match the requested entity properties exactly"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_divergent_properties").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert_eq!(crate::owl::get_all_literal_properties(&conn, "test:Contact_both", "test:contactEmail").unwrap(), vec!["both".to_string()]);

        define(&mut conn, "define_class", serde_json::json!({"operations": [{
            "iri": "test:SpecialContact", "label": "Special contact", "icon": "sync_alt",
            "super_classes": ["test:Contact"], "add_properties": [], "allowed_statuses": ["foundation:Pending"]
        }]}));
        Individual::new("test:SpecialContact_existing").assert(&mut conn, "test:SpecialContact", "Synthetic special contact", "sync_alt", "fixture").unwrap();
        Individual::new("test:SpecialContact_existing").add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
        Individual::new("test:SpecialContact_existing").add_property(&mut conn, "test:contactEmail", vec![Object::Literal {
            value: "special".into(), datatype: Some("xsd:string".into()), language: None,
        }], "fixture").unwrap();
        add_source_raw(&mut conn, source, "foundation:RawDataRecord_subclass");
        let subclass = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "special-contact",
            "properties": {"label": "Synthetic special contact", "test:contactEmail": {"@value": "special", "@type": "xsd:string"}},
            "resolve_unique": {"create_iri": "test:Contact_fallback_subclass", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "special", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let result = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_subclass", &[subclass], true).unwrap();
        let iris: Vec<String> = serde_json::from_str(&result).unwrap();
        assert_eq!(iris, vec!["test:SpecialContact_existing"]);
    }

    #[test]
    fn resolve_unique_path_creation_requires_and_persists_exact_typed_identity() {
        let (mut conn, source, raw) = setup();
        configure_contact_resolution(&mut conn);
        let values = vec![
            serde_json::json!({
                "class_iri": "test:Contact", "external_id": "new-contact",
                "properties": {"label": "Synthetic new contact", "test:contactMethod": {"@entity": {"class_iri": "test:ContactMethod", "external_id": "new-method"}}},
                "resolve_unique": {"create_iri": "test:Contact_created_by_path", "criteria": [
                    {"path": ["test:contactMethod", "test:contactValue"], "value": {"@value": "typed-address", "@type": "xsd:string"}}
                ]}
            }),
            serde_json::json!({
                "class_iri": "test:ContactMethod", "external_id": "new-method",
                "properties": {"label": "Synthetic method", "test:contactValue": {"@value": "typed-address", "@type": "xsd:string"}}
            })
        ];
        let entities = values.iter().map(parse_datasync_entity_write).collect::<Result<Vec<_>, _>>().unwrap();
        let result = write_datasync_entities(&mut conn, source, raw, &entities, true).unwrap();
        let iris: Vec<String> = serde_json::from_str(&result).unwrap();
        assert_eq!(iris[0], "test:Contact_created_by_path");
        assert_eq!(crate::owl::get_all_iri_properties(&conn, &iris[0], "test:contactMethod").unwrap(), vec![iris[1].clone()]);
        assert_eq!(crate::owl::get_all_literal_properties(&conn, &iris[1], "test:contactValue").unwrap(), vec!["typed-address".to_string()]);

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_reused_target");
        Individual::new("test:ContactMethod_existing").assert(&mut conn, "test:ContactMethod", "Synthetic existing method", "sync_alt", "fixture").unwrap();
        Individual::new("test:ContactMethod_existing").add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
        Individual::new("test:ContactMethod_existing").add_property(&mut conn, "test:contactValue", vec![Object::Literal {
            value: "reused-address".into(), datatype: Some("xsd:string".into()), language: None,
        }], "fixture").unwrap();
        let reused_values = vec![
            serde_json::json!({
                "class_iri": "test:Contact", "external_id": "contact-linked-to-existing-method",
                "properties": {"label": "Synthetic reused target contact", "test:contactMethod": {"@entity": {"class_iri": "test:ContactMethod", "external_id": "reused-method"}}},
                "resolve_unique": {"create_iri": "test:Contact_reused_target", "criteria": [
                    {"path": ["test:contactMethod", "test:contactValue"], "value": {"@value": "reused-address", "@type": "xsd:string"}}
                ]}
            }),
            serde_json::json!({
                "class_iri": "test:ContactMethod", "external_id": "reused-method", "target_iri": "test:ContactMethod_existing",
                "properties": {"label": "Synthetic existing method", "test:contactValue": {"@value": "reused-address", "@type": "xsd:string"}}
            })
        ];
        let reused_entities = reused_values.iter().map(parse_datasync_entity_write).collect::<Result<Vec<_>, _>>().unwrap();
        let result = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_reused_target", &reused_entities, true).unwrap();
        let iris: Vec<String> = serde_json::from_str(&result).unwrap();
        assert_eq!(iris, vec!["test:Contact_reused_target", "test:ContactMethod_existing"]);

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_no_identity");
        let no_identity = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "incomplete-contact",
            "properties": {"label": "Synthetic incomplete contact"},
            "resolve_unique": {"create_iri": "test:Contact_no_identity", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "missing", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let error = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_no_identity", &[no_identity], true).unwrap_err();
        assert!(error.contains("every resolve_unique criterion must match"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_no_identity").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_no_identity", "rdf:type").unwrap().is_none());

        add_contact(&mut conn, "test:Contact_language_existing", Some("language-key"), None, None);
        add_source_raw(&mut conn, source, "foundation:RawDataRecord_language_exact");
        let language_exact = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "language-contact",
            "properties": {"label": "Synthetic language contact", "test:contactEmail": {"@value": "language-key", "@type": "xsd:string", "@language": "en"}},
            "resolve_unique": {"create_iri": "test:Contact_language_exact", "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "language-key", "@type": "xsd:string", "@language": "en"}}
            ]}
        })).unwrap();
        let result = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_language_exact", &[language_exact], true).unwrap();
        let iris: Vec<String> = serde_json::from_str(&result).unwrap();
        assert_eq!(iris, vec!["test:Contact_language_exact"]);
        assert!(crate::owl::query_by_entity_predicate(&conn, &iris[0], "test:contactEmail").unwrap().triples.iter().any(|triple| {
            triple.object == (Object::Literal { value: "language-key".into(), datatype: Some("xsd:string".into()), language: Some("en".into()) })
        }));

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_duplicate_planned");
        let planned = ["test:Contact_planned_a", "test:Contact_planned_b"].iter().enumerate().map(|(index, fallback)| {
            parse_datasync_entity_write(&serde_json::json!({
                "class_iri": "test:Contact", "external_id": format!("planned-duplicate-{index}"),
                "properties": {"label": "Synthetic planned contact", "test:contactEmail": {"@value": "planned-shared", "@type": "xsd:string"}},
                "resolve_unique": {"create_iri": fallback, "criteria": [
                    {"path": ["test:contactEmail"], "value": {"@value": "planned-shared", "@type": "xsd:string"}}
                ]}
            }))
        }).collect::<Result<Vec<_>, _>>().unwrap();
        let error = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_duplicate_planned", &planned, true).unwrap_err();
        assert!(error.contains("same exact identity candidate"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_duplicate_planned").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_planned_a", "rdf:type").unwrap().is_none());
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_planned_b", "rdf:type").unwrap().is_none());

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_direct_single_guard");
        let direct_multi = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "direct-multi-contact",
            "properties": {"label": "Synthetic contact", "test:contactEmail": [
                {"@value": "direct-match", "@type": "xsd:string"},
                {"@value": "direct-extra", "@type": "xsd:string"}
            ]},
            "resolve_unique": {"create_iri": "test:Contact_direct_multi_fallback", "require_single_value": true, "criteria": [
                {"path": ["test:contactEmail"], "value": {"@value": "direct-match", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let error = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_direct_single_guard", &[direct_multi], true).unwrap_err();
        assert!(error.contains("exactly one configured property value"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_direct_single_guard").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_direct_multi_fallback", "rdf:type").unwrap().is_none());

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_path_single_guard");
        for (method, value) in [("test:Method_path_single_a", "path-match"), ("test:Method_path_single_b", "path-extra")] {
            Individual::new(method).assert(&mut conn, "test:ContactMethod", method, "sync_alt", "fixture").unwrap();
            Individual::new(method).add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
            Individual::new(method).add_property(&mut conn, "test:contactValue", vec![Object::Literal {
                value: value.into(), datatype: Some("xsd:string".into()), language: None,
            }], "fixture").unwrap();
        }
        let path_multi = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "path-multi-contact",
            "properties": {"label": "Synthetic contact", "test:contactMethod": [
                {"@iri": "test:Method_path_single_a"}, {"@iri": "test:Method_path_single_b"}
            ]},
            "resolve_unique": {"create_iri": "test:Contact_path_multi_fallback", "require_single_value": true, "criteria": [
                {"path": ["test:contactMethod", "test:contactValue"], "value": {"@value": "path-match", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let error = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_path_single_guard", &[path_multi], true).unwrap_err();
        assert!(error.contains("exactly one configured property value"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_path_single_guard").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_path_multi_fallback", "rdf:type").unwrap().is_none());

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_leaf_single_guard");
        Individual::new("test:Method_leaf_multi").assert(&mut conn, "test:ContactMethod", "Synthetic multi-value method", "sync_alt", "fixture").unwrap();
        Individual::new("test:Method_leaf_multi").add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture").unwrap();
        Individual::new("test:Method_leaf_multi").add_property(&mut conn, "test:contactValue", vec![
            Object::Literal { value: "leaf-match".into(), datatype: Some("xsd:string".into()), language: None },
            Object::Literal { value: "leaf-extra".into(), datatype: Some("xsd:string".into()), language: None },
        ], "fixture").unwrap();
        let leaf_multi = parse_datasync_entity_write(&serde_json::json!({
            "class_iri": "test:Contact", "external_id": "leaf-multi-contact",
            "properties": {"label": "Synthetic contact", "test:contactMethod": {"@iri": "test:Method_leaf_multi"}},
            "resolve_unique": {"create_iri": "test:Contact_leaf_multi_fallback", "require_single_value": true, "criteria": [
                {"path": ["test:contactMethod", "test:contactValue"], "value": {"@value": "leaf-match", "@type": "xsd:string"}}
            ]}
        })).unwrap();
        let error = write_datasync_entities(&mut conn, source, "foundation:RawDataRecord_leaf_single_guard", &[leaf_multi], true).unwrap_err();
        assert!(error.contains("exactly one configured leaf value"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_leaf_single_guard").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert!(crate::owl::get_iri_property(&conn, "test:Contact_leaf_multi_fallback", "rdf:type").unwrap().is_none());
    }

    #[test]
    fn atomic_batch_resolves_conversation_to_person_created_in_same_result() {
        let (mut conn, source, raw) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let person_iri = "foundation:DataSyncPerson_fixture_contact";
        let conversation_external = "direct:fixture:contact";
        let values = vec![
            serde_json::json!({
                "class_iri": "foundation:Person",
                "external_id": "participant|contact",
                "target_iri": person_iri,
                "properties": {
                    "label": "Synthetic participant",
                    "foundation:name": "Synthetic participant",
                    "foundation:hasStatus": "foundation:Status_1797789231006"
                }
            }),
            serde_json::json!({
                "class_iri": "foundation:Conversation",
                "external_id": conversation_external,
                "properties": {
                    "label": "Synthetic direct conversation",
                    "foundation:hasStatus": "foundation:Status_1773183515321",
                    "foundation:conversationDirectPeer": {"@iri": person_iri},
                    "foundation:hasParticipant": [{"@iri": person_iri}]
                },
                "resolve_unique": {
                    "property_iri": "foundation:conversationDirectPeer",
                    "value": {"@iri": person_iri},
                    "create_iri": "foundation:Conversation_fixture_contact",
                    "require_single_value": true
                }
            }),
            serde_json::json!({
                "class_iri": "test:Thing",
                "external_id": "message|fixture|1",
                "properties": {
                    "label": "Synthetic message",
                    "test:linksTo": {"@entity": {
                        "class_iri": "foundation:Conversation",
                        "external_id": conversation_external
                    }}
                }
            })
        ];
        let entities = values.iter().map(parse_datasync_entity_write).collect::<Result<Vec<_>, _>>().unwrap();
        let result = write_datasync_entities(&mut conn, source, raw, &entities, true)
            .expect("same-batch Person must satisfy unique Conversation range inside the transaction");
        let iris: Vec<String> = serde_json::from_str(&result).unwrap();
        assert_eq!(iris[0], person_iri);
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, &iris[1], "foundation:conversationDirectPeer").unwrap(),
            vec![person_iri.to_string()]
        );
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, &iris[2], "test:linksTo").unwrap(),
            vec![iris[1].clone()]
        );
        assert_eq!(
            crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)
        );
    }

    #[test]
    fn batch_entity_reference_uses_reused_person_iri_and_retry_is_idempotent() {
        let (mut conn, source, raw) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let existing_person = "test:Person_existing_by_name";
        Individual::new(existing_person).assert(&mut conn, "foundation:Person", "Existing participant", "sync_alt", "fixture").unwrap();
        Individual::new(existing_person).add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Status_1797789231006".into())], "fixture").unwrap();
        Individual::new(existing_person).add_property(&mut conn, "foundation:name", vec![Object::Literal { value: "same-name".into(), datatype: Some("xsd:string".into()), language: None }], "fixture").unwrap();
        let values = vec![
            serde_json::json!({
                "class_iri":"foundation:Conversation", "external_id":"direct:ref:one",
                "properties":{"label":"Direct","foundation:hasStatus":"foundation:Status_1773183515321",
                    "foundation:conversationDirectPeer":{"@entity":{"class_iri":"foundation:Person","external_id":"person:one"}}},
                "resolve_unique":{"create_iri":"test:Conversation_fallback_one","require_single_value":true,
                    "criteria":[{"path":["foundation:conversationDirectPeer"],"value":{"@entity":{"class_iri":"foundation:Person","external_id":"person:one"}}}]}
            }),
            serde_json::json!({
                "class_iri":"foundation:Person", "external_id":"person:one",
                "properties":{"label":"Incoming name","foundation:name":"same-name","foundation:hasStatus":"foundation:Status_1797789231006"},
                "resolve_unique":{"create_iri":"test:Person_fallback_one","require_single_value":true,
                    "criteria":[{"path":["foundation:name"],"value":"same-name"}]}
            }),
        ];
        let entities = values.iter().map(parse_datasync_entity_write).collect::<Result<Vec<_>, _>>().unwrap();
        let first: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, raw, &entities, true).unwrap()).unwrap();
        assert_eq!(first[0], "test:Conversation_fallback_one");
        assert_eq!(first[1], existing_person, "unique Person must reuse its actual IRI");
        assert_eq!(crate::owl::get_iri_property(&conn, &first[0], "foundation:conversationDirectPeer").unwrap().as_deref(), Some(existing_person));
        assert!(crate::owl::get_iri_property(&conn, "test:Person_fallback_one", "rdf:type").unwrap().is_none());

        add_source_raw(&mut conn, source, "test:raw-ref-retry");
        let retry: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, "test:raw-ref-retry", &entities, true).unwrap()).unwrap();
        assert_eq!(retry, first);
        assert_eq!(crate::owl::get_iri_property(&conn, first[0].as_str(), "foundation:conversationDirectPeer").unwrap().as_deref(), Some(existing_person));
        assert!(crate::owl::get_iri_property(&conn, "test:Conversation_fallback_one", "rdf:type").unwrap().is_some());
    }

    #[test]
    fn batch_entity_reference_creates_fallback_and_rejects_bad_graphs_atomically() {
        let (mut conn, source, raw) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let values = vec![
            serde_json::json!({
                "class_iri":"foundation:Conversation", "external_id":"direct:ref:new",
                "properties":{"label":"Direct","foundation:hasStatus":"foundation:Status_1773183515321",
                    "foundation:conversationDirectPeer":{"@entity":{"class_iri":"foundation:Person","external_id":"person:new"}}},
                "resolve_unique":{"create_iri":"test:Conversation_fallback_new","require_single_value":true,
                    "criteria":[{"path":["foundation:conversationDirectPeer"],"value":{"@entity":{"class_iri":"foundation:Person","external_id":"person:new"}}}]}
            }),
            serde_json::json!({
                "class_iri":"foundation:Person", "external_id":"person:new",
                "properties":{"label":"New participant","foundation:name":"new-name","foundation:hasStatus":"foundation:Status_1797789231006"},
                "resolve_unique":{"create_iri":"test:Person_fallback_new","require_single_value":true,
                    "criteria":[{"path":["foundation:name"],"value":"new-name"}]}
            }),
        ];
        let entities = values.iter().map(parse_datasync_entity_write).collect::<Result<Vec<_>, _>>().unwrap();
        let first: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, raw, &entities, true).unwrap()).unwrap();
        assert_eq!(first, vec!["test:Conversation_fallback_new", "test:Person_fallback_new"]);
        assert_eq!(crate::owl::get_iri_property(&conn, &first[0], "foundation:conversationDirectPeer").unwrap().as_deref(), Some("test:Person_fallback_new"));
        add_source_raw(&mut conn, source, "test:raw-ref-retry-new");
        let retry: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, "test:raw-ref-retry-new", &entities, true).unwrap()).unwrap();
        assert_eq!(retry, first, "retry must reuse both deterministic fallback targets");

        let missing = serde_json::json!({
            "class_iri":"foundation:Conversation", "external_id":"missing-ref",
            "properties":{"foundation:conversationDirectPeer":{"@entity":{"class_iri":"foundation:Person","external_id":"absent"}}},
            "resolve_unique":{"create_iri":"test:missing-ref","criteria":[{"path":["foundation:conversationDirectPeer"],"value":{"@entity":{"class_iri":"foundation:Person","external_id":"absent"}}}]}
        });
        let error = write_datasync_entities(&mut conn, source, "test:raw-ref-retry-new", &[parse_datasync_entity_write(&missing).unwrap()], true).unwrap_err();
        assert!(error.contains("not declared in entities"), "{error}");
        assert!(crate::owl::get_iri_property(&conn, "test:missing-ref", "rdf:type").unwrap().is_none());

        let cycle_a = serde_json::json!({
            "class_iri":"foundation:Conversation", "external_id":"cycle:a",
            "properties":{"foundation:conversationDirectPeer":{"@entity":{"class_iri":"foundation:Person","external_id":"cycle:b"}}},
            "resolve_unique":{"create_iri":"test:cycle:a","criteria":[{"path":["foundation:conversationDirectPeer"],"value":{"@entity":{"class_iri":"foundation:Person","external_id":"cycle:b"}}}]}
        });
        let cycle_b = serde_json::json!({
            "class_iri":"foundation:Person", "external_id":"cycle:b",
            "properties":{"foundation:name":"cycle","foundation:hasStatus":"foundation:Status_1797789231006"},
            "resolve_unique":{"create_iri":"test:cycle:b","criteria":[{"path":["foundation:name"],"value":{"@entity":{"class_iri":"foundation:Conversation","external_id":"cycle:a"}}}]}
        });
        let cyclic = [parse_datasync_entity_write(&cycle_a).unwrap(), parse_datasync_entity_write(&cycle_b).unwrap()];
        let error = write_datasync_entities(&mut conn, source, "test:raw-ref-retry-new", &cyclic, true).unwrap_err();
        assert!(error.contains("cycle or unresolved dependency"), "{error}");
        assert!(crate::owl::get_iri_property(&conn, "test:cycle:a", "rdf:type").unwrap().is_none());
        assert!(crate::owl::get_iri_property(&conn, "test:cycle:b", "rdf:type").unwrap().is_none());
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "test:raw-ref-retry-new").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));

        let malformed = serde_json::json!({
            "class_iri":"foundation:Conversation", "external_id":"malformed-ref",
            "properties":{"foundation:conversationDirectPeer":{"@entity":{"class_iri":"foundation:Person","external_id":"x","extra":true}}},
            "resolve_unique":{"create_iri":"test:malformed-ref","criteria":[{"path":["foundation:conversationDirectPeer"],"value":{"@entity":{"class_iri":"foundation:Person","external_id":"x","extra":true}}}]}
        });
        let error = match parse_datasync_entity_write(&malformed) { Ok(_) => panic!("malformed @entity must fail"), Err(error) => error };
        assert!(error.contains("@entity accepts only class_iri and external_id"), "{error}");
    }

    #[test]
    fn atomic_batch_typed_list_retraction_survives_reopen_and_replay() {
        let (mut conn, source, first_raw) = setup();
        let initial = [
            parse_datasync_entity_write(&serde_json::json!({
                "class_iri":"test:Thing", "external_id":"persistent-owner",
                "properties":{"label":"Owner", "test:linksTo":{"@entity":{"class_iri":"test:Thing","external_id":"persistent-child"}},
                    "test:when":[{"@value":"2026-04-01T00:00:00Z","@type":"xsd:dateTime"},{"@value":"2026-04-02T00:00:00Z","@type":"xsd:dateTime"}]}
            })).unwrap(),
            parse_datasync_entity_write(&serde_json::json!({
                "class_iri":"test:Thing", "external_id":"persistent-child",
                "properties":{"label":"Child"}
            })).unwrap(),
        ];
        let first: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, first_raw, &initial, true).unwrap()).unwrap();
        let owner = first[0].clone();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("datasync-reopen.db");
        let path_sql = path.to_string_lossy();
        conn.execute_batch(&format!("VACUUM INTO '{}'", path_sql.replace('\'', "''"))).unwrap();
        drop(conn);

        // Reopen the isolated fixture after the first atomic commit.
        let mut conn = Connection::open(&path).unwrap();
        let second_raw = "test:raw-persistent-second";
        add_source_raw(&mut conn, source, second_raw);
        let updated = [
            parse_datasync_entity_write(&serde_json::json!({
                "class_iri":"test:Thing", "external_id":"persistent-owner",
                "properties":{"label":"Owner", "test:linksTo":[],
                    "test:when":[{"@value":"2026-04-02T00:00:00Z","@type":"xsd:dateTime"}]},
                "replace_properties":["test:linksTo", "test:when"]
            })).unwrap(),
            parse_datasync_entity_write(&serde_json::json!({
                "class_iri":"test:Thing", "external_id":"persistent-child",
                "properties":{"label":"Child"}
            })).unwrap(),
        ];
        let second: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, second_raw, &updated, true).unwrap()).unwrap();
        assert_eq!(second, first, "reopen and retry must reuse both entity identities");
        assert_eq!(crate::owl::get_all_iri_properties(&conn, &owner, "test:linksTo").unwrap(), Vec::<String>::new(), "empty replacement must retract the previous relation");
        let current_dates = crate::owl::query_by_entity_predicate(&conn, &owner, "test:when").unwrap().triples
            .into_iter().filter_map(|triple| triple.object.as_literal().map(|value| value.to_string())).collect::<Vec<_>>();
        assert_eq!(current_dates, vec!["2026-04-02T00:00:00+00:00"], "typed-list replacement must keep only the selected value");

        // Replay the same completed item twice after reopening.
        for _ in 0..2 {
            let replay: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, second_raw, &updated, true).unwrap()).unwrap();
            assert_eq!(replay, second);
        }
        assert_eq!(crate::owl::get_iri_property(&conn, &owner, "test:linksTo").unwrap(), None);
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, second_raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
    }

    #[test]
    fn legacy_reference_errors_recover_individually_after_target_arrives() {
        let (mut conn, source, target_raw) = setup();
        let reaction_raw = "test:legacy-reaction";
        let revoke_raw = "test:legacy-revoke";
        let unrelated_raw = "test:unrelated-error";
        for raw in [reaction_raw, revoke_raw, unrelated_raw] {
            add_source_raw(&mut conn, source, raw);
            crate::core_ontology::data_sync::mark_raw_error(&mut conn, raw, "deferred_dependency:target_missing").unwrap();
        }
        assert!(crate::core_ontology::data_sync::lookup_sync_record_target(&conn, source, "late-target").unwrap().is_none());
        let target = DataSyncEntityWrite {
            class_iri: "test:Thing".into(), external_id: "late-target".into(),
            properties: serde_json::json!({"label":"Original"}), target_iri: None, resolve_unique: None,
            replace_properties: vec![], require_compatible_existing_properties: vec![], revision_guard: None,
        };
        let target_ids: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, target_raw, &[target], true).unwrap()).unwrap();
        let target = &target_ids[0];
        assert_eq!(crate::core_ontology::data_sync::lookup_sync_record_target(&conn, source, "late-target").unwrap().as_ref(), Some(target));
        for raw in [reaction_raw, revoke_raw] {
            assert_eq!(crate::core_ontology::data_sync::validate_retryable(&conn, raw).unwrap(), source);
            requeue_raw_for_retry(&mut conn, raw).unwrap();
            let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
            assert_eq!(detail.transform_status.as_deref(), Some("foundation:Pending"));
            assert!(detail.transform_error.is_none());
        }
        let reaction = DataSyncEntityWrite {
            class_iri: "test:Thing".into(), external_id: "reaction:late-target:actor".into(),
            properties: serde_json::json!({"label":"Reaction","test:linksTo":{"@iri":target}}),
            target_iri: None, resolve_unique: None, replace_properties: vec![],
            require_compatible_existing_properties: vec![], revision_guard: None,
        };
        let first = write_datasync_entities(&mut conn, source, reaction_raw, &[reaction.clone()], true).unwrap();
        assert_eq!(write_datasync_entities(&mut conn, source, reaction_raw, &[reaction], true).unwrap(), first);
        let reaction_ids: Vec<String> = serde_json::from_str(&first).unwrap();
        let ambiguous = crate::core_ontology::data_sync::upsert_sync_record(
            &mut conn, source, "foundation", "ambiguous-target", target
        ).unwrap();
        Individual::new(&ambiguous).add_property(&mut conn, "foundation:mapsToThing",
            vec![Object::Iri(target.clone()), Object::Iri(reaction_ids[0].clone())], "fixture").unwrap();
        assert!(crate::core_ontology::data_sync::lookup_sync_record_target(&conn, source, "ambiguous-target").is_err());
        // The protocol path appends a notice and leaves the target's original label intact.
        define(&mut conn, "define_property", serde_json::json!({"operations":[{
            "iri":"rdfs:comment","label":"Comment","property_type":"datatype","range":"xsd:string"
        }]}));
        Individual::new(target).add_property(&mut conn, "rdfs:comment", vec![Object::Literal {
            value:"Exclusão solicitada no WhatsApp".into(),datatype:Some("xsd:string".into()),language:None
        }], "fixture").unwrap();
        let revoke = DataSyncEntityWrite {
            class_iri:"test:Thing".into(), external_id:"protocol-revoke:one".into(),
            properties:serde_json::json!({}), target_iri:Some(target.clone()), resolve_unique:None,
            replace_properties:vec![], require_compatible_existing_properties:vec![], revision_guard:None,
        };
        write_datasync_entities(&mut conn, source, revoke_raw, &[revoke], true).unwrap();
        assert_eq!(crate::owl::get_literal_property(&conn, target, "rdfs:label").unwrap().as_deref(), Some("Original"));
        assert_eq!(crate::owl::get_literal_property(&conn, target, "rdfs:comment").unwrap().as_deref(), Some("Exclusão solicitada no WhatsApp"));
        for raw in [reaction_raw, revoke_raw] {
            let links = crate::owl::get_all_iri_properties(&conn, raw, "foundation:transformedInto").unwrap();
            assert_eq!(links.len(), 1);
            assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(),
                Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
        }
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, unrelated_raw).unwrap().transform_status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_ERROR));
    }

    #[test]
    fn deferred_revision_resumes_and_ignored_record_stays_terminal_after_restart() {
        let (mut conn, source, _) = setup();
        let dependency_raw = "test:raw-dependency-before-target";
        let target_raw = "test:raw-dependency-target";
        let unknown_raw = "test:raw-unknown-format";
        let newer_raw = "test:raw-newer-revision";
        let older_raw = "test:raw-older-revision";
        for raw in [dependency_raw, target_raw, unknown_raw, newer_raw, older_raw] {
            add_source_raw(&mut conn, source, raw);
        }

        let target_iri = crate::core_ontology::data_sync::build_deterministic_iri("foundation", "Thing", "arriving-target");
        let dependency = DataSyncEntityWrite {
            class_iri: "test:Thing".into(), external_id: "dependent-event".into(),
            properties: serde_json::json!({"label":"Dependent", "test:linksTo":{"@iri":target_iri.clone()}}),
            target_iri: None, resolve_unique: None, replace_properties: Vec::new(), require_compatible_existing_properties: Vec::new(), revision_guard: None,
        };
        let first_attempt = write_datasync_entities(&mut conn, source, dependency_raw, &[dependency.clone()], true).unwrap_err();
        assert!(first_attempt.contains("does not exist in the graph"), "{first_attempt}");
        assert!(datasync_mark_raw_error(&mut conn, &serde_json::json!({
            "data_source_iri":source,"raw_record_iri":dependency_raw,"outcome":"deferred","reason":"deferred_dependency:target_missing"
        })).success);
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, dependency_raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));

        let target = DataSyncEntityWrite {
            class_iri: "test:Thing".into(), external_id: "arriving-target".into(),
            properties: serde_json::json!({"label":"Target"}), target_iri: None, resolve_unique: None,
            replace_properties: Vec::new(), require_compatible_existing_properties: Vec::new(), revision_guard: None,
        };
        let target_result: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, target_raw, &[target], true).unwrap()).unwrap();
        assert_eq!(target_result, vec![target_iri.clone()]);

        let mut revision = |raw: &str, label: &str, timestamp: &str| {
            let entity = DataSyncEntityWrite {
                class_iri: "test:Thing".into(), external_id: "revisioned-item".into(),
                properties: serde_json::json!({"label":label,"test:when":{"@value":timestamp,"@type":"xsd:dateTime"}}),
                target_iri: None, resolve_unique: None, replace_properties: vec!["label".into(),"test:when".into()],
                require_compatible_existing_properties: Vec::new(), revision_guard: Some(("test:when".into(),timestamp.into())),
            };
            serde_json::from_str::<Vec<String>>(&write_datasync_entities(&mut conn, source, raw, &[entity], true).unwrap()).unwrap()
        };
        let newer = revision(newer_raw, "newer", "2026-05-02T00:00:00Z");
        let older = revision(older_raw, "older", "2026-05-01T00:00:00Z");
        assert_eq!(newer, older);
        assert_eq!(crate::owl::get_literal_property(&conn, &newer[0], "rdfs:label").unwrap().as_deref(), Some("newer"));

        assert!(datasync_mark_raw_error(&mut conn, &serde_json::json!({
            "data_source_iri":source,"raw_record_iri":unknown_raw,"outcome":"ignored","reason":"unsupported_event_type"
        })).success);
        let unknown = crate::core_ontology::data_sync::inspect_raw_record(&conn, unknown_raw).unwrap();
        assert_eq!(unknown.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_SKIPPED));
        assert_eq!(unknown.transform_error.as_deref(), Some("unsupported_event_type"));
        assert!(crate::owl::get_iri_property(&conn, unknown_raw, "foundation:transformedInto").unwrap().is_none());

        // Reopen the durable fixture to model worker restart before support is enabled.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("datasync-retry.db");
        let path_sql = path.to_string_lossy();
        conn.execute_batch(&format!("VACUUM INTO '{}'", path_sql.replace('\'', "''"))).unwrap();
        drop(conn);
        let mut conn = Connection::open(&path).unwrap();
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, dependency_raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, unknown_raw).unwrap().transform_error.as_deref(), Some("unsupported_event_type"));

        assert!(requeue_raw_for_retry(&mut conn, unknown_raw).is_err());
        let eligible = datasync_list_raw(&conn, &serde_json::json!({
            "data_source_iri": source,
            "transform_status": "foundation:Pending",
            "include_unsupported": false,
            "limit": 100
        }));
        assert!(eligible.success, "{:?}", eligible.error);
        assert!(!eligible.result.unwrap()["items"].as_array().unwrap().iter().any(|item| item["iri"] == unknown_raw));

        let resumed: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, dependency_raw, &[dependency], true).unwrap()).unwrap();
        assert_eq!(crate::owl::get_iri_property(&conn, &resumed[0], "test:linksTo").unwrap().as_deref(), Some(target_iri.as_str()));
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, dependency_raw).unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));

        let ignored = crate::core_ontology::data_sync::inspect_raw_record(&conn, unknown_raw).unwrap();
        assert_eq!(ignored.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_SKIPPED));
        assert_eq!(ignored.transform_error.as_deref(), Some("unsupported_event_type"));
    }

    #[test]
    fn deferred_dependency_stays_pending_with_reason() {
        let (mut conn, source, raw) = setup();
        let marked = datasync_mark_raw_error(&mut conn, &serde_json::json!({
            "data_source_iri": source,
            "raw_record_iri": raw,
            "outcome":"deferred","reason": "deferred_dependency:target_missing"
        }));
        assert!(marked.success, "{:?}", marked.error);
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(detail.transform_status.as_deref(), Some("foundation:Pending"));
        assert_eq!(detail.transform_error.as_deref(), Some("deferred_dependency:target_missing"));
    }

    #[test]
    fn unsupported_replaces_previous_deferred_reason_and_stops_selection() {
        let (mut conn, source, raw) = setup();
        for (outcome, reason) in [("deferred", "deferred_dependency:target_missing"), ("ignored", "unsupported:retry_limit")] {
            let marked = datasync_mark_raw_error(&mut conn, &serde_json::json!({
                "data_source_iri":source,"raw_record_iri":raw,"outcome":outcome,"reason":reason
            }));
            assert!(marked.success, "{:?}", marked.error);
        }
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(detail.transform_error.as_deref(), Some("unsupported:retry_limit"));
        assert_eq!(detail.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_SKIPPED));
        assert_eq!(detail.retry_count, None, "no workflow started in this fixture");
        assert_eq!(crate::owl::get_literal_property(&conn, raw, "foundation:rawNextRetryAt").unwrap(), None);
        let (eligible, _) = crate::core_ontology::data_sync::list_eligible_raw_iris(
            &conn, source, 10, chrono::Utc::now(), &std::collections::HashSet::new()
        ).unwrap();
        assert!(!eligible.iter().any(|iri| iri == raw));
    }

    #[test]
    fn synthetic_batch_drains_supported_raws_without_repeating_deferred_or_unsupported() {
        let (mut conn, source, first) = setup();
        let supported = [first, "test:raw-batch-2", "test:raw-batch-3", "test:raw-batch-4"];
        let deferred = "test:raw-batch-deferred";
        let unsupported = "test:raw-batch-unsupported";
        for raw in supported[1..].iter().copied().chain([deferred, unsupported]) {
            add_source_raw(&mut conn, source, raw);
        }
        let before = crate::core_ontology::data_sync::list_eligible_raw_iris(
            &conn, source, 100, chrono::Utc::now(), &std::collections::HashSet::new()
        ).unwrap().0;
        assert_eq!(before.len(), 6);
        for (index, raw) in supported.iter().enumerate() {
            let entity = DataSyncEntityWrite {
                class_iri: "test:Thing".into(), external_id: format!("batch-item-{index}"),
                properties: serde_json::json!({"label":format!("Synthetic item {index}")}),
                target_iri: None, resolve_unique: None, replace_properties: Vec::new(),
                require_compatible_existing_properties: Vec::new(), revision_guard: None,
            };
            let result = write_datasync_entities(&mut conn, source, raw, &[entity.clone()], true).unwrap();
            assert_eq!(write_datasync_entities(&mut conn, source, raw, &[entity], true).unwrap(), result);
        }
        for (raw, outcome, reason) in [(deferred, "deferred", "deferred_dependency:target_missing"), (unsupported, "ignored", "unsupported:format")] {
            let result = datasync_mark_raw_error(&mut conn, &serde_json::json!({
                "data_source_iri":source,"raw_record_iri":raw,"outcome":outcome,"reason":reason
            }));
            assert!(result.success, "{:?}", result.error);
        }
        for raw in supported {
            assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap().transform_status.as_deref(),
                Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
        }
        let after = crate::core_ontology::data_sync::list_eligible_raw_iris(
            &conn, source, 100, chrono::Utc::now(), &std::collections::HashSet::new()
        ).unwrap().0;
        assert!(after.is_empty(), "deferred waits for deadline and unsupported is excluded");
    }

    #[test]
    fn explicit_raw_selection_leaves_other_conversation_raw_pending() {
        let (mut conn, source, selected) = setup();
        let other_conversation = "test:raw-other-conversation";
        add_source_raw(&mut conn, source, other_conversation);
        let allowed = std::collections::HashSet::from([selected.to_string()]);
        let (items, invalid) = crate::core_ontology::data_sync::list_eligible_raw_iris_for_raws(
            &conn,
            source,
            100,
            chrono::Utc::now(),
            &std::collections::HashSet::new(),
            Some(&allowed),
        ).unwrap();
        assert!(invalid.is_empty());
        assert_eq!(items, vec![selected.to_string()]);
        crate::core_ontology::data_sync::mark_raw_transformed(&mut conn, selected, &[]).unwrap();
        assert_eq!(
            crate::core_ontology::data_sync::inspect_raw_record(&conn, other_conversation)
                .unwrap().transform_status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_PENDING),
        );
    }

    mod attempt_tests {
        use super::*;
        include!("data_sync/attempt_tests.rs");
    }

    mod ignored_tests {
        use super::*;
        include!("data_sync/ignored_tests.rs");
    }

    #[test]
    fn ignored_raw_is_terminal_with_reason_and_requires_owning_source() {
        let (mut conn, source, raw) = setup();
        let marked = datasync_mark_raw_error(
            &mut conn,
            &serde_json::json!({
                "data_source_iri": source,
                "raw_record_iri": raw,
                "outcome":"ignored","reason": "unsupported_event_type"
            }),
        );
        assert!(marked.success, "{:?}", marked.error);
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw)
            .expect("inspect ignored record");
        assert_eq!(detail.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_SKIPPED));
        assert_eq!(detail.transform_error.as_deref(), Some("unsupported_event_type"));
        assert!(detail.raw_payload.is_some(), "Ignored preserves the structured RAW payload");
        assert!(crate::core_ontology::data_sync::validate_retryable(&conn, raw).is_err());
        let wrong_source = datasync_mark_raw_error(
            &mut conn,
            &serde_json::json!({
                "data_source_iri": "foundation:DataSource_other",
                "raw_record_iri": raw,
                "outcome":"ignored","reason": "unsupported_event_type"
            }),
        );
        assert!(!wrong_source.success);
        assert!(wrong_source.error.unwrap().contains("does not belong"));
    }

    #[test]
    fn list_raw_skips_unsupported_pending_without_hiding_it_from_explicit_inspection() {
        let (mut conn, source, supported_raw) = setup();
        let unsupported_raw = "foundation:RawDataRecord_unsupported_newer";
        Individual::new(unsupported_raw)
            .assert(&mut conn, "foundation:RawDataRecord", unsupported_raw, "sync_alt", "fixture")
            .expect("create newer unsupported record");
        Individual::new(unsupported_raw)
            .add_property(&mut conn, "foundation:belongsToDataSource", vec![Object::Iri(source.into())], "fixture")
            .unwrap();
        Individual::new(unsupported_raw)
            .add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "fixture")
            .unwrap();
        Individual::new(unsupported_raw)
            .add_property(&mut conn, "foundation:rawPayload", vec![Object::Literal {
                value: "{\"kind\":\"future\"}".into(), datatype: Some("xsd:string".into()), language: None,
            }], "fixture")
            .unwrap();
        Individual::new(unsupported_raw)
            .add_property(&mut conn, "foundation:transformError", vec![Object::Literal {
                value: "unsupported_event_type".into(), datatype: Some("xsd:string".into()), language: None,
            }], "fixture")
            .unwrap();

        let public_view = datasync_list_raw(&conn, &serde_json::json!({
            "data_source_iri": source,
            "transform_status": "foundation:Pending",
            "limit": 1
        }));
        assert!(public_view.success, "{:?}", public_view.error);
        let items = public_view.result.unwrap()["items"].as_array().unwrap().clone();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["iri"], unsupported_raw, "default listing keeps unsupported Pending visible");

        let available = datasync_list_raw(&conn, &serde_json::json!({
            "data_source_iri": source,
            "transform_status": "foundation:Pending",
            "limit": 1,
            "include_unsupported": false
        }));
        assert!(available.success, "{:?}", available.error);
        let eligible = available.result.unwrap()["items"].as_array().unwrap().clone();
        assert_eq!(eligible.len(), 1);
        assert_eq!(eligible[0]["iri"], supported_raw);

        let inspect = datasync_list_raw(&conn, &serde_json::json!({
            "data_source_iri": source,
            "transform_status": "foundation:Pending",
            "limit": 1,
            "include_unsupported": true
        }));
        assert!(inspect.success, "{:?}", inspect.error);
        let visible = inspect.result.unwrap()["items"].as_array().unwrap().clone();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0]["iri"], unsupported_raw);
    }

    #[test]
    fn list_raw_scans_synthetic_unsupported_prefix_without_starving_supported_records() {
        use crate::eavto::Triple;

        let (mut conn, source, initial_raw) = setup();
        Individual::new(initial_raw)
            .add_property(
                &mut conn,
                "foundation:transformError",
                vec![Object::Literal {
                    value: "unsupported:synthetic_fixture".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "fixture",
            )
            .expect("mark initial fixture record unsupported");
        let mut triples = Vec::with_capacity(541 * 3 + 536);
        for index in 0..535 {
            let iri = format!("foundation:RawDataRecord_unsupported_{index:04}");
            triples.extend([
                Triple::new(iri.as_str(), "rdf:type", Object::Iri("foundation:RawDataRecord".into())),
                Triple::new(iri.as_str(), "foundation:belongsToDataSource", Object::Iri(source.into())),
                Triple::new(iri.as_str(), "foundation:hasStatus", Object::Iri("foundation:Pending".into())),
                Triple::new(iri.as_str(), "foundation:transformError", Object::Literal {
                    value: "unsupported:synthetic_fixture".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }),
            ]);
        }
        let mut supported = Vec::new();
        for index in 0..5 {
            let iri = format!("foundation:RawDataRecord_supported_{index:04}");
            supported.push(iri.clone());
            triples.extend([
                Triple::new(iri.as_str(), "rdf:type", Object::Iri("foundation:RawDataRecord".into())),
                Triple::new(iri.as_str(), "foundation:belongsToDataSource", Object::Iri(source.into())),
                Triple::new(iri.as_str(), "foundation:hasStatus", Object::Iri("foundation:Pending".into())),
            ]);
        }
        crate::eavto::store::assert_triples(&mut conn, &triples, "fixture")
            .expect("seed synthetic pending records");

        let started = std::time::Instant::now();
        let result = datasync_list_raw(&conn, &serde_json::json!({
            "data_source_iri": source,
            "transform_status": "foundation:Pending",
            "include_unsupported": false,
            "limit": 100
        }));
        let elapsed = started.elapsed();

        assert!(result.success, "{:?}", result.error);
        let result = result.result.unwrap();
        let items = result["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(
            items.iter().filter_map(|item| item["iri"].as_str()).collect::<Vec<_>>(),
            supported.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert_eq!(result["has_more"], false);
        eprintln!("synthetic list_raw scan: 541 records, 536 unsupported, {} ms", elapsed.as_millis());
    }

    #[test]
    fn upsert_resolves_unique_conversation_before_entity_refs_and_reuses_across_sources() {
        let (mut conn, source_a, raw_a) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let source_b = "foundation:DataSource_second_channel";
        let raw_b = "foundation:RawDataRecord_second_channel";
        add_source_raw(&mut conn, source_b, raw_b);

        let create_iri = "foundation:DirectConversation_global_person_a";
        let entities_a = conversation_and_message_entities(
            source_a,
            "foundation:Person_confirmed_a",
            create_iri,
            "message-source-a",
        );
        let result_a = write_datasync_entities(&mut conn, source_a, raw_a, &entities_a, true)
            .expect("first source creates direct conversation and linked message atomically");
        let entity_iris_a: Vec<String> = serde_json::from_str(&result_a).unwrap();
        assert_eq!(entity_iris_a[0], create_iri);
        let message_link = crate::owl::get_all_iri_properties(
            &conn,
            &entity_iris_a[1],
            "test:linksTo",
        )
        .unwrap();
        assert_eq!(message_link, vec![create_iri.to_string()]);

        let entities_b = conversation_and_message_entities(
            source_b,
            "foundation:Person_confirmed_a",
            create_iri,
            "message-source-b",
        );
        let result_b = write_datasync_entities(&mut conn, source_b, raw_b, &entities_b, true)
            .expect("another channel reuses the same direct conversation");
        let entity_iris_b: Vec<String> = serde_json::from_str(&result_b).unwrap();
        assert_eq!(entity_iris_b[0], entity_iris_a[0]);
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, &entity_iris_b[1], "test:linksTo").unwrap(),
            vec![entity_iris_a[0].clone()],
        );
        assert_eq!(
            crate::core_ontology::data_sync::inspect_raw_record(&conn, raw_a).unwrap().transform_status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED),
        );
        assert_eq!(
            crate::core_ontology::data_sync::inspect_raw_record(&conn, raw_b).unwrap().transform_status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED),
        );

        // A valid pre-existing direct conversation at a legacy/non-derived IRI
        // wins over the create fallback and keeps its identity.
        let legacy_iri = "test:LegacyDirectConversation";
        Individual::new(legacy_iri)
            .assert(&mut conn, "foundation:Conversation", "Legacy direct conversation", "sync_alt", "fixture")
            .unwrap();
        Individual::new(legacy_iri)
            .add_property(&mut conn, "foundation:conversationDirectPeer", vec![Object::Iri("foundation:Person_confirmed_b".into())], "fixture")
            .unwrap();
        let raw_legacy = "foundation:RawDataRecord_legacy_direct";
        add_source_raw(&mut conn, source_a, raw_legacy);
        let legacy_entities = conversation_and_message_entities(
            source_a,
            "foundation:Person_confirmed_b",
            "foundation:DirectConversation_fallback_different_from_legacy",
            "message-legacy-peer",
        );
        let legacy_result = write_datasync_entities(&mut conn, source_a, raw_legacy, &legacy_entities, true)
            .expect("unique exact existing match is reused regardless of create fallback");
        let legacy_iris: Vec<String> = serde_json::from_str(&legacy_result).unwrap();
        assert_eq!(legacy_iris[0], legacy_iri);
    }

    #[test]
    fn resolve_unique_rejects_ambiguous_wrong_type_retracted_and_occupied_fallback() {
        let (mut conn, source, _) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let person_a = "foundation:Person_confirmed_a";
        let person_b = "foundation:Person_confirmed_b";
        let person_c = "foundation:Person_confirmed_c";
        let person_d = "foundation:Person_confirmed_d";

        add_source_raw(&mut conn, source, "foundation:RawDataRecord_legacy_single_value_guard");
        let legacy_extra_peer = serde_json::json!({
            "class_iri": "foundation:Conversation", "external_id": "legacy-extra-peer",
            "properties": {"label": "Synthetic conversation", "foundation:conversationDirectPeer": [
                {"@iri": person_a}, {"@iri": person_b}
            ]},
            "resolve_unique": {
                "property_iri": "foundation:conversationDirectPeer", "value": {"@iri": person_a},
                "create_iri": "foundation:Conversation_legacy_extra_peer", "require_single_value": true
            }
        });
        let error = match parse_datasync_entity_write(&legacy_extra_peer) {
            Ok(_) => panic!("legacy single-value guard must reject an extra configured value"),
            Err(error) => error,
        };
        assert!(error.contains("exactly one configured property value"), "{error}");
        assert_eq!(crate::core_ontology::data_sync::inspect_raw_record(&conn, "foundation:RawDataRecord_legacy_single_value_guard").unwrap().transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));

        fn add_conversation(conn: &mut Connection, iri: &str, peers: &[&str]) {
            Individual::new(iri)
                .assert(conn, "foundation:Conversation", iri, "sync_alt", "fixture")
                .unwrap();
            crate::eavto::store::assert_triples(
                conn,
                &peers
                    .iter()
                    .map(|peer| crate::eavto::Triple::new(
                        iri,
                        "foundation:conversationDirectPeer",
                        Object::Iri((*peer).into()),
                    ))
                    .collect::<Vec<_>>(),
                "fixture",
            )
            .unwrap();
        }
        fn attempt(
            conn: &mut Connection,
            source: &str,
            raw: &str,
            person: &str,
            fallback: &str,
            message_id: &str,
        ) -> Result<String, String> {
            add_source_raw(conn, source, raw);
            let entities = conversation_and_message_entities(source, person, fallback, message_id);
            let result = write_datasync_entities(conn, source, raw, &entities, true);
            if result.is_err() {
                assert_eq!(
                    crate::core_ontology::data_sync::inspect_raw_record(conn, raw)
                        .unwrap()
                        .transform_status
                        .as_deref(),
                    Some(crate::core_ontology::data_sync::STATUS_PENDING),
                    "failed unique resolution must roll back RAW completion"
                );
            }
            result
        }

        add_conversation(&mut conn, "test:Conversation_multi_a", &[person_a]);
        add_conversation(&mut conn, "test:Conversation_multi_b", &[person_a]);
        let multiple = attempt(
            &mut conn, source, "foundation:RawDataRecord_multi_match", person_a,
            "foundation:DirectConversation_fallback_multi", "message-multi-match",
        ).unwrap_err();
        assert!(multiple.contains("multiple"), "{multiple}");

        add_conversation(&mut conn, "test:Conversation_two_peers", &[person_b, person_a]);
        let extra_peer = attempt(
            &mut conn, source, "foundation:RawDataRecord_extra_peer", person_b,
            "foundation:DirectConversation_fallback_extra", "message-extra-peer",
        ).unwrap_err();
        assert!(extra_peer.contains("multiple or conflicting values"), "{extra_peer}");
        // The generic resolver does not impose single-valuedness unless the
        // descriptor asks for it; another multivalued relation can reuse the
        // exact match while retaining its other values.
        let mut multivalue_entities = conversation_and_message_entities(
            source, person_b, "foundation:DirectConversation_unused_multi", "message-multivalue",
        );
        multivalue_entities[0]
            .resolve_unique
            .as_mut()
            .unwrap()
            .require_single_value = false;
        add_source_raw(&mut conn, source, "foundation:RawDataRecord_multivalue_allowed");
        let multi_value_result = write_datasync_entities(
            &mut conn,
            source,
            "foundation:RawDataRecord_multivalue_allowed",
            &multivalue_entities,
            true,
        );
        assert!(multi_value_result.is_ok(), "generic multivalued property should not inherit the conversation guard: {multi_value_result:?}");

        crate::eavto::store::assert_triples(
            &mut conn,
            &[crate::eavto::Triple::new(
                "test:Thing_wrong_class",
                "rdf:type",
                Object::Iri("test:Thing".into()),
            ), crate::eavto::Triple::new(
                "test:Thing_wrong_class",
                "foundation:conversationDirectPeer",
                Object::Iri(person_c.into()),
            )],
            "fixture",
        ).unwrap();
        let wrong_class = attempt(
            &mut conn, source, "foundation:RawDataRecord_wrong_class", person_c,
            "foundation:DirectConversation_fallback_wrong_class", "message-wrong-class",
        ).unwrap_err();
        assert!(wrong_class.contains("is not an instance"), "{wrong_class}");

        Individual::new("foundation:DirectConversation_occupied")
            .assert(&mut conn, "test:Thing", "Occupied fallback", "sync_alt", "fixture")
            .unwrap();
        let occupied = attempt(
            &mut conn, source, "foundation:RawDataRecord_occupied", person_d,
            "foundation:DirectConversation_occupied", "message-occupied",
        ).unwrap_err();
        assert!(occupied.contains("occupied without the requested match"), "{occupied}");

        add_conversation(&mut conn, "test:Conversation_retracted", &[person_d]);
        let link = crate::owl::query_by_entity_predicate(
            &conn, "test:Conversation_retracted", "foundation:conversationDirectPeer",
        ).unwrap().triples.into_iter().next().unwrap();
        crate::eavto::store::retract_triples(&mut conn, &[link], "fixture").unwrap();
        let retracted = attempt(
            &mut conn, source, "foundation:RawDataRecord_retracted", person_d,
            "test:Conversation_retracted", "message-retracted",
        ).unwrap_err();
        assert!(retracted.contains("occupied without the requested match"), "{retracted}");
    }

    #[test]
    fn transform_failure_classifies_identity_conflicts_without_exposing_details() {
        assert_eq!(transform_failure_reason(Some("Runtime error: datasync_identity_conflict: sensitive target (line 42)")), "datasync_identity_conflict");
        assert_eq!(transform_failure_reason(Some("DATASYNC_IDENTITY_CONFLICT: timed out")), "datasync_identity_conflict");
        assert_eq!(transform_failure_reason(Some("request timed out")), "transform_execution_timeout");
        assert_eq!(transform_failure_reason(Some("timeout")), "transform_execution_timeout");
        assert_eq!(transform_failure_reason(Some("target not found")), "transform_execution_not_found");
        assert_eq!(transform_failure_reason(Some("unexpected private detail")), "transform_execution_failed");
        assert_eq!(transform_failure_reason(None), "transform_execution_failed");
    }

    #[test]
    fn identity_conflict_defers_pending_raw_with_a_retry_deadline() {
        let (mut conn, source, raw) = setup();
        let reason = transform_failure_reason(Some("Runtime error: datasync_identity_conflict: private detail"));
        crate::owl::with_transaction(&mut conn, |conn| {
            crate::core_ontology::data_sync::defer_raw_retry_in_transaction(
                conn, source, raw, reason, chrono::Utc::now(),
            )?;
            Ok(())
        }).expect("defer conflict");
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(detail.transform_status.as_deref(), Some("foundation:Pending"));
        assert_eq!(detail.transform_error.as_deref(), Some("datasync_identity_conflict"));
        let retry = crate::owl::get_literal_property(&conn, raw, "foundation:rawNextRetryAt").unwrap();
        assert!(retry.is_some(), "conflict must retain its retry deadline");
        assert!(!crate::core_ontology::data_sync::raw_retry_is_eligible(retry.as_deref(), chrono::Utc::now()).unwrap());
        assert!(crate::owl::get_all_iri_properties(&conn, raw, "foundation:transformedInto").unwrap().is_empty());
    }

    #[test]
    fn requeue_deferred_is_source_scoped_and_does_not_retry_permanent_errors() {
        let (mut conn, source, raw) = setup();
        // Historical records can still carry deferred dependencies in Error.
        crate::core_ontology::data_sync::mark_raw_error(&mut conn, raw, "deferred_dependency:target_not_imported").unwrap();
        let requeued = datasync_requeue_deferred(&mut conn, &serde_json::json!({"data_source_iri":source}));
        assert!(requeued.success, "requeue deferred failed: {:?}", requeued.error);
        assert_eq!(requeued.result.unwrap()["requeued_count"], 1);
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(detail.transform_status.as_deref(), Some("foundation:Pending"));
        assert!(detail.transform_error.is_none());
        assert_eq!(detail.retry_count, None, "no workflow started in this fixture");

        assert!(datasync_mark_raw_error(
            &mut conn,
            &serde_json::json!({"data_source_iri":source,"raw_record_iri":raw,"outcome":"ignored","reason":"unsupported_event_type"}),
        ).success);
        let requeued = datasync_requeue_deferred(&mut conn, &serde_json::json!({"data_source_iri":source}));
        assert_eq!(requeued.result.unwrap()["requeued_count"], 0);
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(detail.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_SKIPPED));
        assert_eq!(detail.transform_error.as_deref(), Some("unsupported_event_type"));
    }

    #[test]
    fn media_failure_can_persist_message_then_retry_raw_before_completion() {
        let (mut conn, source, raw) = setup();
        let entity = DataSyncEntityWrite {
            class_iri: "test:Thing".into(),
            external_id: "message-with-media".into(),
            properties: serde_json::json!({"label":"caption survives attachment failure"}),
            target_iri: None,
            resolve_unique: None,
            replace_properties: Vec::new(),
            require_compatible_existing_properties: Vec::new(), revision_guard: None,
        };
        let entity_iris: Vec<String> = serde_json::from_str(
            &write_datasync_entities(&mut conn, source, raw, &[entity.clone()], false)
                .expect("domain text can persist while media remains unresolved"),
        ).expect("entity result");
        assert!(crate::owl::Individual::exists(&conn, &entity_iris[0]).unwrap());
        assert_eq!(
            crate::core_ontology::data_sync::inspect_raw_record(&conn, raw)
                .unwrap().transform_status.as_deref(),
            Some("foundation:Pending"),
            "partial domain write cannot claim the staged event is transformed"
        );
        assert!(datasync_mark_raw_error(
            &mut conn,
            &serde_json::json!({"data_source_iri":source,"raw_record_iri":raw,"outcome":"deferred","reason":"deferred_dependency:media_download_failed"}),
        ).success);
        let requeued = datasync_requeue_deferred(&mut conn, &serde_json::json!({"data_source_iri":source}));
        assert!(requeued.success, "retry queue: {:?}", requeued.error);
        assert_eq!(requeued.result.unwrap()["requeued_count"], 0, "new deferrals remain Pending");
        let replayed: Vec<String> = serde_json::from_str(
            &write_datasync_entities(&mut conn, source, raw, &[entity], true)
                .expect("retry attaches media and completes the same event"),
        ).expect("replay result");
        assert_eq!(replayed, entity_iris, "retry updates the existing deterministic message");
        assert_eq!(
            crate::core_ontology::data_sync::inspect_raw_record(&conn, raw)
                .unwrap().transform_status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)
        );
    }

    #[test]
    fn source_ack_failure_keeps_pending_result_and_retry_is_idempotent() {
        let (mut conn, source, raw) = setup();
        let entity = DataSyncEntityWrite {
            class_iri: "test:Thing".into(),
            external_id: "ack-retry-item".into(),
            properties: serde_json::json!({"label":"durable before source acknowledgement"}),
            target_iri: None,
            resolve_unique: None,
            replace_properties: Vec::new(),
            require_compatible_existing_properties: Vec::new(), revision_guard: None,
        };

        let first: Vec<String> = serde_json::from_str(
            &write_datasync_entities(&mut conn, source, raw, &[entity.clone()], false)
                .expect("persist domain result before source acknowledgement"),
        ).unwrap();
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(detail.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        let links = crate::owl::get_all_iri_properties(&conn, raw, "foundation:transformedInto").unwrap();
        assert_eq!(links, first, "the pending RAW retains its exact durable result link");

        defer_raw_after_source_ack_failure(&mut conn, source, raw).unwrap();
        let failed = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(failed.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert_eq!(failed.transform_error.as_deref(), Some("source_acknowledgement_failed"));
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, raw, "foundation:transformedInto").unwrap(),
            first,
            "failed acknowledgement keeps the durable result linked",
        );

        let replay: Vec<String> = serde_json::from_str(
            &write_datasync_entities(&mut conn, source, raw, &[entity], false)
                .expect("retry the same idempotent upsert"),
        ).unwrap();
        assert_eq!(replay, first, "retry reuses the same deterministic entity");
        let sync_target = crate::core_ontology::data_sync::lookup_sync_record_target(
            &conn,
            source,
            "ack-retry-item",
        ).unwrap();
        assert_eq!(sync_target.as_deref(), first.first().map(String::as_str));
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, raw, "foundation:transformedInto").unwrap(),
            first,
            "retry does not add duplicate result links",
        );

        complete_raw_after_source_ack(&mut conn, source, raw).expect("complete only after ACK succeeds");
        let completed = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).unwrap();
        assert_eq!(completed.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
        assert!(completed.transform_error.is_none());
    }

    #[test]
    fn catalog_preflight_preserves_stale_target_and_processes_other_entity() {
        let (mut conn, source, old_raw) = setup();
        for (iri, property_type, range) in [
            ("foundation:dataSourceCatalogService", "object", "owl:Thing"),
            ("foundation:syncRunRawRecord", "object", "owl:Thing"),
            ("foundation:syncLastAppliedRawRecord", "object", "owl:Thing"),
            ("foundation:syncLastObservedRawRecord", "object", "owl:Thing"),
        ] {
            define(&mut conn, "define_property", serde_json::json!({"operations": [{"iri":iri,"label":iri,"property_type":property_type,"range":range}]}));
        }
        for (class, properties) in [
            ("foundation:DataSource", vec!["foundation:dataSourceCatalogService"]),
            ("foundation:SyncRecord", vec!["foundation:syncLastAppliedRawRecord", "foundation:syncLastObservedRawRecord"]),
            ("foundation:SyncRun", vec!["foundation:belongsToDataSource", "foundation:syncRunRawRecord"]),
        ] {
            define(&mut conn, "define_class", serde_json::json!({"operations": [{"iri":class,"label":class,"icon":"sync_alt","super_classes":["owl:Thing"],"add_properties":properties}]}));
        }
        Individual::new(source).add_property(&mut conn, "foundation:dataSourceCatalogService", vec![Object::Iri("foundation:Pending".into())], "test").unwrap();
        for run in ["test:run-old", "test:run-middle", "test:run-new"] {
            Individual::new(run).assert(&mut conn, "foundation:SyncRun", run, "sync_alt", "test").unwrap();
            Individual::new(run).add_property(&mut conn, "foundation:belongsToDataSource", vec![Object::Iri(source.into())], "test").unwrap();
        }
        let new_raw = "test:raw-new";
        Individual::new(new_raw).assert(&mut conn, "foundation:RawDataRecord", new_raw, "sync_alt", "test").unwrap();
        Individual::new(new_raw).add_property(&mut conn, "foundation:belongsToDataSource", vec![Object::Iri(source.into())], "test").unwrap();
        Individual::new(new_raw).add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "test").unwrap();
        for (run, raw) in [("test:run-old",old_raw),("test:run-new",new_raw)] {
            Individual::new(run).add_property(&mut conn, "foundation:syncRunRawRecord", vec![Object::Iri(raw.into())], "test").unwrap();
        }
        let mk = |id: &str, target: Option<&str>, properties: Value| DataSyncEntityWrite { class_iri:"test:Thing".into(), external_id:id.into(), properties, target_iri:target.map(str::to_string), resolve_unique:None, replace_properties:vec![], require_compatible_existing_properties:Vec::new(), revision_guard:None };
        let actual = "test:actual-target";
        write_datasync_entities(&mut conn, source, new_raw, &[mk("old", Some(actual), serde_json::json!({"label":"newest"}))], true).unwrap();
        let result = write_datasync_entities(&mut conn, source, old_raw, &[
            mk("old",None,serde_json::json!({"label":"outdated"})),
            mk("new",None,serde_json::json!({"label":"valid", "test:linksTo":[{"@entity":{"class_iri":"test:Thing","external_id":"old"}}]})),
        ],true).unwrap();
        let iris: Vec<String> = serde_json::from_str(&result).unwrap();
        assert_eq!(iris[0],actual);
        assert_eq!(crate::owl::get_literal_property(&conn,actual,"rdfs:label").unwrap().as_deref(),Some("newest"));
        assert_eq!(crate::owl::get_iri_property(&conn,&iris[1],"test:linksTo").unwrap().as_deref(),Some(actual));

        // A newer run whose revision guard suppresses a write still advances
        // observed order; an intermediate run must not overwrite it.
        for (run, raw) in [("test:run-old","test:raw-base"),("test:run-middle","test:raw-middle"),("test:run-new","test:raw-head")] {
            Individual::new(raw).assert(&mut conn, "foundation:RawDataRecord", raw, "sync_alt", "test").unwrap();
            Individual::new(raw).add_property(&mut conn, "foundation:belongsToDataSource", vec![Object::Iri(source.into())], "test").unwrap();
            Individual::new(raw).add_property(&mut conn, "foundation:hasStatus", vec![Object::Iri("foundation:Pending".into())], "test").unwrap();
            Individual::new(run).add_property(&mut conn, "foundation:syncRunRawRecord", vec![Object::Iri(raw.into())], "test").unwrap();
        }
        let revision_entity = |label: &str, date: &str| {
            let mut entity=mk("revision",Some("test:revision-target"),serde_json::json!({"label":label,"test:when":{"@value":date,"@type":"xsd:dateTime"}}));
            entity.revision_guard=Some(("test:when".into(),date.into())); entity
        };
        write_datasync_entities(&mut conn,source,"test:raw-base",&[revision_entity("base","2026-02-01T00:00:00Z")],true).unwrap();
        write_datasync_entities(&mut conn,source,"test:raw-head",&[revision_entity("new-noop","2026-01-01T00:00:00Z")],true).unwrap();
        write_datasync_entities(&mut conn,source,"test:raw-middle",&[revision_entity("must-not-overwrite","2026-03-01T00:00:00Z")],true).unwrap();
        assert_eq!(crate::owl::get_literal_property(&conn,"test:revision-target","rdfs:label").unwrap().as_deref(),Some("base"));
        let sync=crate::core_ontology::data_sync::sync_record_identity_candidate("foundation","revision");
        assert_eq!(crate::owl::get_iri_property(&conn,&sync,"foundation:syncLastAppliedRawRecord").unwrap().as_deref(),Some("test:raw-base"));
        assert_eq!(crate::owl::get_iri_property(&conn,&sync,"foundation:syncLastObservedRawRecord").unwrap().as_deref(),Some("test:raw-head"));

        // The same identity changes A→B→A; an earlier run completing late
        // must not overwrite the newest applied state.
        for (run, raw) in [("test:seq-run-a","test:seq-raw-a"),("test:seq-run-delayed","test:seq-raw-delayed"),("test:seq-run-b","test:seq-raw-b"),("test:seq-run-a2","test:seq-raw-a2")] {
            Individual::new(run).assert(&mut conn,"foundation:SyncRun",run,"sync_alt","test").unwrap();
            Individual::new(run).add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
            Individual::new(raw).assert(&mut conn,"foundation:RawDataRecord",raw,"sync_alt","test").unwrap();
            Individual::new(raw).add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
            Individual::new(raw).add_property(&mut conn,"foundation:hasStatus",vec![Object::Iri("foundation:Pending".into())],"test").unwrap();
            Individual::new(run).add_property(&mut conn,"foundation:syncRunRawRecord",vec![Object::Iri(raw.into())],"test").unwrap();
        }
        for (raw,label,expected) in [("test:seq-raw-a","A","A"),("test:seq-raw-b","B","B"),("test:seq-raw-a2","A","A"),("test:seq-raw-delayed","old","A")] {
            let result=write_datasync_entities(&mut conn,source,raw,&[mk("sequence",Some("test:sequence-target"),serde_json::json!({"label":label}))],true).unwrap();
            let result:Vec<String>=serde_json::from_str(&result).unwrap();
            assert_eq!(result,vec!["test:sequence-target".to_string()]);
            assert_eq!(crate::owl::get_literal_property(&conn,"test:sequence-target","rdfs:label").unwrap().as_deref(),Some(expected));
        }
        assert_eq!(crate::owl::get_literal_property(&conn,"test:sequence-target","rdfs:label").unwrap().as_deref(),Some("A"));
        let sequence_sync=crate::core_ontology::data_sync::sync_record_identity_candidate("foundation","sequence");
        assert_eq!(crate::owl::get_iri_property(&conn,&sequence_sync,"foundation:syncLastAppliedRawRecord").unwrap().as_deref(),Some("test:seq-raw-a2"));

        // A known SyncRecord target must not bypass duplicate unique matches.
        Individual::new("test:run-latest").assert(&mut conn,"foundation:SyncRun","latest","sync_alt","test").unwrap();
        Individual::new("test:run-latest").add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
        Individual::new("test:raw-latest").assert(&mut conn,"foundation:RawDataRecord","latest","sync_alt","test").unwrap();
        Individual::new("test:raw-latest").add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
        Individual::new("test:raw-latest").add_property(&mut conn,"foundation:hasStatus",vec![Object::Iri("foundation:Pending".into())],"test").unwrap();
        Individual::new("test:run-latest").add_property(&mut conn,"foundation:syncRunRawRecord",vec![Object::Iri("test:raw-latest".into())],"test").unwrap();
        // A new unique value may not exist yet: update the known target.
        let mut novel=mk("old",None,serde_json::json!({"label":"new-value", "test:linksTo":[{"@iri":"foundation:Status_1781300928559"}]}));
        novel.resolve_unique=Some(DataSyncUniqueResolution { criteria:vec![DataSyncUniqueCriterion { property_path:vec!["test:linksTo".into()], value:DataSyncUniqueValue::Object(Object::Iri("foundation:Status_1781300928559".into())) }], legacy_property_iri:None, legacy_value:None, create_iri:"test:novel-shell".into(), create_class_iri:None, require_single_value:true, create_on_ambiguous:false, preserve_existing_on_reuse:false });
        let novel_criteria = resolve_datasync_unique_criteria(&novel.resolve_unique.as_ref().unwrap().criteria, &std::collections::HashMap::new()).unwrap();
        assert_eq!(crate::core_ontology::data_sync::find_unique_entity_by_criteria_in_transaction(&conn,"test:Thing",&novel_criteria,true,false).unwrap(),None);
        let novel_result=write_datasync_entities(&mut conn,source,"test:raw-latest",&[novel],true).unwrap();
        let novel_iris:Vec<String>=serde_json::from_str(&novel_result).unwrap();
        assert_eq!(novel_iris,vec![actual.to_string()]);
        assert!(crate::owl::get_iri_property(&conn,"test:novel-shell","rdf:type").unwrap().is_none());
        let known_criteria = vec![crate::core_ontology::data_sync::UniqueEntityCriterion { property_path:vec!["test:linksTo".into()], value:Object::Iri("foundation:Status_1781300928559".into()) }];
        assert_eq!(crate::core_ontology::data_sync::find_unique_entity_by_criteria_in_transaction(&conn,"test:Thing",&known_criteria,true,false).unwrap().as_deref(),Some(actual));

        // Matching the known target must retain preserve_existing_on_reuse.
        Individual::new("test:run-match").assert(&mut conn,"foundation:SyncRun","match","sync_alt","test").unwrap();
        Individual::new("test:run-match").add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
        Individual::new("test:raw-match").assert(&mut conn,"foundation:RawDataRecord","match","sync_alt","test").unwrap();
        Individual::new("test:raw-match").add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
        Individual::new("test:raw-match").add_property(&mut conn,"foundation:hasStatus",vec![Object::Iri("foundation:Pending".into())],"test").unwrap();
        Individual::new("test:run-match").add_property(&mut conn,"foundation:syncRunRawRecord",vec![Object::Iri("test:raw-match".into())],"test").unwrap();
        let mut matched=mk("old",None,serde_json::json!({"label":"must-preserve", "test:linksTo":[{"@iri":"foundation:Status_1781300928559"}]}));
        matched.resolve_unique=Some(DataSyncUniqueResolution { criteria:known_criteria.into_iter().map(DataSyncUniqueCriterion::from).collect(), legacy_property_iri:None, legacy_value:None, create_iri:"test:match-shell".into(), create_class_iri:None, require_single_value:true, create_on_ambiguous:false, preserve_existing_on_reuse:true });
        let matched_result=write_datasync_entities(&mut conn,source,"test:raw-match",&[matched],true).unwrap();
        let matched_iris:Vec<String>=serde_json::from_str(&matched_result).unwrap();
        assert_eq!(matched_iris,vec![actual.to_string()]);
        assert_eq!(crate::owl::get_literal_property(&conn,actual,"rdfs:label").unwrap().as_deref(),Some("new-value"));
        assert!(crate::owl::get_iri_property(&conn,"test:match-shell","rdf:type").unwrap().is_none());

        Individual::new("test:run-final").assert(&mut conn,"foundation:SyncRun","final","sync_alt","test").unwrap();
        Individual::new("test:run-final").add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
        Individual::new("test:raw-final").assert(&mut conn,"foundation:RawDataRecord","final","sync_alt","test").unwrap();
        Individual::new("test:raw-final").add_property(&mut conn,"foundation:belongsToDataSource",vec![Object::Iri(source.into())],"test").unwrap();
        Individual::new("test:raw-final").add_property(&mut conn,"foundation:hasStatus",vec![Object::Iri("foundation:Pending".into())],"test").unwrap();
        Individual::new("test:run-final").add_property(&mut conn,"foundation:syncRunRawRecord",vec![Object::Iri("test:raw-final".into())],"test").unwrap();
        Individual::new("test:other").assert(&mut conn,"test:Thing","other","sync_alt","test").unwrap();
        Individual::new("test:other").add_property(&mut conn,"foundation:hasStatus",vec![Object::Iri("foundation:Pending".into())],"test").unwrap();
        Individual::new("test:other").add_property(&mut conn,"test:linksTo",vec![Object::Iri("foundation:Status_1781300928637".into())],"test").unwrap();
        let mut conflict=mk("old",None,serde_json::json!({"label":"unsafe-other", "test:linksTo":[{"@iri":"foundation:Status_1781300928637"}]}));
        conflict.resolve_unique=Some(DataSyncUniqueResolution { criteria:vec![DataSyncUniqueCriterion { property_path:vec!["test:linksTo".into()], value:DataSyncUniqueValue::Object(Object::Iri("foundation:Status_1781300928637".into())) }], legacy_property_iri:None, legacy_value:None, create_iri:"test:other-shell".into(), create_class_iri:None, require_single_value:true, create_on_ambiguous:false, preserve_existing_on_reuse:false });
        let conflict_criteria = resolve_datasync_unique_criteria(&conflict.resolve_unique.as_ref().unwrap().criteria, &std::collections::HashMap::new()).unwrap();
        assert_eq!(crate::core_ontology::data_sync::find_unique_entity_by_criteria_in_transaction(&conn,"test:Thing",&conflict_criteria,true,false).unwrap().as_deref(),Some("test:other"));
        let conflict_error=write_datasync_entities(&mut conn,source,"test:raw-final",&[conflict],true).unwrap_err();
        assert!(conflict_error.contains("resolve_unique conflicts with SyncRecord target"),"{conflict_error}");
        assert!(crate::owl::get_iri_property(&conn,"test:other-shell","rdf:type").unwrap().is_none());
        crate::owl::replace_all_property_iris(&mut conn,actual,"test:linksTo",&["foundation:Pending"],"test").unwrap();
        Individual::new("test:duplicate").assert(&mut conn,"test:Thing","duplicate","sync_alt","test").unwrap();
        Individual::new("test:duplicate").add_property(&mut conn,"foundation:hasStatus",vec![Object::Iri("foundation:Pending".into())],"test").unwrap();
        Individual::new("test:duplicate").add_property(&mut conn,"test:linksTo",vec![Object::Iri("foundation:Pending".into())],"test").unwrap();
        let mut ambiguous=mk("ambiguous-identity",None,serde_json::json!({"label":"unsafe", "test:linksTo":[{"@iri":"foundation:Pending"}]}));
        ambiguous.resolve_unique=Some(DataSyncUniqueResolution { criteria:vec![DataSyncUniqueCriterion { property_path:vec!["test:linksTo".into()], value:DataSyncUniqueValue::Object(Object::Iri("foundation:Pending".into())) }], legacy_property_iri:None, legacy_value:None, create_iri:"test:unused-shell".into(), create_class_iri:None, require_single_value:true, create_on_ambiguous:false, preserve_existing_on_reuse:true });
        let ambiguous_criteria = resolve_datasync_unique_criteria(&ambiguous.resolve_unique.as_ref().unwrap().criteria, &std::collections::HashMap::new()).unwrap();
        let duplicate_error=crate::core_ontology::data_sync::find_unique_entity_by_criteria_in_transaction(&conn,"test:Thing",&ambiguous_criteria,true,false).unwrap_err();
        assert!(duplicate_error.contains("found multiple"),"{duplicate_error}");
        let ambiguous_error=write_datasync_entities(&mut conn,source,"test:raw-final",&[ambiguous.clone()],true).unwrap_err();
        assert!(ambiguous_error.contains("found multiple"),"{ambiguous_error}");
        assert!(crate::owl::get_iri_property(&conn,"test:unused-shell","rdf:type").unwrap().is_none());
        assert_eq!(crate::core_ontology::data_sync::find_unique_entity_by_criteria_in_transaction(&conn,"test:Thing",&ambiguous_criteria,true,true).unwrap(),None);
        let mut create_on_ambiguous=ambiguous;
        create_on_ambiguous.resolve_unique.as_mut().unwrap().create_on_ambiguous=true;
        let created=write_datasync_entities(&mut conn,source,"test:raw-final",&[create_on_ambiguous],true).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&created).unwrap(),vec!["test:unused-shell"]);
        assert_eq!(crate::owl::get_iri_property(&conn,"test:unused-shell","rdf:type").unwrap().as_deref(),Some("test:Thing"));
        assert_eq!(crate::owl::get_literal_property(&conn,actual,"rdfs:label").unwrap().as_deref(),Some("new-value"));
    }

    #[test]
    fn multi_entity_result_links_all_entities_and_is_idempotent() {
        let (mut conn, source, raw) = setup();
        let results = vec![
            DataSyncEntityWrite {
                class_iri: "test:Thing".into(), external_id: "event-1:conversation".into(),
                properties: serde_json::json!({"label":"Conversation", "test:when":{"@value":"2026-01-02T03:04:05Z","@type":"xsd:dateTime"}}), target_iri: None, replace_properties: Vec::new(), require_compatible_existing_properties: Vec::new(), revision_guard: None,
                resolve_unique: None,
            },
            DataSyncEntityWrite {
                class_iri: "test:Thing".into(), external_id: "event-1:message".into(),
                properties: serde_json::json!({"label":"Message", "test:linksTo":[{"@entity":{"class_iri":"test:Thing","external_id":"event-1:conversation"}},{"@iri":"foundation:Pending"}]}), target_iri: None, replace_properties: Vec::new(), require_compatible_existing_properties: Vec::new(), revision_guard: None,
                resolve_unique: None,
            },
        ];
        let first: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, raw, &results, true).expect("materialize")).expect("result list");
        let second: Vec<String> = serde_json::from_str(&write_datasync_entities(&mut conn, source, raw, &results, true).expect("replay")).expect("result list");
        assert_eq!(first, second);
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).expect("raw");
        assert_eq!(detail.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
        let snapshot = crate::owl::current_snapshot_tx(&conn).expect("snapshot");
        let transformed = crate::owl::get_property_values_as_of(&conn, raw, "foundation:transformedInto", snapshot).expect("links");
        let mut transformed_iris = transformed.into_iter().filter_map(|value| value.iri).collect::<Vec<_>>();
        transformed_iris.sort();
        let mut expected_iris = first.clone();
        expected_iris.sort();
        assert_eq!(transformed_iris, expected_iris, "the raw records all results");
        let message_links = crate::owl::get_property_values_as_of(&conn, &first[1], "test:linksTo", snapshot).expect("message relation");
        assert!(message_links.iter().any(|value| value.iri.as_deref() == Some(first[0].as_str())));
        assert!(message_links.iter().any(|value| value.iri.as_deref() == Some("foundation:Pending")));
        for entity in first {
            assert_eq!(crate::owl::get_iri_property(&conn, &entity, "rdf:type").expect("type").as_deref(), Some("test:Thing"));
        }

        let revised = [DataSyncEntityWrite {
            class_iri: "test:Thing".into(),
            external_id: "event-1:conversation".into(),
            properties: serde_json::json!({
                "label": "Conversation revised",
                "test:when": {"@value":"2026-02-03T04:05:06Z","@type":"xsd:dateTime"}
            }),
            target_iri: Some(crate::core_ontology::data_sync::build_deterministic_iri(
                "foundation", "Thing", "event-1:conversation",
            )),
            resolve_unique: None,
            replace_properties: vec!["label".into(), "test:when".into()],
            require_compatible_existing_properties: Vec::new(), revision_guard: Some(("test:when".into(), "2026-02-03T04:05:06Z".into())),
        }];
        let updated_iris: Vec<String> = serde_json::from_str(
            &write_datasync_entities(&mut conn, source, raw, &revised, true).expect("revise result"),
        ).expect("updated result list");
        assert_eq!(updated_iris.len(), 1);
        let updated_snapshot = crate::owl::current_snapshot_tx(&conn).expect("updated snapshot");
        let values = crate::owl::get_property_values_as_of(
            &conn,
            &updated_iris[0],
            "test:when",
            updated_snapshot,
        )
        .expect("updated date values");
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].literal.as_deref(), Some("2026-02-03T04:05:06+00:00"));
        assert_eq!(
            crate::owl::get_literal_property(&conn, &updated_iris[0], "rdfs:label").expect("updated label").as_deref(),
            Some("Conversation revised")
        );
        let stale = [DataSyncEntityWrite {
            class_iri: "test:Thing".into(),
            external_id: "event-1:conversation".into(),
            properties: serde_json::json!({
                "label": "stale replay",
                "test:when": {"@value":"2026-01-03T04:05:06Z","@type":"xsd:dateTime"}
            }),
            target_iri: Some(updated_iris[0].clone()),
            resolve_unique: None,
            replace_properties: vec!["label".into(), "test:when".into()],
            require_compatible_existing_properties: Vec::new(), revision_guard: Some(("test:when".into(), "2026-01-03T04:05:06Z".into())),
        }];
        write_datasync_entities(&mut conn, source, raw, &stale, true).expect("ignore stale revision");
        assert_eq!(
            crate::owl::get_literal_property(&conn, &updated_iris[0], "rdfs:label").expect("label after stale replay").as_deref(),
            Some("Conversation revised")
        );
    }

    #[test]
    fn epoch_millis_datetime_literals_and_revision_guards_are_normalized() {
        let normalized = json_property_objects(
            &serde_json::json!({"@value": 1_700_000_000_123i64, "@type": "xsd:dateTime"}),
            &std::collections::HashMap::new(),
        ).expect("epoch datetime");
        assert!(matches!(&normalized[0], Object::Literal { value, datatype: Some(datatype), .. } if value == "2023-11-14T22:13:20.123+00:00" && datatype == "xsd:dateTime"));
        let parsed = parse_datasync_entity_write(&serde_json::json!({
            "class_iri":"test:Thing", "external_id":"edit", "properties":{},
            "replace_properties":["test:editedAt"],
            "only_if_newer":{"property":"test:editedAt","value":1_700_000_000_123i64}
        })).expect("epoch guard");
        assert_eq!(parsed.revision_guard.as_ref().map(|(_, value)| value.as_str()), Some("2023-11-14T22:13:20.123+00:00"));
        assert!(json_property_objects(
            &serde_json::json!({"@value": i64::MAX, "@type": "xsd:dateTime"}),
            &std::collections::HashMap::new(),
        ).is_err());
    }

    #[test]
    fn a_later_entity_failure_rolls_back_everything_and_keeps_raw_pending() {
        let (mut conn, source, raw) = setup();
        let results = vec![
            DataSyncEntityWrite { class_iri: "test:Thing".into(), external_id: "event-2:first".into(), properties: serde_json::json!({"label":"first"}), target_iri: None, resolve_unique: None, replace_properties: Vec::new(), require_compatible_existing_properties: Vec::new(), revision_guard: None },
            DataSyncEntityWrite { class_iri: "test:Thing".into(), external_id: "event-2:second".into(), properties: serde_json::json!({"test:linksTo":[{"@iri":"test:missing-target"}]}), target_iri: None, resolve_unique: None, replace_properties: Vec::new(), require_compatible_existing_properties: Vec::new(), revision_guard: None },
        ];
        assert!(write_datasync_entities(&mut conn, source, raw, &results, true).is_err());
        let first_iri = crate::core_ontology::data_sync::build_deterministic_iri("foundation", "Thing", "event-2:first");
        assert!(crate::owl::get_iri_property(&conn, &first_iri, "rdf:type").expect("type query").is_none());
        let detail = crate::core_ontology::data_sync::inspect_raw_record(&conn, raw).expect("raw");
        assert_eq!(detail.transform_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
    }
}

#[cfg(test)]
#[path = "data_sync_imap_pipeline_tests.rs"]
mod imap_pipeline_tests;

#[cfg(test)]
pub(crate) fn apply_history_fixture_item(conn: &mut Connection, args: &Value) -> ToolResult {
    // No AppHandle, connector or transport. Keep the same parser, transaction and identity checks.
    tool_result(parse_datasync_upsert_entities(args).and_then(|entities| {
        write_datasync_entities(
            conn,
            args["data_source_iri"].as_str().unwrap(),
            args["raw_record_iri"].as_str().unwrap(),
            &entities,
            args["complete_raw"].as_bool().unwrap_or(true),
        )
        .and_then(|result| serde_json::from_str(&result).map_err(|e| e.to_string()))
    }))
}
