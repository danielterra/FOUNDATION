use crate::ai::providers::ToolDefinition;
use crate::owl::{DbExecutor, Individual, Object};
use crate::process_automation::tool_loop::{
    run_tool_loop, CompletionToolConfig, PersistConfig, ProgressEventConfig, ToolLoopConfig,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager};

const AGENT_IRI: &str = "foundation:SoftwareAgent_1773313705318";
const QUIET_WINDOW_MS: i64 = 3_000;
// Source arrivals already use a three-second quiet window. Match that cadence
// instead of rescanning the entire local ingestion queue every second.
const SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);
const INGESTION_HISTORY_TOKEN_BUDGET: usize = 4_000;
const INGESTION_OUTPUT_TOKEN_RESERVE: usize = 4_096;
// Keep ontology ingestion strictly serial so every iteration can choose the
// conversation with the newest pending content across all channels.
const MAX_CONCURRENT_SESSIONS: usize = 1;
const RETRY_BACKOFF_BASE_SECS: u64 = 2;
const RETRY_BACKOFF_MAX_SECS: u64 = 300;
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Batch {
    session_iri: String,
    source_conversation_iri: Option<String>,
    conversation_label: Option<String>,
    conversation_iri: String,
    batch_iri: String,
    upper_bound: i64,
    item_iris: Vec<String>,
    item_sequences: Vec<i64>,
    attachment_iris: Vec<String>,
    prompt: String,
}

#[derive(serde::Deserialize)]
struct BatchReview {
    reviewed_sequences: Vec<i64>,
    items_with_facts: Vec<i64>,
    items_without_facts: Vec<i64>,
    no_fact_reasons: Vec<NoFactReason>,
    attachments_inspected: Vec<String>,
    attachments_unavailable: Vec<String>,
}

#[derive(serde::Deserialize)]
struct NoFactReason {
    sequence: i64,
    reason: String,
}

enum RetryDisposition {
    RetryAt { attempt: u32, at: String },
    Terminal { attempt: u32 },
}

pub fn start(app: AppHandle) {
    if WORKER_STARTED.swap(true, Ordering::AcqRel) {
        crate::commands::log_backend("warn", "[ingestion] duplicate worker start ignored");
        return;
    }
    tauri::async_runtime::spawn(async move {
        loop {
            let task = tauri::async_runtime::spawn(run(app.clone()));
            match task.await {
                Ok(()) => crate::commands::log_backend(
                    "error",
                    "[ingestion] worker loop exited unexpectedly; restarting supervisor",
                ),
                Err(error) => crate::commands::log_backend(
                    "error",
                    &format!(
                        "[ingestion] worker loop terminated unexpectedly: {error}; restarting"
                    ),
                ),
            }
            tokio::time::sleep(SCAN_INTERVAL).await;
        }
    });
}

async fn run(app: AppHandle) {
    let executor = app.state::<DbExecutor>().inner().clone();
    match recover_processing_sessions(&executor).await {
        Ok(recovered_sessions) => {
            for session_iri in recovered_sessions {
                emit_session_progress(
                    &app,
                    &session_iri,
                    "recovered",
                    "retrying",
                    "Interrupted processing was recovered; the frozen batch will resume",
                    None,
                    None,
                    None,
                );
            }
        }
        Err(error) => {
            crate::commands::log_backend("error", &format!("[ingestion] recovery failed: {error}"));
        }
    }
    let running = Arc::new(Mutex::new(HashSet::<String>::new()));
    let session_finished = Arc::new(tokio::sync::Notify::new());
    let permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SESSIONS));

    loop {
        let sessions = match pending_sessions(&executor).await {
            Ok(sessions) => sessions,
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[ingestion] queue scan failed: {error}"),
                );
                tokio::time::sleep(SCAN_INTERVAL).await;
                continue;
            }
        };
        for session_iri in sessions {
            let should_start = running
                .lock()
                .map(|mut set| set.insert(session_iri.clone()))
                .unwrap_or(false);
            if !should_start {
                continue;
            }
            let permit = match permits.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    if let Ok(mut set) = running.lock() {
                        set.remove(&session_iri);
                    }
                    break;
                }
            };
            let executor = executor.clone();
            let app = app.clone();
            let running = running.clone();
            let session_finished = session_finished.clone();
            tauri::async_runtime::spawn(async move {
                let _permit = permit;
                let session_task = session_iri.clone();
                let session_executor = executor.clone();
                let session_app = app.clone();
                let task = tauri::async_runtime::spawn(async move {
                    process_session(&app, &session_executor, &session_task).await
                });
                match task.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        match mark_session_failed(&executor, &session_iri, &error).await {
                            Ok(retry) => {
                                crate::commands::log_backend(
                                    "error",
                                    &format!("[ingestion] session {session_iri} failed: {error}"),
                                );
                                let (stage, detail, status, attempt) = match retry {
                                    RetryDisposition::RetryAt { attempt, at } => (
                                        "retry_scheduled",
                                        format!("Retrying after an explicit processing failure at {at}"),
                                        "retrying",
                                        Some(attempt),
                                    ),
                                    RetryDisposition::Terminal { attempt } => (
                                        "failed",
                                        "Processing stopped after a terminal configuration failure".to_string(),
                                        "failed",
                                        Some(attempt),
                                    ),
                                };
                                emit_session_progress(
                                    &session_app,
                                    &session_iri,
                                    stage,
                                    status,
                                    &detail,
                                    None,
                                    attempt,
                                    Some(&error),
                                );
                            }
                            Err(persist_error) => crate::commands::log_backend(
                                "error",
                                &format!("[ingestion] failed to persist error for {session_iri}: {persist_error}"),
                            ),
                        }
                    }
                    Err(tauri::Error::JoinError(error)) if error.is_cancelled() => {
                        if let Err(persist_error) =
                            mark_session_cancelled(&executor, &session_iri).await
                        {
                            crate::commands::log_backend(
                                "error",
                                &format!("[ingestion] failed to persist cancellation for {session_iri}: {persist_error}"),
                            );
                        } else {
                            emit_session_progress(
                                &session_app,
                                &session_iri,
                                "cancelled",
                                "cancelled",
                                "Ingestion worker cancellation was confirmed",
                                None,
                                None,
                                None,
                            );
                        }
                    }
                    Err(error) => {
                        let detail = format!("Ingestion worker task ended unexpectedly: {error}");
                        match mark_session_failed(&executor, &session_iri, &detail).await {
                            Ok(retry) => {
                                let (stage, message, status, attempt) = match retry {
                                    RetryDisposition::RetryAt { attempt, at } => (
                                        "retry_scheduled",
                                        format!("Retrying after an explicit worker failure at {at}"),
                                        "retrying",
                                        Some(attempt),
                                    ),
                                    RetryDisposition::Terminal { attempt } => (
                                        "failed",
                                        "Processing stopped after a terminal failure".to_string(),
                                        "failed",
                                        Some(attempt),
                                    ),
                                };
                                emit_session_progress(
                                    &session_app,
                                    &session_iri,
                                    stage,
                                    status,
                                    &message,
                                    None,
                                    attempt,
                                    Some(&detail),
                                );
                            }
                            Err(persist_error) => crate::commands::log_backend(
                                "error",
                                &format!("[ingestion] failed to persist task failure for {session_iri}: {persist_error}"),
                            ),
                        }
                    }
                }
                if let Ok(mut set) = running.lock() {
                    set.remove(&session_iri);
                }
                session_finished.notify_one();
            });
        }
        let session_is_running = running.lock().map(|set| !set.is_empty()).unwrap_or(false);
        if session_is_running {
            // A session drains all of its frozen conversation batches before the
            // scheduler chooses another conversation. Do not repeatedly scan the
            // entire ontology while that single background job is still running.
            session_finished.notified().await;
        } else {
            tokio::time::sleep(SCAN_INTERVAL).await;
        }
    }
}

async fn recover_processing_sessions(executor: &DbExecutor) -> Result<Vec<String>, String> {
    executor
        .write(|conn| {
            let mut recovered_sessions = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionSession",
                &[("foundation:ingestionSessionStatus", "Processing")],
            )
            .map_err(|error| error.to_string())?;
            let updated_at = date_time_literal(chrono::Utc::now());
            for iri in &recovered_sessions {
                Individual::new(iri)
                    .add_property(
                        conn,
                        "foundation:ingestionSessionStatus",
                        vec![literal("Pending")],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(iri)
                    .add_property(
                        conn,
                        "foundation:ingestionProgressStage",
                        vec![literal("recovered")],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(iri)
                    .add_property(
                        conn,
                        "foundation:ingestionProgressDetail",
                        vec![literal(
                            "Interrupted processing was recovered; the frozen batch will resume",
                        )],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(iri)
                    .add_property(
                        conn,
                        "foundation:ingestionProgressUpdatedAt",
                        vec![updated_at.clone()],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Pending".into())],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
            }
            let items = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionItem",
                &[("foundation:ingestionItemStatus", "Processing")],
            )
            .map_err(|error| error.to_string())?;
            for iri in items {
                Individual::new(&iri)
                    .add_property(
                        conn,
                        "foundation:ingestionItemStatus",
                        vec![literal("Pending")],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Pending".into())],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
            }
            let batches = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionBatch",
                &[("foundation:ingestionBatchStatus", "Processing")],
            )
            .map_err(|error| error.to_string())?;
            for iri in batches {
                Individual::new(&iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchStatus",
                        vec![literal("RetryPending")],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Pending".into())],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
            }

            // A bearer token can expire before its stored OAuth expiry is refreshed.
            // Recover those terminal batches once; a repeated failure increments the
            // existing retry count beyond this gate and remains visible as a failure.
            let failed_batches = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionBatch",
                &[("foundation:ingestionBatchStatus", "Failed")],
            )
            .map_err(|error| error.to_string())?;
            let now = chrono::Utc::now();
            let now_literal = date_time_literal(now.clone());
            for batch_iri in failed_batches {
                let Some(batch) = get_ingestion_individual(conn, &batch_iri)? else {
                    continue;
                };
                let failure = value_literal(&batch, "foundation:ingestionFailure")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let retry_count = value_literal(&batch, "foundation:ingestionRetryCount")
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or_default();
                if !is_expired_bearer_token_error(&failure) || retry_count > 3 {
                    continue;
                }
                let Some(session_iri) = value_iri(&batch, "foundation:ingestionBatchSession")
                else {
                    continue;
                };
                let batch_items = Individual::find_by_class_and_properties(
                    conn,
                    "foundation:IngestionItem",
                    &[
                        ("foundation:ingestionBatch", &batch_iri),
                        ("foundation:ingestionItemStatus", "Failed"),
                    ],
                )
                .map_err(|error| error.to_string())?;
                if batch_items.is_empty() {
                    continue;
                }

                for item_iri in batch_items {
                    Individual::new(&item_iri)
                        .add_property(
                            conn,
                            "foundation:ingestionItemStatus",
                            vec![literal("Pending")],
                            "ingestion_recovery",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new(&item_iri)
                        .add_property(
                            conn,
                            "foundation:hasStatus",
                            vec![Object::Iri("foundation:Pending".into())],
                            "ingestion_recovery",
                        )
                        .map_err(|error| error.to_string())?;
                }
                for (predicate, value) in [
                    ("foundation:ingestionBatchStatus", "RetryPending"),
                    ("foundation:ingestionBatchProgressStage", "retry_scheduled"),
                    (
                        "foundation:ingestionBatchProgressDetail",
                        "Authorization expired on a previous attempt; retrying the frozen batch",
                    ),
                ] {
                    Individual::new(&batch_iri)
                        .add_property(conn, predicate, vec![literal(value)], "ingestion_recovery")
                        .map_err(|error| error.to_string())?;
                }
                Individual::new(&batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressUpdatedAt",
                        vec![now_literal.clone()],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch_iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Pending".into())],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                for (predicate, value) in [
                    ("foundation:ingestionSessionStatus", "RetryPending"),
                    ("foundation:ingestionProgressStage", "retry_scheduled"),
                    (
                        "foundation:ingestionProgressDetail",
                        "Retomando um lote interrompido pela expiração da autorização",
                    ),
                ] {
                    Individual::new(&session_iri)
                        .add_property(conn, predicate, vec![literal(value)], "ingestion_recovery")
                        .map_err(|error| error.to_string())?;
                }
                Individual::new(&session_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionNextRetryAt",
                        vec![now_literal.clone()],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&session_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionProgressUpdatedAt",
                        vec![now_literal.clone()],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&session_iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Pending".into())],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
                recovered_sessions.push(session_iri);
            }
            recovered_sessions.sort();
            recovered_sessions.dedup();
            Ok(serde_json::to_string(&recovered_sessions).map_err(|error| error.to_string())?)
        })
        .await
        .and_then(|sessions| serde_json::from_str(&sessions).map_err(|error| error.to_string()))
}

async fn pending_sessions(executor: &DbExecutor) -> Result<Vec<String>, String> {
    let started_at = std::time::Instant::now();
    let ready = executor
        .read(|conn| {
            let now = chrono::Utc::now();
            let mut ready_sessions = HashSet::new();
            for status in ["Pending", "RetryPending"] {
                let sessions = Individual::find_by_class_and_properties(
                    conn,
                    "foundation:IngestionSession",
                    &[("foundation:ingestionSessionStatus", status)],
                )
                .map_err(|error| error.to_string())?;
                for iri in sessions {
                    if status == "Pending" {
                        ready_sessions.insert(iri);
                        continue;
                    }
                    let Some(session) =
                        Individual::get(conn, &iri).map_err(|error| error.to_string())?
                    else {
                        continue;
                    };
                    let retry_at = value_literal(&session, "foundation:ingestionNextRetryAt")
                        .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok());
                    if retry_at.is_some_and(|at| at <= now) || retry_at.is_none() {
                        ready_sessions.insert(iri);
                    }
                }
            }
            // The scheduler is global across channels: prioritize conversations
            // by their newest pending item, then process one conversation batch. Read all
            // item metadata in bounded chunks instead of rescanning the same large class once
            // per session on every scheduler pass.
            let mut items = HashSet::new();
            for status in ["Pending", "Processing", "RetryPending", "Failed"] {
                items.extend(
                    Individual::find_by_class_and_properties(
                        conn,
                        "foundation:IngestionItem",
                        &[("foundation:ingestionItemStatus", status)],
                    )
                    .map_err(|error| error.to_string())?,
                );
            }
            let items = items.into_iter().collect::<Vec<_>>();
            let mut metadata_by_item: std::collections::HashMap<
                String,
                (Option<String>, Option<i64>, Option<i64>),
            > = std::collections::HashMap::with_capacity(items.len());
            for item_chunk in items.chunks(500) {
                let item_facts = crate::owl::get_predicates_for_subjects(
                    conn,
                    item_chunk,
                    &[
                        "foundation:ingestionSession",
                        "foundation:ingestionReceivedAt",
                        "foundation:ingestionSequence",
                    ],
                )
                .map_err(|error| error.to_string())?;
                for (item_iri, predicate, value) in item_facts {
                    let metadata = metadata_by_item
                        .entry(item_iri)
                        .or_insert((None, None, None));
                    match predicate.as_str() {
                        "foundation:ingestionSession" => {
                            if let Object::Iri(session_iri) = value {
                                metadata.0 = Some(session_iri);
                            }
                        }
                        "foundation:ingestionReceivedAt" => {
                            let value = match value {
                                Object::Literal { value, .. } | Object::DateTime(value) => value,
                                _ => continue,
                            };
                            metadata.1 = chrono::DateTime::parse_from_rfc3339(&value)
                                .ok()
                                .map(|time| time.timestamp_millis());
                        }
                        "foundation:ingestionSequence" => {
                            metadata.2 = match value {
                                Object::Literal { value, .. } => value.parse::<i64>().ok(),
                                Object::Integer(value) => Some(value),
                                _ => None,
                            };
                        }
                        _ => {}
                    }
                }
            }

            let mut newest_by_session = std::collections::HashMap::new();
            for (_, (session, received_at, sequence)) in metadata_by_item {
                let Some(session) = session.filter(|session| ready_sessions.contains(session))
                else {
                    continue;
                };
                let candidate = (
                    received_at.unwrap_or_default(),
                    sequence.unwrap_or_default(),
                );
                let newest = newest_by_session.entry(session).or_insert(candidate);
                if candidate > *newest {
                    *newest = candidate;
                }
            }
            let mut prioritized = newest_by_session
                .into_iter()
                .filter(|(_, (received_at, _))| {
                    quiet_window_elapsed(*received_at, now.timestamp_millis())
                })
                .map(|(session_iri, (received_at, sequence))| (received_at, sequence, session_iri))
                .collect::<Vec<_>>();
            prioritized.sort_by(|left, right| {
                right
                    .0
                    .cmp(&left.0)
                    .then_with(|| right.1.cmp(&left.1))
                    .then_with(|| left.2.cmp(&right.2))
            });
            let ready = prioritized
                .into_iter()
                .map(|(_, _, session_iri)| session_iri)
                .collect::<Vec<_>>();
            Ok(ready)
        })
        .await?;
    let elapsed = started_at.elapsed();
    if elapsed >= std::time::Duration::from_secs(5) {
        crate::commands::log_backend(
            "warn",
            &format!(
                "[ingestion] scheduler scan took {}ms and selected {} conversations",
                elapsed.as_millis(),
                ready.len()
            ),
        );
    }
    Ok(ready)
}

async fn process_session(
    app: &AppHandle,
    executor: &DbExecutor,
    session_iri: &str,
) -> Result<(), String> {
    // Once the globally newest conversation is selected, drain its frozen batches
    // before selecting another conversation. This preserves conversation context
    // and avoids interleaving unrelated threads between chunks of the same backlog.
    loop {
        let config =
            crate::process_automation::agent_runner::resolve_agent_config_without_request_deadline(
                executor, AGENT_IRI,
            )
            .await?;
        let source_token_budget = ingestion_batch_source_token_budget(&config);
        let Some(batch) = freeze_ready_batch(executor, session_iri, source_token_budget).await?
        else {
            return Ok(());
        };
        process_frozen_batch(Some(app), executor, batch, config).await?;
    }
}

#[cfg(test)]
async fn process_session_with_config(
    app: Option<&AppHandle>,
    executor: &DbExecutor,
    session_iri: &str,
    config: crate::process_automation::agent_runner::AgentConfig,
) -> Result<(), String> {
    let source_token_budget = ingestion_batch_source_token_budget(&config);
    let Some(batch) = freeze_ready_batch(executor, session_iri, source_token_budget).await? else {
        return Ok(());
    };
    process_frozen_batch(app, executor, batch, config).await
}

async fn process_frozen_batch(
    app: Option<&AppHandle>,
    executor: &DbExecutor,
    batch: Batch,
    config: crate::process_automation::agent_runner::AgentConfig,
) -> Result<(), String> {
    if let Some(app) = app {
        emit_session_progress(
            app,
            &batch.session_iri,
            "processing",
            "running",
            "The frozen content batch is being processed",
            Some(&batch.batch_iri),
            None,
            None,
        );
    }
    let conv_iri =
        ensure_agent_conversation(executor, &batch.session_iri, &batch.conversation_iri).await?;
    crate::commands::chat_storage::create_user_message(executor, &conv_iri, &batch.prompt).await?;
    let (history, _) = crate::commands::chat_storage::load_conversation_history(
        executor,
        &conv_iri,
        INGESTION_HISTORY_TOKEN_BUDGET,
    )
    .await?;
    let messages = history
        .iter()
        .map(crate::commands::chat::message_to_api_format)
        .map(|mut message| {
            message.content = crate::process_automation::tool_loop::compact_multimodal_tool_results(
                &message.content,
            );
            message
        })
        .collect();
    let mut output = run_tool_loop(
        executor,
        app,
        &config.provider,
        messages,
        ingestion_tool_loop_config(&batch, &conv_iri, &config),
    )
    .await?;
    if output.completion.is_none() {
        crate::commands::log_backend(
            "warn",
            &format!(
                "[ingestion] model ended without ingestion_complete for {}; continuing the same conversation once",
                batch.batch_iri
            ),
        );
        let continuation = "This ingestion batch is still unconfirmed. Your previous assistant turn ended without calling `ingestion_complete`. Continue from the existing conversation and tool results; do not restart the analysis or repeat successful ontology writes. Finish any remaining inspection and ontology actions, then call `ingestion_complete` with the required complete review object.";
        crate::commands::chat_storage::create_user_message(executor, &conv_iri, continuation)
            .await?;
        let mut continuation_messages = output.messages;
        continuation_messages.push(crate::ai::ChatMessage {
            role: "user".into(),
            content: crate::ai::providers::MessageContent::ContentBlocks(vec![
                crate::ai::providers::ContentBlock::Text {
                    text: continuation.into(),
                },
            ]),
        });
        output = run_tool_loop(
            executor,
            app,
            &config.provider,
            continuation_messages,
            ingestion_tool_loop_config(&batch, &conv_iri, &config),
        )
        .await?;
        if output.completion.is_none() {
            return Err(format!(
                "Ontologist ended without ingestion_complete after a continuation; cursor remains unchanged. Last response: {}",
                output.last_text
            ));
        }
    }
    let completion = output.completion.as_ref().expect("checked above");
    validate_batch_review(
        &completion.output_value,
        &batch.item_sequences,
        &batch.attachment_iris,
    )?;
    complete_batch(executor, &batch).await?;
    if let Some(app) = app {
        emit_session_progress(
            app,
            &batch.session_iri,
            "cursor_confirmed",
            "completed",
            &format!("Confirmed through item {}", batch.upper_bound),
            Some(&batch.batch_iri),
            None,
            None,
        );
    }
    Ok(())
}

fn ingestion_tool_loop_config(
    batch: &Batch,
    conv_iri: &str,
    config: &crate::process_automation::agent_runner::AgentConfig,
) -> ToolLoopConfig {
    // Ingestion needs ontology modeling and file inspection, not the entire
    // application tool catalog. Keeping the request surface focused avoids
    // exhausting smaller model context windows before source content is read.
    let mut tools = ingestion_tool_definitions();
    tools.push(completion_tool());
    for tool in tools.iter_mut() {
        crate::commands::chat::loop_tools::inject_reason_into_schema(&mut tool.input_schema);
    }

    ToolLoopConfig {
        system: Some(config.system_prompt.clone()),
        tools,
        max_iterations: 100,
        temperature: None,
        completion_tool: Some(CompletionToolConfig {
            tool_name: "ingestion_complete".into(),
            output_class: None,
        }),
        progress_event: Some(ProgressEventConfig {
            event_name: "ingestion-progress".into(),
            session_iri: batch.session_iri.clone(),
            batch_iri: batch.batch_iri.clone(),
            source_conversation_iri: batch.source_conversation_iri.clone(),
            conversation_label: batch.conversation_label.clone(),
        }),
        idempotency_scope: Some(batch.batch_iri.clone()),
        context_window: config.max_input_tokens.min(u32::MAX as usize) as u32,
        persist_to: Some(PersistConfig {
            conv_iri: conv_iri.to_string(),
            model_identifier: config.model_identifier.clone(),
        }),
        ..ToolLoopConfig::default()
    }
}

/// Reserve the model context for the already-loaded conversation, system prompt,
/// tool schemas and completion output. The remainder is available to source facts.
fn ingestion_batch_source_token_budget(
    config: &crate::process_automation::agent_runner::AgentConfig,
) -> usize {
    let mut tools = ingestion_tool_definitions();
    tools.push(completion_tool());
    let tool_tokens = tools
        .iter_mut()
        .map(|tool| {
            crate::commands::chat::loop_tools::inject_reason_into_schema(&mut tool.input_schema);
            serde_json::to_string(tool)
                .map(|json| crate::commands::chat_storage::tokenize_text(&json))
                .unwrap_or(0)
        })
        .sum::<usize>();
    let reserved = crate::commands::chat_storage::tokenize_text(&config.system_prompt)
        .saturating_add(tool_tokens)
        .saturating_add(INGESTION_HISTORY_TOKEN_BUDGET)
        .saturating_add(INGESTION_OUTPUT_TOKEN_RESERVE);
    config.max_input_tokens.saturating_sub(reserved)
}

fn ingestion_tool_definitions() -> Vec<ToolDefinition> {
    const ALLOWED: &[&str] = &[
        "search",
        "describe_class",
        "describe_individual",
        "describe_property",
        "class_graph",
        "define_class",
        "define_property",
        "assert_individual",
        "add_property_values",
        "replace_property_values",
        "remove_property_values",
        "clear_property",
        "attach_file_to_individual",
        "read_binary_file",
        "read_pdf_page",
        "read_property_page",
        "read_text_lines",
        "head_text_file",
        "unzip_file",
        "get_automation",
        "run_automation",
    ];

    crate::ai::functions::get_tool_definitions()
        .into_iter()
        .filter(|tool| ALLOWED.contains(&tool.name.as_str()))
        .collect()
}

async fn freeze_ready_batch(
    executor: &DbExecutor,
    session_iri: &str,
    source_token_budget: usize,
) -> Result<Option<Batch>, String> {
    let session = session_iri.to_string();
    let frozen = executor.write(move |conn| {
        let session_obj = get_ingestion_individual(conn, &session)?
            .ok_or_else(|| format!("Ingestion session {session} not found"))?;
        let cursor = value_literal(&session_obj, "foundation:ingestionCursor")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        let conversation_key = value_literal(&session_obj, "foundation:ingestionConversationKey")
            .unwrap_or_default();
        let conversation_iri = stable_iri("AIConversation", &session);
        let items = Individual::find_by_class_and_properties(
            conn,
            "foundation:IngestionItem",
            &[("foundation:ingestionSession", &session)],
        )
        .map_err(|error| error.to_string())?;
        let mut session_items = Vec::new();
        for iri in items {
            let Some(item) = get_ingestion_individual(conn, &iri)? else {
                continue;
            };
            let sequence = value_literal(&item, "foundation:ingestionSequence")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0);
            if value_literal(&item, "foundation:ingestionItemStatus").as_deref()
                != Some("Completed")
            {
                session_items.push((sequence, iri, item));
            }
        }
        session_items.sort_by_key(|item| item.0);

        // Frozen batches are immutable across retries. Newer arrivals remain
        // queued for the next pass after that conversation batch succeeds.
        let mut active_batch = None;
        for (_, _, item) in &session_items {
            let Some(batch_iri) = value_iri(item, "foundation:ingestionBatch") else {
                continue;
            };
            let Some(batch) = get_ingestion_individual(conn, &batch_iri)? else {
                continue;
            };
            let batch_status = value_literal(&batch, "foundation:ingestionBatchStatus")
                .unwrap_or_default();
            if matches!(
                batch_status.as_str(),
                "Processing" | "RetryPending" | "Failed" | "Pending"
            ) {
                active_batch = Some((batch_iri, batch));
                break;
            }
        }

        let (mut batch_iri, mut upper_bound, mut batch_items) = if let Some((batch_iri, batch)) = active_batch {
            let upper_bound = value_literal(&batch, "foundation:ingestionBatchUpperBound")
                .and_then(|value| value.parse::<i64>().ok())
                .ok_or_else(|| format!("Retry batch {batch_iri} has no frozen upper bound"))?;
            let items = session_items
                .into_iter()
                .filter(|(sequence, iri, item)| {
                    *sequence <= upper_bound
                        && value_iri(item, "foundation:ingestionBatch").as_deref()
                            == Some(batch_iri.as_str())
                        && value_literal(item, "foundation:ingestionItemStatus").as_deref()
                            != Some("Completed")
                        && !iri.is_empty()
                })
                .collect::<Vec<_>>();
            if items.is_empty() {
                return Err(format!("Retry batch {batch_iri} has no recoverable items"));
            }
            (batch_iri, upper_bound, items)
        } else {
            let candidates = session_items
                .into_iter()
                .filter(|(_, _, item)| {
                    value_literal(item, "foundation:ingestionItemStatus").as_deref()
                        != Some("Completed")
                })
                .collect::<Vec<_>>();
            let Some((_, _, newest)) = candidates.iter().max_by_key(|(sequence, _, item)| {
                (received_at_ms(item).unwrap_or_default(), *sequence)
            }) else {
                return Ok("null".to_string());
            };
            if !received_at_ms(newest).is_some_and(|time| {
                quiet_window_elapsed(time, chrono::Utc::now().timestamp_millis())
            }) {
                return Ok("null".to_string());
            }
            let Some((upper_bound, _, _)) = candidates.last() else {
                return Ok("null".to_string());
            };
            let upper_bound = *upper_bound;
            let batch_iri = stable_iri("IngestionBatch", &format!("{session}:{upper_bound}"));
            (batch_iri, upper_bound, candidates)
        };

        let chunk_ranges = batch_chunk_ranges_for_items(
            conn,
            &batch_items,
            source_token_budget,
            &conversation_key,
            cursor,
        )?;
        if chunk_ranges.len() > 1 {
            let prior_batch_exists = get_ingestion_individual(conn, &batch_iri)?.is_some();
            if prior_batch_exists {
                Individual::new(&batch_iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Blocked".into())],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchStatus",
                        vec![literal("Superseded")],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressStage",
                        vec![literal("split")],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressDetail",
                        vec![literal("Original batch exceeded the model context; items were divided into sequential conversation-preserving batches")],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
            }

            let mut remaining_items = std::mem::take(&mut batch_items);
            let mut child_batches = Vec::with_capacity(chunk_ranges.len());
            for range in chunk_ranges {
                let chunk = remaining_items.drain(..range.len()).collect::<Vec<_>>();
                let first_sequence = chunk.first().map(|item| item.0).unwrap_or_default();
                let chunk_upper_bound = chunk.last().map(|item| item.0).unwrap_or(first_sequence);
                let child_iri = stable_iri(
                    "IngestionBatch",
                    &format!("{session}:chunk:{first_sequence}:{chunk_upper_bound}"),
                );
                if get_ingestion_individual(conn, &child_iri)?.is_none() {
                    Individual::new(&child_iri)
                        .assert(
                            conn,
                            "foundation:IngestionBatch",
                            &format!("Ingestion batch {first_sequence}–{chunk_upper_bound}"),
                            "smart_toy",
                            "ingestion_batch_split",
                        )
                        .map_err(|error| error.to_string())?;
                }
                Individual::new(&child_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchSession",
                        vec![Object::Iri(session.clone())],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&child_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchUpperBound",
                        vec![Object::Integer(chunk_upper_bound)],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&child_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionRetryCount",
                        vec![Object::Integer(0)],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&child_iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Pending".into())],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&child_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchStatus",
                        vec![literal("Pending")],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&child_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressStage",
                        vec![literal("queued")],
                        "ingestion_batch_split",
                    )
                    .map_err(|error| error.to_string())?;
                for (_, item_iri, _) in &chunk {
                    Individual::new(item_iri)
                        .add_property(
                            conn,
                            "foundation:ingestionBatch",
                            vec![Object::Iri(child_iri.clone())],
                            "ingestion_batch_split",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new(item_iri)
                        .add_property(
                            conn,
                            "foundation:ingestionItemStatus",
                            vec![literal("Pending")],
                            "ingestion_batch_split",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new(item_iri)
                        .add_property(
                            conn,
                            "foundation:hasStatus",
                            vec![Object::Iri("foundation:Pending".into())],
                            "ingestion_batch_split",
                        )
                        .map_err(|error| error.to_string())?;
                }
                child_batches.push((child_iri, chunk_upper_bound, chunk));
            }
            let first = child_batches.remove(0);
            batch_iri = first.0;
            upper_bound = first.1;
            batch_items = first.2;
        }

        let batch_is_new = get_ingestion_individual(conn, &batch_iri)?.is_none();
        if batch_is_new {
            let batch = Individual::new(&batch_iri);
            batch
                .assert(
                    conn,
                    "foundation:IngestionBatch",
                    &format!("Ingestion batch through {upper_bound}"),
                    "smart_toy",
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            batch
                .add_property(
                    conn,
                    "foundation:ingestionBatchSession",
                    vec![Object::Iri(session.clone())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            batch
                .add_property(
                    conn,
                    "foundation:ingestionBatchUpperBound",
                    vec![Object::Integer(upper_bound)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            batch
                .add_property(
                    conn,
                    "foundation:ingestionRetryCount",
                    vec![Object::Integer(0)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
        }
        Individual::new(&batch_iri)
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri("foundation:InProgress".into())],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&batch_iri)
            .add_property(
                conn,
                "foundation:ingestionBatchStatus",
                vec![literal("Processing")],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&batch_iri)
            .add_property(
                conn,
                "foundation:ingestionBatchProgressStage",
                vec![literal("processing")],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;

        let mut content = Vec::new();
        let mut item_iris = Vec::new();
        let mut item_sequences = Vec::new();
        let mut attachment_iris = Vec::new();
        for (sequence, item_iri, item) in batch_items {
            Individual::new(&item_iri)
                .add_property(
                    conn,
                    "foundation:ingestionBatch",
                    vec![Object::Iri(batch_iri.clone())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&item_iri)
                .add_property(
                    conn,
                    "foundation:ingestionItemStatus",
                    vec![literal("Processing")],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            let source_iri = value_iri(&item, "foundation:ingestionSourceEntity").unwrap_or_default();
            let source = get_ingestion_individual(conn, &source_iri)?;
            let facts = source
                .as_ref()
                .map(render_entity_facts)
                .unwrap_or_else(|| format!("Source entity unavailable: {source_iri}"));
            if let Some(source) = source.as_ref() {
                for (property, value) in &source.properties {
                    if property.to_ascii_lowercase().contains("attachment") {
                        if let Object::Iri(attachment_iri) = value {
                            attachment_iris.push(attachment_iri.clone());
                        }
                    }
                }
            }
            content.push(format!(
                "### New content item {sequence}\nSource entity: {source_iri}\n{facts}"
            ));
            item_iris.push(item_iri);
            item_sequences.push(sequence);
        }
        let item_count = item_sequences.len();
        let first_sequence = item_sequences.first().copied().unwrap_or(upper_bound);
        attachment_iris.sort();
        attachment_iris.dedup();
        let expected_sequences = serde_json::to_string(&item_sequences)
            .map_err(|error| error.to_string())?;
        let expected_attachments = serde_json::to_string(&attachment_iris)
            .map_err(|error| error.to_string())?;
        let prompt = build_ingestion_prompt(
            &conversation_key,
            cursor,
            item_count,
            first_sequence,
            upper_bound,
            &expected_sequences,
            &expected_attachments,
            &content.join("\n\n"),
        );
        let now = date_time_literal(chrono::Utc::now());
        Individual::new(&session)
            .add_property(
                conn,
                "foundation:ingestionSessionStatus",
                vec![literal("Processing")],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&session)
            .add_property(
                conn,
                "foundation:ingestionProgressStage",
                vec![literal("processing")],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&session)
            .add_property(
                conn,
                "foundation:ingestionProgressDetail",
                vec![literal(&format!(
                    "Processing conversation items {first_sequence}–{upper_bound}"
                ))],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&session)
            .add_property(
                conn,
                "foundation:ingestionProgressUpdatedAt",
                vec![now.clone()],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        Individual::new(&session)
            .add_property(
                conn,
                "foundation:hasStatus",
                vec![Object::Iri("foundation:InProgress".into())],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        let (source_conversation_iri, conversation_label) =
            crate::core_ontology::ingestion::source_conversation_context(conn, &session)?;
        serde_json::to_string(&Some(Batch {
            source_conversation_iri,
            conversation_label,
            session_iri: session,
            conversation_iri,
            batch_iri,
            upper_bound,
            item_iris,
            item_sequences,
            attachment_iris,
            prompt,
        }))
        .map_err(|error| error.to_string())
    }).await?;
    serde_json::from_str(&frozen).map_err(|error| error.to_string())
}

fn build_ingestion_prompt(
    conversation_key: &str,
    cursor: i64,
    item_count: usize,
    first_sequence: i64,
    upper_bound: i64,
    expected_sequences: &str,
    expected_attachments: &str,
    content: &str,
) -> String {
    format!(
            "Ingest new content for source conversation `{conversation_key}`.\n\nThe confirmed contiguous sequence cursor is {cursor}. This frozen batch contains {item_count} pending items, covering sequence {first_sequence} through {upper_bound}. The exact sequences that must be reviewed are {expected_sequences}. Review every listed item independently while preserving context across the conversation; do not stop after the first or newest item. This completion confirms the whole batch, not one message.\n\nRecord all information worth retaining, whether long-lived or time-bound: people, preferences, plans, commitments, decisions, events, dates, entities, and each distinct record in structured lists, including newsletters, alerts, forecasts, and other dated reports. A fact does not become irrelevant only because it expires; preserve its date/validity period, place, units, attribution, and source context so it is not mistaken for current information. Preserve opinions as opinions attributed to their author; do not turn them into objective facts or infer missing details. Casual reactions, greetings, and jokes may remain only as source messages when they add no useful information. The source message is provenance and raw content, not a substitute for structuring the information it contains.\n\nBefore writing, build an internal inventory of the atomic facts and distinct records stated in each item and attachment. For every explicit number or amount, preserve its meaning and unit (including currency, percentage, quantity, duration, or range), the relevant date/period/validity, and who or what it is attributed to. Keep the source wording when a unit, date, or attribution is absent; never guess or normalize by inventing missing information. For each distinct entry in a list or bulletin, create or reuse a separate ontology individual when it represents a distinct real-world record, and capture every explicitly available useful field instead of only its title. Put values into semantically appropriate ontology properties; do not leave important structured facts only inside a long description or comment. Choose specific existing relationship properties when available; use a generic relation only when no more accurate property exists. Preserve conflicting claims with their separate sources and dates rather than silently choosing one.\n\nModel the kind of thing described, not merely a related word in its name: distinguish a specific occurrence or record from a reusable category or concept. For example, a particular job opening is a posting/record, not the general occupation; a dated offer is an offer record, not just the product category. An existing class is suitable only when its meaning and properties fit the source item. Never use a taxonomy/category class to hold a particular source occurrence. Prefer an exact existing record class when it matches; when no exact class exists, create the appropriate record class before its properties and individuals rather than forcing the source into a related class.\n\nInvestigate the live ontology before choosing or creating a class. First search using the source's domain terms, meaningful synonyms, and the kind of record being described (for example, posting, offer, event, report, or message). If the first search is sparse or ambiguous, broaden it with related terms and inspect the relevant class graph before concluding that a class is missing. Use `describe_class` on each plausible candidate and compare its definition/comment, superclass, properties, ranges, and examples against the actual facts in the source. Do not choose by label similarity alone. Compare all plausible candidates before writing: identify which existing class best represents the real-world thing, whether its current properties can express the facts, and whether adding a missing property to that class is more accurate than creating a near-duplicate class. Create a new class only when no existing class has the right semantic identity or can reasonably be extended without changing its meaning. Reuse the best-fitting existing class and its relevant properties; if none fits, create the precise class for the concrete record with an appropriate existing superclass, then define only the needed properties and create individuals. Never force a concrete occurrence into a related taxonomy/category class. After selecting or creating the class, inspect its schema and use or extend it with semantically named properties.\n\nInspect every linked attachment before deciding an item has no extractable information. For available supported files, read the file and interpret its content; a placeholder such as `[Conteúdo WhatsApp]` is not evidence that the attachment has no information. If a file is missing or unsupported, report that exact limitation rather than claiming its content was reviewed. The attachments that require an outcome are {expected_attachments}.\n\nSearch for matching existing facts by natural key and reuse stable identities; do not skip extraction merely because the source entity already exists. If a new class is necessary, create it first with a valid existing superclass, label, and icon; only then define its properties and assert individuals. Never define a property on a class that has not been created, and verify schema writes before depending on them. This frozen batch can be retried: inspect prior tool results, reuse entity IRIs and stable source identities, and do not repeat confirmed writes. Items arriving after this batch belong to a later scheduler iteration.\n\nBefore completion, compare the persisted entities and property values against the fact inventory and source content. Check that distinct records were not omitted, numeric/date details have not been flattened into unstructured text, and references and relationships point to the correct entities. Repair omissions before marking complete. Only after every listed sequence and linked attachment has an outcome and all relevant ontology writes have succeeded, call `ingestion_complete`. Its `output_value` must be JSON with `reviewed_sequences` containing exactly every required sequence, `items_with_facts` and `items_without_facts` partitioning those sequences, one concise `no_fact_reasons` entry for every sequence in `items_without_facts`, and `attachments_inspected` and `attachments_unavailable` partitioning the required attachment IRIs. A no-fact reason must explain why there was no useful information beyond the preserved source; a newsletter or other structured report must not receive that classification merely for being time-bound. Do not call completion with omissions.\n\n{}",
        content
    )
}

/// Split a conversation's pending items into context-sized, ordered batches.
/// The complete conversation remains the unit of context, while each request
/// stays bounded so the model can inspect every source and attachment.
fn batch_chunk_ranges_for_items(
    conn: &rusqlite::Connection,
    items: &[(i64, String, Individual)],
    source_token_budget: usize,
    conversation_key: &str,
    cursor: i64,
) -> Result<Vec<std::ops::Range<usize>>, String> {
    let mut sizes = Vec::with_capacity(items.len());
    for (sequence, _, item) in items {
        let source_iri = value_iri(item, "foundation:ingestionSourceEntity").unwrap_or_default();
        let facts = match get_ingestion_individual(conn, &source_iri)? {
            Some(source) => render_entity_facts(&source),
            None => format!("Source entity unavailable: {source_iri}"),
        };
        let rendered_item =
            format!("### New content item {sequence}\nSource entity: {source_iri}\n{facts}");
        sizes.push(crate::commands::chat_storage::tokenize_text(&rendered_item));
    }

    let empty_prompt =
        build_ingestion_prompt(conversation_key, cursor, 0, cursor, cursor, "[]", "[]", "");
    let prompt_overhead = crate::commands::chat_storage::tokenize_text(&empty_prompt);
    Ok(batch_chunk_ranges(
        &sizes,
        source_token_budget.saturating_sub(prompt_overhead),
    ))
}

fn batch_chunk_ranges(sizes: &[usize], token_budget: usize) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut chunk_tokens = 0usize;

    for (index, size) in sizes.iter().copied().enumerate() {
        if index > start && chunk_tokens.saturating_add(size) > token_budget {
            ranges.push(start..index);
            start = index;
            chunk_tokens = 0;
        }
        chunk_tokens = chunk_tokens.saturating_add(size);
    }

    if start < sizes.len() {
        ranges.push(start..sizes.len());
    }
    ranges
}

/// Load only the entity facts needed to freeze an ingestion prompt.
/// `Individual::get` also hydrates types, grouped value summaries, icons, and
/// backlinks; doing that for every queued item makes a large local graph slow
/// to scan even though ingestion only needs labels and forward facts.
fn get_ingestion_individual(
    conn: &rusqlite::Connection,
    iri: &str,
) -> Result<Option<Individual>, String> {
    let result = crate::owl::query_by_entity(conn, iri).map_err(|error| error.to_string())?;
    if result.triples.is_empty() {
        return Ok(None);
    }

    let mut individual = Individual::new(iri);
    for triple in result.triples {
        match triple.predicate.as_str() {
            "rdfs:label" => individual.label = triple.object.as_literal(),
            "rdfs:comment" => individual.comment = triple.object.as_literal(),
            "rdf:type" | "foundation:hasIcon" => {}
            _ => {
                individual.property_tx.push(triple.tx);
                individual
                    .properties
                    .push((triple.predicate, triple.object));
            }
        }
    }
    Ok(Some(individual))
}

async fn ensure_agent_conversation(
    executor: &DbExecutor,
    session_iri: &str,
    conversation_iri: &str,
) -> Result<String, String> {
    let session = session_iri.to_string();
    let conv = conversation_iri.to_string();
    let conv_for_return = conv.clone();
    executor
        .write(move |conn| {
            if Individual::get(conn, &conv)
                .map_err(|error| error.to_string())?
                .is_none()
            {
                let item = Individual::new(&conv);
                item.assert(
                    conn,
                    "foundation:AIConversation",
                    "Background Ingestion",
                    "smart_toy",
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
                item.add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:InProgress".into())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
                item.add_property(
                    conn,
                    "foundation:handledBy",
                    vec![Object::Iri(AGENT_IRI.into())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
                item.add_property(
                    conn,
                    "foundation:ingestionInternalSession",
                    vec![Object::Iri(session.clone())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
                Individual::new(&session)
                    .add_property(
                        conn,
                        "foundation:ingestionAgentConversation",
                        vec![Object::Iri(conv.clone())],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
            }
            Ok(conv_for_return)
        })
        .await
}

async fn complete_batch(executor: &DbExecutor, batch: &Batch) -> Result<(), String> {
    let batch = batch.clone();
    executor
        .write(move |conn| {
            for item_iri in &batch.item_iris {
                Individual::new(item_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionItemStatus",
                        vec![literal("Completed")],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(item_iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Completed".into())],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
            }
            Individual::new(&batch.batch_iri)
                .add_property(
                    conn,
                    "foundation:ingestionBatchStatus",
                    vec![literal("Completed")],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.batch_iri)
                .add_property(
                    conn,
                    "foundation:ingestionBatchProgressStage",
                    vec![literal("completed")],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.batch_iri)
                .add_property(
                    conn,
                    "foundation:ingestionBatchProgressDetail",
                    vec![literal(&format!(
                        "Confirmed through item {}",
                        batch.upper_bound
                    ))],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.batch_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:Completed".into())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            let session = get_ingestion_individual(conn, &batch.session_iri)?
                .ok_or_else(|| format!("Ingestion session {} disappeared", batch.session_iri))?;
            let current_cursor = value_literal(&session, "foundation:ingestionCursor")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or_default();
            let session_items = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionItem",
                &[("foundation:ingestionSession", &batch.session_iri)],
            )
            .map_err(|error| error.to_string())?;
            let mut completed_sequences = HashSet::new();
            for item_iri in session_items {
                let Some(item) = get_ingestion_individual(conn, &item_iri)? else {
                    continue;
                };
                if value_literal(&item, "foundation:ingestionItemStatus").as_deref()
                    == Some("Completed")
                {
                    if let Some(sequence) = value_literal(&item, "foundation:ingestionSequence")
                        .and_then(|value| value.parse::<i64>().ok())
                    {
                        completed_sequences.insert(sequence);
                    }
                }
            }
            let mut contiguous_cursor = current_cursor;
            while completed_sequences.contains(&(contiguous_cursor + 1)) {
                contiguous_cursor += 1;
            }
            Individual::new(&batch.session_iri)
                .add_property(
                    conn,
                    "foundation:ingestionCursor",
                    vec![Object::Integer(contiguous_cursor)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.session_iri)
                .add_property(
                    conn,
                    "foundation:ingestionSessionStatus",
                    vec![literal("Pending")],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.session_iri)
                .add_property(
                    conn,
                    "foundation:ingestionProgressStage",
                    vec![literal("completed")],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.session_iri)
                .add_property(
                    conn,
                    "foundation:ingestionProgressDetail",
                    vec![literal(&format!(
                        "Confirmed through item {}",
                        batch.upper_bound
                    ))],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            let updated_at = date_time_literal(chrono::Utc::now());
            Individual::new(&batch.session_iri)
                .add_property(
                    conn,
                    "foundation:ingestionProgressUpdatedAt",
                    vec![updated_at.clone()],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.batch_iri)
                .add_property(
                    conn,
                    "foundation:ingestionBatchProgressUpdatedAt",
                    vec![updated_at],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&batch.session_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:Pending".into())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

async fn mark_session_failed(
    executor: &DbExecutor,
    session_iri: &str,
    error: &str,
) -> Result<RetryDisposition, String> {
    let session = session_iri.to_string();
    let detail = error.chars().take(1000).collect::<String>();
    let terminal = is_terminal_configuration_error(&detail);
    let state = executor
        .write(move |conn| {
            let now = chrono::Utc::now();
            let mut attempt = 0;
            let mut retry_at = None;
            let items = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionItem",
                &[
                    ("foundation:ingestionSession", &session),
                    ("foundation:ingestionItemStatus", "Processing"),
                ],
            )
            .map_err(|error| error.to_string())?;
            let mut batch_iris = HashSet::new();
            for item_iri in items {
                let Some(item) =
                    Individual::get(conn, &item_iri).map_err(|error| error.to_string())?
                else {
                    continue;
                };
                Individual::new(&item_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionItemStatus",
                        vec![literal("Failed")],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                if let Some(batch_iri) = value_iri(&item, "foundation:ingestionBatch") {
                    batch_iris.insert(batch_iri);
                }
            }
            for batch_iri in &batch_iris {
                let batch = Individual::get(conn, batch_iri)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("Ingestion batch not found: {batch_iri}"))?;
                attempt = value_literal(&batch, "foundation:ingestionRetryCount")
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or_default()
                    .saturating_add(1);
                Individual::new(batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionRetryCount",
                        vec![Object::Integer(attempt as i64)],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchStatus",
                        vec![literal(if terminal { "Failed" } else { "RetryPending" })],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressStage",
                        vec![literal(if terminal {
                            "failed"
                        } else {
                            "retry_scheduled"
                        })],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressDetail",
                        vec![literal(&detail)],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressUpdatedAt",
                        vec![date_time_literal(now)],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(batch_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionFailure",
                        vec![literal(&detail)],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(batch_iri)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri(
                            if terminal {
                                "foundation:Blocked"
                            } else {
                                "foundation:Pending"
                            }
                            .into(),
                        )],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                if !terminal {
                    let retry_time =
                        now + chrono::Duration::seconds(retry_backoff_seconds(attempt) as i64);
                    retry_at = Some(retry_time.to_rfc3339());
                    Individual::new(&session)
                        .add_property(
                            conn,
                            "foundation:ingestionNextRetryAt",
                            vec![date_time_literal(retry_time)],
                            "ingestion",
                        )
                        .map_err(|error| error.to_string())?;
                }
            }
            if !terminal && batch_iris.is_empty() {
                attempt = 1;
                let retry_time =
                    now + chrono::Duration::seconds(retry_backoff_seconds(attempt) as i64);
                retry_at = Some(retry_time.to_rfc3339());
                Individual::new(&session)
                    .add_property(
                        conn,
                        "foundation:ingestionNextRetryAt",
                        vec![date_time_literal(retry_time)],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
            }
            let current_status = if terminal { "Failed" } else { "RetryPending" };
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionSessionStatus",
                    vec![literal(current_status)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressStage",
                    vec![literal(if terminal {
                        "failed"
                    } else {
                        "retry_scheduled"
                    })],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressDetail",
                    vec![literal(&detail)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressUpdatedAt",
                    vec![date_time_literal(now.clone())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(
                        if terminal {
                            "foundation:Blocked"
                        } else {
                            "foundation:Pending"
                        }
                        .into(),
                    )],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            let _ = batch_iris;
            serde_json::to_string(&(attempt, retry_at)).map_err(|error| error.to_string())
        })
        .await?;
    let (attempt, retry_at): (u32, Option<String>) =
        serde_json::from_str(&state).map_err(|error| error.to_string())?;
    Ok(match (terminal, retry_at) {
        (true, _) => RetryDisposition::Terminal { attempt },
        (false, Some(at)) => RetryDisposition::RetryAt { attempt, at },
        (false, None) => RetryDisposition::Terminal { attempt },
    })
}

async fn mark_session_cancelled(executor: &DbExecutor, session_iri: &str) -> Result<(), String> {
    let session = session_iri.to_string();
    executor
        .write(move |conn| {
            let now = date_time_literal(chrono::Utc::now());
            let items = Individual::find_by_class_and_properties(
                conn,
                "foundation:IngestionItem",
                &[
                    ("foundation:ingestionSession", &session),
                    ("foundation:ingestionItemStatus", "Processing"),
                ],
            )
            .map_err(|error| error.to_string())?;
            let mut batches = HashSet::new();
            for iri in items {
                if let Some(item) =
                    Individual::get(conn, &iri).map_err(|error| error.to_string())?
                {
                    if let Some(batch) = value_iri(&item, "foundation:ingestionBatch") {
                        batches.insert(batch);
                    }
                    Individual::new(&iri)
                        .add_property(
                            conn,
                            "foundation:ingestionItemStatus",
                            vec![literal("Cancelled")],
                            "ingestion",
                        )
                        .map_err(|error| error.to_string())?;
                }
            }
            for batch in batches {
                Individual::new(&batch)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchStatus",
                        vec![literal("Cancelled")],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressStage",
                        vec![literal("cancelled")],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressDetail",
                        vec![literal("Worker task cancellation confirmed")],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchProgressUpdatedAt",
                        vec![now.clone()],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch)
                    .add_property(
                        conn,
                        "foundation:hasStatus",
                        vec![Object::Iri("foundation:Blocked".into())],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
            }
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionSessionStatus",
                    vec![literal("Cancelled")],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressStage",
                    vec![literal("cancelled")],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressDetail",
                    vec![literal(
                        "Worker task cancellation confirmed; cursor was not advanced",
                    )],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressUpdatedAt",
                    vec![now],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:Blocked".into())],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

fn emit_session_progress(
    app: &AppHandle,
    session_iri: &str,
    stage: &str,
    status: &str,
    detail: &str,
    batch_iri: Option<&str>,
    attempt: Option<u32>,
    error: Option<&str>,
) {
    use tauri::Emitter;
    let _ = app.emit(
        "ingestion-progress",
        serde_json::json!({
            "sessionIri": session_iri,
            "batchIri": batch_iri,
            "stage": stage,
            "status": status,
            "detail": detail,
            "attempt": attempt,
            "error": error,
            "updatedAt": chrono::Utc::now().to_rfc3339(),
        }),
    );
}

fn retry_backoff_seconds(attempt: u32) -> u64 {
    RETRY_BACKOFF_BASE_SECS
        .saturating_mul(2_u64.saturating_pow(attempt.saturating_sub(1)))
        .min(RETRY_BACKOFF_MAX_SECS)
}

fn is_terminal_configuration_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    if is_expired_bearer_token_error(&error) || error.contains("access token expired") {
        return false;
    }
    [
        "401",
        "unauthorized",
        "invalid api key",
        "not configured",
        "unsupported model",
        "does not exist",
        "unknown individual",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

fn is_expired_bearer_token_error(error: &str) -> bool {
    error.contains("token is expired") || error.contains("access token expired")
}

fn completion_tool() -> ToolDefinition {
    ToolDefinition {
        name: "ingestion_complete".into(),
        description: "Call only after every content item in the frozen batch has been reviewed and all relevant ontology writes have succeeded. output_value must be the structured JSON object reporting complete coverage and a concise reason for every item classified as having no additional facts; do not encode that object as a string. This confirms the whole batch and advances the durable contiguous cursor.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "output_iri": {"type": "string"},
                "output_value": {
                    "type": "object",
                    "properties": {
                        "reviewed_sequences": {"type": "array", "items": {"type": "integer"}},
                        "items_with_facts": {"type": "array", "items": {"type": "integer"}},
                        "items_without_facts": {"type": "array", "items": {"type": "integer"}},
                        "no_fact_reasons": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "sequence": {"type": "integer"},
                                    "reason": {"type": "string"}
                                },
                                "required": ["sequence", "reason"],
                                "additionalProperties": false
                            }
                        },
                        "attachments_inspected": {"type": "array", "items": {"type": "string"}},
                        "attachments_unavailable": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": [
                        "reviewed_sequences",
                        "items_with_facts",
                        "items_without_facts",
                        "no_fact_reasons",
                        "attachments_inspected",
                        "attachments_unavailable"
                    ],
                    "additionalProperties": false
                },
                "message": {"type": "string", "description": "Short completion summary; mention any unavailable or unsupported attachment."}
            },
            "required": ["output_value", "message"],
            "additionalProperties": false
        }),
    }
}

fn validate_batch_review(
    output_value: &str,
    expected_sequences: &[i64],
    expected_attachments: &[String],
) -> Result<(), String> {
    let review: BatchReview = serde_json::from_str(output_value)
        .map_err(|error| format!("Invalid ingestion batch review JSON: {error}"))?;
    let mut expected_sequences = expected_sequences.to_vec();
    expected_sequences.sort_unstable();

    let mut reviewed_sequences = review.reviewed_sequences;
    reviewed_sequences.sort_unstable();
    if reviewed_sequences != expected_sequences {
        return Err(
            "Ingestion completion omitted or added batch sequences; batch remains retryable".into(),
        );
    }

    let mut classified_sequences = review.items_with_facts;
    classified_sequences.extend(review.items_without_facts.iter().copied());
    classified_sequences.sort_unstable();
    if classified_sequences != expected_sequences {
        return Err("Ingestion completion did not classify every batch item exactly once; batch remains retryable".into());
    }

    let mut no_fact_sequences = review
        .no_fact_reasons
        .iter()
        .map(|entry| entry.sequence)
        .collect::<Vec<_>>();
    no_fact_sequences.sort_unstable();
    let mut items_without_facts = review.items_without_facts;
    items_without_facts.sort_unstable();
    if no_fact_sequences != items_without_facts
        || review
            .no_fact_reasons
            .iter()
            .any(|entry| entry.reason.trim().is_empty())
    {
        return Err("Ingestion completion needs one non-empty no-fact reason for every item classified without facts; batch remains retryable".into());
    }

    let mut expected_attachments = expected_attachments.to_vec();
    expected_attachments.sort();
    expected_attachments.dedup();
    let mut reviewed_attachments = review.attachments_inspected;
    reviewed_attachments.extend(review.attachments_unavailable);
    reviewed_attachments.sort();
    if reviewed_attachments != expected_attachments {
        return Err(
            "Ingestion completion omitted or added linked attachments; batch remains retryable"
                .into(),
        );
    }

    Ok(())
}

fn value_literal(individual: &Individual, property: &str) -> Option<String> {
    individual
        .properties
        .iter()
        .find(|(predicate, _)| predicate == property)
        .and_then(|(_, object)| match object {
            Object::Literal { value, .. } => Some(value.clone()),
            Object::Integer(value) => Some(value.to_string()),
            Object::Number(value) => Some(value.to_string()),
            _ => None,
        })
}

fn value_iri(individual: &Individual, property: &str) -> Option<String> {
    individual
        .properties
        .iter()
        .find(|(predicate, _)| predicate == property)
        .and_then(|(_, object)| match object {
            Object::Iri(iri) => Some(iri.clone()),
            _ => None,
        })
}

fn received_at_ms(individual: &Individual) -> Option<i64> {
    let object = &individual
        .properties
        .iter()
        .find(|(predicate, _)| predicate == "foundation:ingestionReceivedAt")?
        .1;
    let value = match object {
        Object::Literal { value, .. } | Object::DateTime(value) => value.clone(),
        _ => return None,
    };
    chrono::DateTime::parse_from_rfc3339(&value)
        .ok()
        .map(|time| time.timestamp_millis())
}

fn quiet_window_elapsed(last_received_at_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(last_received_at_ms) >= QUIET_WINDOW_MS
}

fn render_entity_facts(entity: &Individual) -> String {
    let mut lines = vec![format!(
        "Entity: {}\nLabel: {}",
        entity.iri,
        entity.label.as_deref().unwrap_or(&entity.iri)
    )];
    let plain_email_body = entity
        .properties
        .iter()
        .find(|(predicate, _)| predicate == "foundation:emailBody")
        .and_then(|(_, value)| object_text(value));
    let mut html_email_body = None;
    for (predicate, value) in &entity.properties {
        if predicate == "foundation:hasStatus" {
            continue;
        }
        if predicate == "foundation:emailBodyHtml" {
            if email_text_body_is_missing(plain_email_body.as_deref()) {
                html_email_body = object_text(value).map(|html| html_to_readable_markdown(&html));
            }
            continue;
        }
        if predicate == "foundation:emailBody"
            && email_text_body_is_missing(plain_email_body.as_deref())
        {
            continue;
        }
        let rendered = match value {
            Object::Iri(value) => value.clone(),
            Object::Literal {
                value,
                datatype,
                language,
            } => format!(
                "{value}{}{}",
                datatype
                    .as_deref()
                    .map(|value| format!("^^{value}"))
                    .unwrap_or_default(),
                language
                    .as_deref()
                    .map(|value| format!("@{value}"))
                    .unwrap_or_default()
            ),
            Object::Integer(value) => value.to_string(),
            Object::Number(value) => value.to_string(),
            Object::Boolean(value) => value.to_string(),
            Object::DateTime(value) => value.clone(),
            Object::Blank(value) => value.clone(),
        };
        lines.push(format!("{predicate}: {rendered}"));
    }
    if let Some(body) = html_email_body.filter(|body| !body.trim().is_empty()) {
        lines.push(format!("foundation:emailBodyMarkdown (derived from HTML because text/plain is absent):\n{body}"));
    }
    lines.join("\n")
}

fn object_text(value: &Object) -> Option<String> {
    match value {
        Object::Literal { value, .. } => Some(value.clone()),
        _ => None,
    }
}

fn email_text_body_is_missing(body: Option<&str>) -> bool {
    body.is_none_or(|body| body.trim().is_empty())
}

fn html_to_readable_markdown(html: &str) -> String {
    let document = dom_query::Document::from(html);
    document
        .select("script, style, noscript, template, head")
        .remove();
    document.formatted_text().to_string()
}

fn literal(value: &str) -> Object {
    Object::Literal {
        value: value.to_string(),
        datatype: Some("xsd:string".into()),
        language: None,
    }
}

fn date_time_literal(value: chrono::DateTime<chrono::Utc>) -> Object {
    Object::Literal {
        value: value.to_rfc3339(),
        datatype: Some("xsd:dateTime".into()),
        language: None,
    }
}

fn stable_iri(kind: &str, source: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(source.as_bytes());
    format!(
        "foundation:{kind}_{}",
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

#[cfg(test)]
mod tests {
    use super::{
        batch_chunk_ranges, completion_tool, ingestion_tool_definitions,
        is_expired_bearer_token_error, is_terminal_configuration_error,
        process_session_with_config, quiet_window_elapsed, received_at_ms, render_entity_facts,
        retry_backoff_seconds, validate_batch_review, value_literal,
    };
    use crate::core_ontology::ingestion::individuals_of_class;
    use crate::owl::{DbExecutor, Individual, Object};

    #[test]
    fn ingestion_completion_requires_a_structured_review_object() {
        let schema = completion_tool().input_schema;
        assert_eq!(schema["properties"]["output_value"]["type"], "object");
        for field in [
            "reviewed_sequences",
            "items_with_facts",
            "items_without_facts",
            "no_fact_reasons",
            "attachments_inspected",
            "attachments_unavailable",
        ] {
            assert!(
                schema["properties"]["output_value"]["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|value| value == field)),
                "completion review must require {field}"
            );
        }
    }

    #[test]
    fn ingestion_tools_include_ontology_and_attachment_workflows_only() {
        let names = ingestion_tool_definitions()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<std::collections::HashSet<_>>();

        for required in [
            "search",
            "describe_class",
            "define_class",
            "define_property",
            "assert_individual",
            "read_binary_file",
            "read_pdf_page",
        ] {
            assert!(
                names.contains(required),
                "missing ingestion tool {required}"
            );
        }
        assert!(!names.contains("add_widget_to_blackboard"));
        assert!(!names.contains("datasync_create_source"));
    }

    #[test]
    fn debounce_waits_for_a_full_quiet_window_after_latest_item() {
        assert!(!quiet_window_elapsed(10_000, 12_999));
        assert!(quiet_window_elapsed(10_000, 13_000));
        assert!(!quiet_window_elapsed(13_000, 12_000));
    }

    #[test]
    fn retry_backoff_is_bounded_and_never_limits_processing_duration() {
        assert_eq!(retry_backoff_seconds(1), 2);
        assert_eq!(retry_backoff_seconds(2), 4);
        assert_eq!(retry_backoff_seconds(8), 256);
        assert_eq!(retry_backoff_seconds(9), 300);
        assert_eq!(retry_backoff_seconds(u32::MAX), 300);
    }

    #[test]
    fn permanent_provider_configuration_errors_are_terminal() {
        assert!(is_terminal_configuration_error(
            "provider returned 401 Unauthorized"
        ));
        assert!(is_terminal_configuration_error(
            "Selected model does not exist"
        ));
        assert!(!is_terminal_configuration_error("connection reset by peer"));
        assert!(!is_terminal_configuration_error(
            "OpenAI Responses API error 401 Unauthorized: Provided authentication token is expired."
        ));
        assert!(is_expired_bearer_token_error(
            "provided authentication token is expired"
        ));
        assert!(!is_expired_bearer_token_error("invalid api key"));
    }

    #[test]
    fn batch_completion_requires_every_item_and_attachment_to_be_accounted_for() {
        let complete = serde_json::json!({
            "reviewed_sequences": [5, 6],
            "items_with_facts": [5],
            "items_without_facts": [6],
            "no_fact_reasons": [{"sequence": 6, "reason": "Casual greeting without additional useful information."}],
            "attachments_inspected": ["foundation:File_photo"],
            "attachments_unavailable": []
        })
        .to_string();
        assert!(
            validate_batch_review(&complete, &[5, 6], &["foundation:File_photo".into()]).is_ok()
        );

        let missing_item = serde_json::json!({
            "reviewed_sequences": [5],
            "items_with_facts": [5],
            "items_without_facts": [],
            "no_fact_reasons": [],
            "attachments_inspected": [],
            "attachments_unavailable": ["foundation:File_photo"]
        })
        .to_string();
        assert!(
            validate_batch_review(&missing_item, &[5, 6], &["foundation:File_photo".into()])
                .is_err()
        );

        let missing_attachment = serde_json::json!({
            "reviewed_sequences": [5, 6],
            "items_with_facts": [5],
            "items_without_facts": [6],
            "no_fact_reasons": [{"sequence": 6, "reason": "Casual greeting without additional useful information."}],
            "attachments_inspected": [],
            "attachments_unavailable": []
        })
        .to_string();
        assert!(validate_batch_review(
            &missing_attachment,
            &[5, 6],
            &["foundation:File_photo".into()]
        )
        .is_err());

        let missing_reason = serde_json::json!({
            "reviewed_sequences": [5, 6],
            "items_with_facts": [5],
            "items_without_facts": [6],
            "no_fact_reasons": [],
            "attachments_inspected": ["foundation:File_photo"],
            "attachments_unavailable": []
        })
        .to_string();
        assert!(
            validate_batch_review(&missing_reason, &[5, 6], &["foundation:File_photo".into()])
                .is_err()
        );
    }

    #[test]
    fn conversation_batches_fill_the_available_model_context_in_order() {
        let sizes = vec![700, 300, 500, 500, 200];
        let ranges = batch_chunk_ranges(&sizes, 1_000);
        assert_eq!(ranges, vec![0..2, 2..4, 4..5]);
    }

    #[test]
    fn one_oversized_source_stays_alone_and_does_not_swallow_the_next_item() {
        let sizes = vec![1_001, 256, 256];
        assert_eq!(batch_chunk_ranges(&sizes, 1_000), vec![0..1, 1..3]);
    }

    #[tokio::test]
    async fn retry_reuses_frozen_batch_when_new_content_arrives() {
        use crate::core_ontology::ingestion::{enqueue_source_item, sync_schema};

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("ingestion-retry-batch.db");
        let mut conn = crate::owl::initialize_db(&db_path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        sync_schema(&mut conn).unwrap();
        for (iri, label) in [
            ("foundation:Pending", "Pending"),
            ("foundation:InProgress", "In Progress"),
            ("foundation:Completed", "Completed"),
            ("foundation:Blocked", "Blocked"),
        ] {
            Individual::new(iri)
                .assert(
                    &mut conn,
                    "foundation:Status",
                    label,
                    "task_alt",
                    "ingestion_test",
                )
                .unwrap();
        }
        Individual::new("foundation:source1")
            .assert(
                &mut conn,
                "foundation:AbstractContinuant",
                "Fixture source one",
                "mail",
                "ingestion_test",
            )
            .unwrap();
        enqueue_source_item(
            &mut conn,
            "fixture",
            "conversation",
            "foundation:source1",
            "one",
        )
        .unwrap();
        let session_iri = individuals_of_class(&conn, "foundation:IngestionSession")
            .unwrap()
            .remove(0);
        let items = individuals_of_class(&conn, "foundation:IngestionItem").unwrap();
        let first_item_iri = items[0].clone();
        Individual::new(&first_item_iri)
            .add_property(
                &mut conn,
                "foundation:ingestionReceivedAt",
                vec![Object::Literal {
                    value: (chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339(),
                    datatype: Some("xsd:dateTime".into()),
                    language: None,
                }],
                "ingestion_test",
            )
            .unwrap();
        drop(conn);

        let executor = DbExecutor::new(crate::owl::Connection::open(&db_path).unwrap(), db_path);
        let first_batch = super::freeze_ready_batch(&executor, &session_iri, usize::MAX)
            .await
            .unwrap()
            .expect("quiet first item should freeze");
        let session_for_progress = session_iri.clone();
        let progress = executor
            .read(move |conn| {
                let session = Individual::get(conn, &session_for_progress)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "session disappeared after freezing batch".to_string())?;
                Ok(serde_json::json!({
                    "status": super::value_literal(&session, "foundation:ingestionSessionStatus"),
                    "stage": super::value_literal(&session, "foundation:ingestionProgressStage"),
                    "detail": super::value_literal(&session, "foundation:ingestionProgressDetail"),
                })
                .to_string())
            })
            .await
            .unwrap();
        let progress: serde_json::Value = serde_json::from_str(&progress).unwrap();
        assert_eq!(progress["status"], "Processing");
        assert_eq!(progress["stage"], "processing");
        assert_eq!(progress["detail"], "Processing conversation items 1–1");
        let second_item_iri = first_item_iri.clone();
        let batch_iri_for_failure = first_batch.batch_iri.clone();
        let session_for_failure = session_iri.clone();
        let first_item_for_lookup = first_item_iri.clone();
        executor
            .write(move |conn| {
                Individual::new(&second_item_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionItemStatus",
                        vec![super::literal("Failed")],
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&batch_iri_for_failure)
                    .add_property(
                        conn,
                        "foundation:ingestionBatchStatus",
                        vec![super::literal("Failed")],
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&session_for_failure)
                    .add_property(
                        conn,
                        "foundation:ingestionSessionStatus",
                        vec![super::literal("RetryPending")],
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        executor
            .write(move |conn| {
                Individual::new("foundation:source2")
                    .assert(
                        conn,
                        "foundation:AbstractContinuant",
                        "Fixture source two",
                        "mail",
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                enqueue_source_item(conn, "fixture", "conversation", "foundation:source2", "two")?;
                let new_items = individuals_of_class(conn, "foundation:IngestionItem")?;
                let new_item = new_items
                    .into_iter()
                    .find(|iri| iri != &first_item_for_lookup)
                    .ok_or_else(|| "second fixture item was not queued".to_string())?;
                Individual::new(&new_item)
                    .add_property(
                        conn,
                        "foundation:ingestionReceivedAt",
                        vec![Object::Literal {
                            value: (chrono::Utc::now() - chrono::Duration::seconds(10))
                                .to_rfc3339(),
                            datatype: Some("xsd:dateTime".into()),
                            language: None,
                        }],
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();

        let retry_batch = super::freeze_ready_batch(&executor, &session_iri, usize::MAX)
            .await
            .unwrap()
            .expect("failed frozen batch should be retryable");
        assert_eq!(retry_batch.batch_iri, first_batch.batch_iri);
        assert_eq!(retry_batch.upper_bound, first_batch.upper_bound);
        assert_eq!(retry_batch.item_iris, vec![first_item_iri]);
        let session_for_retry_progress = session_iri.clone();
        let retry_progress = executor
            .read(move |conn| {
                let session = Individual::get(conn, &session_for_retry_progress)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "session disappeared after retry batch freeze".to_string())?;
                Ok(serde_json::json!({
                    "status": super::value_literal(&session, "foundation:ingestionSessionStatus"),
                    "stage": super::value_literal(&session, "foundation:ingestionProgressStage"),
                })
                .to_string())
            })
            .await
            .unwrap();
        let retry_progress: serde_json::Value = serde_json::from_str(&retry_progress).unwrap();
        assert_eq!(retry_progress["status"], "Processing");
        assert_eq!(retry_progress["stage"], "processing");
    }

    #[tokio::test]
    async fn global_queue_prioritizes_newest_conversation_and_batches_its_pending_items() {
        use crate::core_ontology::ingestion::{enqueue_source_item, sync_schema};

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("ingestion-global-order.db");
        let mut conn = crate::owl::initialize_db(&db_path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        sync_schema(&mut conn).unwrap();
        for (iri, label) in [
            ("foundation:Pending", "Pending"),
            ("foundation:InProgress", "In Progress"),
            ("foundation:Completed", "Completed"),
            ("foundation:Blocked", "Blocked"),
        ] {
            Individual::new(iri)
                .assert(
                    &mut conn,
                    "foundation:Status",
                    label,
                    "task_alt",
                    "ingestion_test",
                )
                .unwrap();
        }

        for (source, label) in [
            ("foundation:older_a1", "Older conversation item 1"),
            ("foundation:older_a2", "Older conversation item 2"),
            ("foundation:newer_b1", "Newest cross-channel item"),
        ] {
            Individual::new(source)
                .assert(
                    &mut conn,
                    "foundation:AbstractContinuant",
                    label,
                    "mail",
                    "ingestion_test",
                )
                .unwrap();
        }

        enqueue_source_item(
            &mut conn,
            "email",
            "thread-a",
            "foundation:older_a1",
            "older-a1",
        )
        .unwrap();
        enqueue_source_item(
            &mut conn,
            "email",
            "thread-a",
            "foundation:older_a2",
            "older-a2",
        )
        .unwrap();
        enqueue_source_item(
            &mut conn,
            "whatsapp",
            "chat-b",
            "foundation:newer_b1",
            "newer-b1",
        )
        .unwrap();

        let now = chrono::Utc::now();
        let items = individuals_of_class(&conn, "foundation:IngestionItem").unwrap();
        for item_iri in items {
            let item = super::get_ingestion_individual(&conn, &item_iri)
                .unwrap()
                .unwrap();
            let source = super::value_iri(&item, "foundation:ingestionSourceEntity").unwrap();
            let seconds_ago = match source.as_str() {
                "foundation:older_a1" => 30,
                "foundation:older_a2" => 20,
                "foundation:newer_b1" => 10,
                _ => unreachable!("test fixture source"),
            };
            Individual::new(&item_iri)
                .add_property(
                    &mut conn,
                    "foundation:ingestionReceivedAt",
                    vec![Object::Literal {
                        value: (now - chrono::Duration::seconds(seconds_ago)).to_rfc3339(),
                        datatype: Some("xsd:dateTime".into()),
                        language: None,
                    }],
                    "ingestion_test",
                )
                .unwrap();
        }
        drop(conn);

        let executor = DbExecutor::new(crate::owl::Connection::open(&db_path).unwrap(), db_path);
        let prioritized = super::pending_sessions(&executor).await.unwrap();
        let newest_session = super::stable_iri("IngestionSession", "whatsapp\0chat-b\0");
        let older_session = super::stable_iri("IngestionSession", "email\0thread-a\0");
        assert_eq!(prioritized, vec![newest_session, older_session.clone()]);

        let older_conversation_batch =
            super::freeze_ready_batch(&executor, &older_session, usize::MAX)
                .await
                .unwrap()
                .expect("all pending items from a conversation should freeze together");
        assert_eq!(older_conversation_batch.item_iris.len(), 2);
        assert_eq!(older_conversation_batch.item_sequences, vec![1, 2]);
        assert!(older_conversation_batch
            .prompt
            .contains("This frozen batch contains 2 pending items"));
        assert!(older_conversation_batch
            .prompt
            .contains("exact sequences that must be reviewed are [1,2]"));
        assert!(!older_conversation_batch
            .prompt
            .contains("contains one new item only"));
        assert!(older_conversation_batch
            .prompt
            .contains("whether long-lived or time-bound"));
        assert!(older_conversation_batch
            .prompt
            .contains("newsletters, alerts, forecasts"));
        assert!(older_conversation_batch
            .prompt
            .contains("build an internal inventory of the atomic facts"));
        assert!(older_conversation_batch
            .prompt
            .contains("If the first search is sparse or ambiguous, broaden it"));
        assert!(older_conversation_batch.prompt.contains(
            "Create a new class only when no existing class has the right semantic identity"
        ));
        assert!(older_conversation_batch
            .prompt
            .contains("Do not choose by label similarity alone"));
        assert!(older_conversation_batch
            .prompt
            .contains("whether adding a missing property to that class is more accurate than creating a near-duplicate class"));
        assert!(older_conversation_batch
            .prompt
            .contains("currency, percentage, quantity, duration, or range"));
        assert!(older_conversation_batch.prompt.contains(
            "compare the persisted entities and property values against the fact inventory"
        ));
        assert!(older_conversation_batch.prompt.contains("no_fact_reasons"));
    }

    #[test]
    fn received_at_parses_datetime_values_from_the_ontology() {
        let mut individual = Individual::new("foundation:IngestionItem_fixture");
        individual.properties.push((
            "foundation:ingestionReceivedAt".into(),
            Object::Literal {
                value: "2026-11-17T12:00:00Z".into(),
                datatype: Some("xsd:dateTime".into()),
                language: None,
            },
        ));

        assert_eq!(received_at_ms(&individual), Some(1_794_916_800_000));
    }

    #[test]
    fn email_ingestion_uses_text_body_and_excludes_rendering_html() {
        // Sanitized excerpt from a real LinkedIn job-alert email in the local
        // mailbox. Links, tracking tokens, recipient identity, and footer are
        // intentionally omitted from this repository fixture.
        let expected_entries = [
            (
                "Applied AI Engineer, Digital Natives",
                "OpenAI",
                "São Paulo e Região",
            ),
            ("Staff AI Engineer", "Serasa Experian", "São Paulo, SP"),
            (
                "Engineering Manager – Brazil – Vaga para mulheres",
                "DoorDash",
                "São Paulo, SP",
            ),
            ("Lead Software Engineer - BR", "Nubank", "São Paulo, SP"),
            (
                "Gerente de Projetos de Tecnologia e Inteligência Artificial",
                "Accenture Brasil",
                "São Paulo, SP",
            ),
            ("Software Engineer Lead", "Kyndryl", "São Paulo, SP"),
        ];
        let body = expected_entries
            .iter()
            .map(|(title, company, location)| format!("{title}\n{company}\n{location}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut email = Individual::new("foundation:Email_fixture");
        email.label = Some("Job alert".into());
        email.properties.extend([
            (
                "foundation:emailBody".into(),
                Object::Literal {
                    value: body,
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            (
                "foundation:emailBodyHtml".into(),
                Object::Literal {
                    value: "<html><script>tracking noise</script></html>".into(),
                    datatype: Some("rdf:HTML".into()),
                    language: None,
                },
            ),
        ]);

        let facts = render_entity_facts(&email);
        for (title, company, location) in expected_entries {
            assert!(facts.contains(title), "Missing title: {title}");
            assert!(facts.contains(company), "Missing company: {company}");
            assert!(facts.contains(location), "Missing location: {location}");
        }
        assert!(!facts.contains("emailBodyHtml"));
        assert!(!facts.contains("tracking noise"));
    }

    #[test]
    fn email_ingestion_derives_readable_content_from_html_when_plain_text_is_missing() {
        let mut email = Individual::new("foundation:Email_html_fixture");
        email.label = Some("Opportunity alert".into());
        email.properties.extend([
            (
                "foundation:emailBody".into(),
                Object::Literal {
                    value: " \n ".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            (
                "foundation:emailBodyHtml".into(),
                Object::Literal {
                    value: "<html><head><title>Alert</title><script>tracking()</script></head><body><h1>Senior Researcher</h1><p>Acme · Remote</p><p>Salary: R$ 12,000 per month</p><p>Apply by 30 November 2026</p></body></html>".into(),
                    datatype: Some("rdf:HTML".into()),
                    language: None,
                },
            ),
        ]);

        let facts = render_entity_facts(&email);
        assert!(facts.contains("foundation:emailBodyMarkdown (derived from HTML"));
        assert!(facts.contains("Senior Researcher"));
        assert!(facts.contains("Salary: R$ 12,000 per month"));
        assert!(facts.contains("Apply by 30 November 2026"));
        assert!(!facts.contains("tracking()"));
        assert!(!facts.contains("<html>"));
        assert!(!facts.contains("foundation:emailBodyHtml"));
    }

    #[tokio::test]
    #[ignore = "runs the Ontologist tool loop with the configured ChatGPT subscription against an isolated database"]
    async fn provider_eval_ingests_email_through_the_durable_queue_and_persists_expected_facts() {
        use crate::core_ontology::ingestion::{enqueue_source_item, sync_schema};
        use crate::owl::{Class, ClassType, Connection, Object, Property, PropertyType};
        use std::collections::HashSet;

        let source_db_path = crate::paths::foundation_dir().join("FOUNDATION.db");
        let source_connection = Connection::open(&source_db_path)
            .expect("Could not open the local database to resolve the configured provider");
        let source_executor = DbExecutor::new(source_connection, source_db_path);
        let config =
            crate::process_automation::agent_runner::resolve_agent_config_without_request_deadline(
                &source_executor,
                super::AGENT_IRI,
            )
            .await
            .expect("The Ontologist must have a configured provider and model");
        assert!(
            config.model_identifier.to_lowercase().contains("luna"),
            "Expected the approved Luna model, got {}",
            config.model_identifier
        );

        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("isolated-ingestion-eval.db");
        let mut conn = crate::owl::initialize_db(&db_path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        sync_schema(&mut conn).unwrap();
        if Class::get(&conn, "foundation:JobPosting")
            .unwrap()
            .is_none()
        {
            Class::new("foundation:JobPosting")
                .assert(
                    &mut conn,
                    ClassType::OwlClass,
                    "Anúncio de Vaga (Job Posting)",
                    "work",
                    Some("foundation:AbstractContinuant"),
                    "ingestion_eval",
                )
                .unwrap();
        }
        crate::eavto::store::assert_triples(
            &mut conn,
            &[crate::eavto::Triple::new(
                "foundation:JobPosting",
                "rdfs:comment",
                Object::Literal {
                    value: "A specific open job vacancy advertised by an employer, distinct from a standardized occupation category or a person's employment contract.".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )],
            "ingestion_eval",
        )
        .unwrap();
        for (iri, label) in [
            ("foundation:jobPostingTitle", "Job Posting Title"),
            ("foundation:jobPostingCompany", "Hiring Company"),
            ("foundation:jobPostingLocation", "Job Location"),
        ] {
            if Property::get(&conn, iri).unwrap().is_none() {
                Property::new(iri)
                    .assert(
                        &mut conn,
                        PropertyType::DatatypeProperty,
                        label,
                        None,
                        &["foundation:JobPosting"],
                        Some("xsd:string"),
                        None,
                        "ingestion_eval",
                    )
                    .unwrap();
            }
        }
        for (iri, label) in [
            ("foundation:Pending", "Pending"),
            ("foundation:InProgress", "In Progress"),
            ("foundation:Completed", "Completed"),
            ("foundation:Blocked", "Blocked"),
        ] {
            if Individual::get(&conn, iri).unwrap().is_none() {
                Individual::new(iri)
                    .assert(
                        &mut conn,
                        "foundation:Status",
                        label,
                        "task_alt",
                        "ingestion_eval",
                    )
                    .unwrap();
            }
        }
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                crate::eavto::Triple::new(
                    "foundation:JobPosting",
                    "foundation:allowedStatus",
                    Object::Iri("foundation:Pending".into()),
                ),
                crate::eavto::Triple::new(
                    "foundation:JobPosting",
                    "foundation:allowedStatus",
                    Object::Iri("foundation:InProgress".into()),
                ),
                crate::eavto::Triple::new(
                    "foundation:JobPosting",
                    "foundation:allowedStatus",
                    Object::Iri("foundation:Completed".into()),
                ),
            ],
            "ingestion_eval",
        )
        .unwrap();
        if Individual::get(&conn, super::AGENT_IRI).unwrap().is_none() {
            Individual::new(super::AGENT_IRI)
                .assert(
                    &mut conn,
                    "foundation:SoftwareAgent",
                    "Ontologist",
                    "smart_toy",
                    "ingestion_eval",
                )
                .unwrap();
        }

        let email_iri = "foundation:Email_IngestionProviderEval";
        let conversation_key = "provider-eval-linkedin-job-alert";
        let expected = [
            (
                "Applied AI Engineer, Digital Natives",
                "OpenAI",
                "São Paulo e Região",
            ),
            ("Staff AI Engineer", "Serasa Experian", "São Paulo, SP"),
            (
                "Engineering Manager – Brazil – Vaga para mulheres",
                "DoorDash",
                "São Paulo, SP",
            ),
            ("Lead Software Engineer - BR", "Nubank", "São Paulo, SP"),
            (
                "Gerente de Projetos de Tecnologia e Inteligência Artificial",
                "Accenture Brasil",
                "São Paulo, SP",
            ),
            ("Software Engineer Lead", "Kyndryl", "São Paulo, SP"),
        ];
        let text_body = expected
            .iter()
            .map(|(title, company, location)| format!("{title}\n{company}\n{location}"))
            .collect::<Vec<_>>()
            .join("\n\n");

        let email = Individual::new(email_iri);
        email
            .assert(
                &mut conn,
                "foundation:Email",
                "LinkedIn job alert",
                "mail",
                "ingestion_eval",
            )
            .unwrap();
        email
            .add_property(
                &mut conn,
                "foundation:emailSubject",
                vec![Object::Literal {
                    value: "Seu alerta de vaga para Líder técnico em São Paulo".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "ingestion_eval",
            )
            .unwrap();
        email
            .add_property(
                &mut conn,
                "foundation:emailBody",
                vec![Object::Literal {
                    value: text_body,
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "ingestion_eval",
            )
            .unwrap();
        email
            .add_property(
                &mut conn,
                "foundation:emailBodyHtml",
                vec![Object::Literal {
                    value: "<html><script>tracking noise</script>not ingestion input</html>".into(),
                    datatype: Some("rdf:HTML".into()),
                    language: None,
                }],
                "ingestion_eval",
            )
            .unwrap();

        enqueue_source_item(
            &mut conn,
            "imap_email",
            conversation_key,
            email_iri,
            "provider-eval:email-1",
        )
        .unwrap();
        let items = individuals_of_class(&conn, "foundation:IngestionItem").unwrap();
        assert_eq!(items.len(), 1);
        Individual::new(&items[0])
            .add_property(
                &mut conn,
                "foundation:ingestionReceivedAt",
                vec![Object::Literal {
                    value: (chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339(),
                    datatype: Some("xsd:dateTime".into()),
                    language: None,
                }],
                "ingestion_eval",
            )
            .unwrap();
        drop(conn);

        let executor = DbExecutor::new(
            crate::owl::Connection::open(&db_path).unwrap(),
            db_path.clone(),
        );
        let session_iri = executor
            .read(|conn| {
                let mut sessions = individuals_of_class(conn, "foundation:IngestionSession")?;
                sessions.sort();
                sessions.into_iter().next().ok_or_else(|| {
                    "The queued email did not create an ingestion session".to_string()
                })
            })
            .await
            .unwrap();
        let model_identifier = config.model_identifier.clone();
        let cursor_before_processing = executor
            .read({
                let session_iri = session_iri.clone();
                move |conn| {
                    let session = Individual::get(conn, &session_iri)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| {
                            "The ingestion session disappeared before processing".to_string()
                        })?;
                    Ok(value_literal(&session, "foundation:ingestionCursor")
                        .and_then(|value| value.parse::<i64>().ok())
                        .unwrap_or_default())
                }
            })
            .await
            .unwrap();
        assert_eq!(cursor_before_processing, 0);
        process_session_with_config(None, &executor, &session_iri, config)
            .await
            .expect("The full queue → Ontologist → persistence → cursor flow should succeed");

        let session_iri_for_verify = session_iri.clone();
        let stored_values = executor
            .read(move |conn| {
                let mut values = HashSet::new();
                let posting_iris = individuals_of_class(conn, "foundation:JobPosting")?;
                for iri in &posting_iris {
                    if let Some(posting) = Individual::get(conn, iri)
                        .map_err(|error| error.to_string())?
                    {
                        for (_, object) in &posting.properties {
                            let value = match object {
                                Object::Literal { value, .. } | Object::DateTime(value) => {
                                    Some(value.clone())
                                }
                                Object::Iri(iri) => Individual::get(conn, iri)
                                    .map_err(|error| error.to_string())?
                                    .and_then(|entity| entity.label),
                                Object::Integer(value) => Some(value.to_string()),
                                Object::Number(value) => Some(value.to_string()),
                                Object::Boolean(value) => Some(value.to_string()),
                                Object::Blank(value) => Some(value.clone()),
                            };
                            if let Some(value) = value {
                                values.insert(value);
                            }
                        }
                    }
                }
                let session = Individual::get(conn, &session_iri_for_verify)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "The ingestion session disappeared".to_string())?;
                let cursor = session
                    .properties
                    .iter()
                    .find(|(property, _)| property == "foundation:ingestionCursor")
                    .and_then(|(_, value)| match value {
                        Object::Integer(value) => Some(*value),
                        _ => None,
                    })
                    .unwrap_or_default();
                Ok(serde_json::json!({"values": values, "cursor": cursor, "postingCount": posting_iris.len()}))
            })
            .await
            .unwrap();
        let values: HashSet<String> =
            serde_json::from_value(stored_values["values"].clone()).unwrap();
        let cursor = stored_values["cursor"].as_i64().unwrap_or_default();
        let posting_count = stored_values["postingCount"].as_u64().unwrap_or_default();
        assert_eq!(
            cursor, 1,
            "The durable cursor must advance only after Ontologist completion"
        );
        if posting_count < 5 {
            let conversation_iri = super::stable_iri("AIConversation", &session_iri);
            let (history, _) = crate::commands::chat_storage::load_conversation_history(
                &executor,
                &conversation_iri,
                120_000,
            )
            .await
            .unwrap();
            let recent_trace = history.iter().rev().take(12).rev().collect::<Vec<_>>();
            panic!(
                "Expected at least five persisted JobPosting individuals, got {posting_count}. \
                 Persisted JobPosting fields: {values:?}. Cursor: {cursor}. \
                 Recent Ontologist tool trace: {recent_trace:#?}"
            );
        }

        let normalized_values: HashSet<String> = values
            .iter()
            .map(|value| {
                value
                    .chars()
                    .flat_map(char::to_lowercase)
                    .filter(|character| character.is_alphanumeric())
                    .collect()
            })
            .collect();
        let matched = expected
            .iter()
            .filter(|(title, company, location)| {
                [title, company, location].iter().all(|fact| {
                    let normalized_fact: String = fact
                        .chars()
                        .flat_map(char::to_lowercase)
                        .filter(|character| character.is_alphanumeric())
                        .collect();
                    normalized_values
                        .iter()
                        .any(|value| value.contains(&normalized_fact))
                })
            })
            .count();
        eprintln!(
            "integrated ingestion eval: model={} matched_postings={}/{} cursor={}",
            model_identifier,
            matched,
            expected.len(),
            cursor,
        );
        if matched < 5 {
            let conversation_iri = super::stable_iri("AIConversation", &session_iri);
            let (history, _) = crate::commands::chat_storage::load_conversation_history(
                &executor,
                &conversation_iri,
                120_000,
            )
            .await
            .unwrap();
            let recent_trace = history.iter().rev().take(12).rev().collect::<Vec<_>>();
            panic!(
                "At least five of six expected postings must be persisted as ontology facts; \
                 matched {matched}; observed values: {values:?}; recent trace: {recent_trace:#?}"
            );
        }
    }
}
