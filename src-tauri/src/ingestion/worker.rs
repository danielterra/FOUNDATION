use crate::ai::providers::ToolDefinition;
use crate::owl::{DbExecutor, Individual, Object};
use crate::process_automation::tool_loop::{
    run_tool_loop, CompletionToolConfig, PersistConfig, ProgressEventConfig, ToolLoopConfig,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Listener, Manager};

mod structured;

const AGENT_IRI: &str = "foundation:SoftwareAgent_1773313705318";
const QUIET_WINDOW_MS: i64 = 3_000;
// Source arrivals already use a three-second quiet window. Match that cadence
// instead of rescanning the entire local ingestion queue every second.
const SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);
const RECOVERY_BATCH_YIELD: std::time::Duration = std::time::Duration::from_secs(3);
const INGESTION_HISTORY_TOKEN_BUDGET: usize = 4_000;
const INGESTION_OUTPUT_TOKEN_RESERVE: usize = 4_096;
// Keep ontology ingestion strictly serial so every iteration can choose the
// conversation with the newest pending content across all channels.
const MAX_CONCURRENT_SESSIONS: usize = 1;
const RETRY_BACKOFF_BASE_SECS: u64 = 2;
const RETRY_BACKOFF_MAX_SECS: u64 = 300;
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
static ADMITTED_SCANS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ADMITTED_RECOVERIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn worker_transition_record(
    worker_id: &str,
    phase: &'static str,
    reason: &'static str,
) -> serde_json::Value {
    serde_json::json!({"pid": std::process::id(), "worker_id": worker_id, "phase": phase, "reason": reason, "timestamp": chrono::Utc::now().to_rfc3339(), "test": cfg!(test), "admitted_scans": ADMITTED_SCANS.load(Ordering::Relaxed), "admitted_recoveries": ADMITTED_RECOVERIES.load(Ordering::Relaxed)})
}

fn worker_transition(worker_id: &str, phase: &'static str, reason: &'static str) {
    let record = worker_transition_record(worker_id, phase, reason);
    crate::commands::log_backend("info", &format!("[ingestion-worker-transition] {record}"));
}
#[cfg(test)]
static TEST_SCAN_ADMISSION: Mutex<
    Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
> = Mutex::new(None);
#[cfg(test)]
static TEST_RECOVERY_FAILURE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg(test)]
static TEST_PROVIDER_FAILURE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Batch {
    session_iri: String,
    source_iri: Option<String>,
    source_type: Option<String>,
    source_key: Option<String>,
    source_label: Option<String>,
    source_conversation_iri: Option<String>,
    conversation_label: Option<String>,
    conversation_iri: String,
    batch_iri: String,
    upper_bound: i64,
    item_iris: Vec<String>,
    item_sequences: Vec<i64>,
    item_revisions: Vec<String>,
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
    Deferred,
    RetryAt { attempt: u32, at: String },
    Terminal { attempt: u32 },
}
#[derive(Debug, PartialEq, Eq)]
enum ProcessingOutcome {
    Completed,
    Deferred(ProviderAdmission),
}
#[derive(Debug, PartialEq, Eq)]
enum ProviderAdmission {
    Allowed,
    Paused,
    Transient,
    Invalid,
}
enum ProviderResult<T> {
    Started(T),
    Deferred(ProviderAdmission),
}

fn admit_recovery(needs_recovery: &std::sync::atomic::AtomicBool, active: bool) -> bool {
    !active && needs_recovery.swap(false, Ordering::AcqRel)
}

enum RecoveryAttempt {
    Busy,
    NoRequest,
    Paused,
    Recovered(Vec<String>),
    Failed(String),
}

async fn wait_for_health_retry(signal: &tokio::sync::Notify, retries: &mut u32, worker_id: &str) {
    if *retries >= 5 {
        worker_transition(worker_id, "waiting", "health_retry_exhausted");
        signal.notified().await;
        *retries = 0;
        return;
    }
    let jitter = u64::from(uuid::Uuid::new_v4().as_bytes()[0]);
    let delay = std::time::Duration::from_millis((250u64 << *retries) + jitter);
    *retries += 1;
    tokio::select! { _ = signal.notified() => { *retries = 0; }, _ = tokio::time::sleep(delay) => {} }
}

async fn attempt_recovery(
    executor: &DbExecutor,
    needs_recovery: &std::sync::atomic::AtomicBool,
    running: &Mutex<HashSet<String>>,
) -> RecoveryAttempt {
    let active = running.lock().map(|set| !set.is_empty()).unwrap_or(true);
    if !admit_recovery(needs_recovery, active) {
        return if active {
            RecoveryAttempt::Busy
        } else {
            RecoveryAttempt::NoRequest
        };
    }
    match recover_processing_sessions(executor).await {
        Ok(Some(sessions)) => RecoveryAttempt::Recovered(sessions),
        Ok(None) => {
            needs_recovery.store(true, Ordering::Release);
            RecoveryAttempt::Paused
        }
        Err(error) => {
            needs_recovery.store(true, Ordering::Release);
            RecoveryAttempt::Failed(error)
        }
    }
}

pub fn start(app: AppHandle) {
    if WORKER_STARTED.swap(true, Ordering::AcqRel) {
        crate::commands::log_backend("warn", "[ingestion] duplicate worker start ignored");
        return;
    }
    let control_changed = Arc::new(tokio::sync::Notify::new());
    let worker_id = uuid::Uuid::new_v4().to_string();
    worker_transition(&worker_id, "started", "startup");
    let tracked_controls = Arc::new(Mutex::new(HashSet::<String>::new()));
    install_control_listener(&app, control_changed.clone(), tracked_controls.clone());
    tauri::async_runtime::spawn(async move {
        loop {
            let task = tauri::async_runtime::spawn(run(
                app.clone(),
                control_changed.clone(),
                tracked_controls.clone(),
                worker_id.clone(),
            ));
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

fn install_control_listener<R: tauri::Runtime>(
    app: &AppHandle<R>,
    signal: Arc<tokio::sync::Notify>,
    tracked: Arc<Mutex<HashSet<String>>>,
) {
    app.listen("entity-changed-internal", move |event| {
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(event.payload()) else {
            signal.notify_one();
            return;
        };
        let iri = payload
            .get("entityId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let changed = payload
            .get("writtenPredicates")
            .and_then(|v| v.as_array())
            .is_some_and(|values| {
                values
                    .iter()
                    .any(|v| v.as_str() == Some(crate::core_ontology::ingestion::CONTROL_PAUSED))
            });
        let watched = tracked
            .lock()
            .map(|items| items.contains(iri))
            .unwrap_or(true);
        if changed
            || watched
            || iri == crate::core_ontology::ingestion::CONTROL_CLASS
            || iri == crate::core_ontology::ingestion::CONTROL_PAUSED
            || iri == crate::core_ontology::ingestion::CONTROL_IRI
        {
            signal.notify_one();
        }
    });
}

async fn run(
    app: AppHandle,
    control_changed: Arc<tokio::sync::Notify>,
    tracked_controls: Arc<Mutex<HashSet<String>>>,
    worker_id: String,
) {
    let executor = app.state::<DbExecutor>().inner().clone();
    let mut rotation = structured::Rotation::default();
    let needs_recovery = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let running = Arc::new(Mutex::new(HashSet::<String>::new()));
    let session_finished = Arc::new(tokio::sync::Notify::new());
    let permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SESSIONS));
    let mut awaiting_resume = false;
    let health_retries = Arc::new(tokio::sync::Mutex::new(0u32));
    let provider_wait = Arc::new(Mutex::new(None::<ProviderAdmission>));
    loop {
        let deferred = provider_wait
            .lock()
            .ok()
            .and_then(|mut reason| reason.take());
        if let Some(reason) = deferred {
            match reason {
                ProviderAdmission::Transient => {
                    worker_transition(&worker_id, "waiting", "database_unavailable");
                    wait_for_health_retry(
                        &control_changed,
                        &mut *health_retries.lock().await,
                        &worker_id,
                    )
                    .await;
                }
                ProviderAdmission::Paused | ProviderAdmission::Invalid => {
                    *health_retries.lock().await = 0;
                }
                ProviderAdmission::Allowed => unreachable!(),
            }
        }
        let tracked = tracked_controls.clone();
        let allowed = executor
            .read(move |conn| {
                let controls = crate::owl::Class::get_instances(
                    conn,
                    crate::core_ontology::ingestion::CONTROL_CLASS,
                )
                .map_err(|e| e.to_string())?;
                if let Ok(mut watched) = tracked.lock() {
                    *watched = controls.into_iter().collect();
                }
                Ok(crate::core_ontology::ingestion::ingestion_control_state(
                    conn,
                ))
            })
            .await;
        match allowed {
            Ok(Ok(false)) => {
                if awaiting_resume {
                    worker_transition(&worker_id, "resumed", "control_allowed");
                    awaiting_resume = false;
                }
            }
            Ok(Ok(true)) => {
                *health_retries.lock().await = 0;
                awaiting_resume = true;
                worker_transition(&worker_id, "waiting", "pause_confirmed");
                control_changed.notified().await;
                worker_transition(&worker_id, "awakened", "control_changed");
                continue;
            }
            Ok(Err(crate::core_ontology::ingestion::ControlStateError::Invalid)) => {
                *health_retries.lock().await = 0;
                awaiting_resume = true;
                worker_transition(&worker_id, "waiting", "control_invalid");
                control_changed.notified().await;
                worker_transition(&worker_id, "awakened", "control_changed");
                continue;
            }
            Ok(Err(crate::core_ontology::ingestion::ControlStateError::Storage)) => {
                awaiting_resume = true;
                worker_transition(&worker_id, "waiting", "database_unavailable");
                wait_for_health_retry(
                    &control_changed,
                    &mut *health_retries.lock().await,
                    &worker_id,
                )
                .await;
                continue;
            }
            Err(error) => {
                awaiting_resume = true;
                if crate::core_ontology::ingestion::transient_control_database_error(&error) {
                    worker_transition(&worker_id, "waiting", "database_unavailable");
                    wait_for_health_retry(
                        &control_changed,
                        &mut *health_retries.lock().await,
                        &worker_id,
                    )
                    .await;
                } else {
                    worker_transition(&worker_id, "waiting", "control_unavailable");
                    control_changed.notified().await;
                }
                continue;
            }
        }
        if needs_recovery.load(Ordering::Acquire) {
            match attempt_recovery(&executor, &needs_recovery, &running).await {
                RecoveryAttempt::Busy => {
                    session_finished.notified().await;
                    continue;
                }
                RecoveryAttempt::NoRequest => continue,
                RecoveryAttempt::Recovered(recovered_sessions) => {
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
                RecoveryAttempt::Paused => continue,
                RecoveryAttempt::Failed(error) => {
                    awaiting_resume = true;
                    crate::commands::log_backend(
                        "error",
                        &format!("[ingestion] recovery failed: {error}"),
                    );
                    worker_transition(&worker_id, "waiting", "recovery_failed");
                    if crate::core_ontology::ingestion::transient_control_database_error(&error) {
                        wait_for_health_retry(
                            &control_changed,
                            &mut *health_retries.lock().await,
                            &worker_id,
                        )
                        .await;
                    } else {
                        control_changed.notified().await;
                    }
                    continue;
                }
            }
            continue;
        }
        let sessions = match eligible_sessions(&executor).await {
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
        let grants = structured::policy();
        let sessions = if grants.is_some() {
            rotation.choose(&sessions, grants.as_ref()).into_iter().collect()
        } else {
            sessions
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
            let needs_recovery = needs_recovery.clone();
            let health_retries = health_retries.clone();
            let provider_wait = provider_wait.clone();
            tauri::async_runtime::spawn(async move {
                let _permit = permit;
                let session_task = session_iri.clone();
                let session_executor = executor.clone();
                let session_app = app.clone();
                let task = tauri::async_runtime::spawn(async move {
                    process_session(&app, &session_executor, &session_task).await
                });
                match task.await {
                    Ok(Ok(ProcessingOutcome::Completed)) => {
                        *health_retries.lock().await = 0;
                    }
                    Ok(Ok(ProcessingOutcome::Deferred(reason))) => {
                        needs_recovery.store(true, Ordering::Release);
                        if let Ok(mut deferred) = provider_wait.lock() {
                            *deferred = Some(reason);
                        }
                    }
                    Ok(Err(error)) => {
                        match mark_session_failed(&executor, &session_iri, &error).await {
                            Ok(RetryDisposition::Deferred) => {
                                needs_recovery.store(true, Ordering::Release);
                            }
                            Ok(retry) => {
                                crate::commands::log_backend(
                                    "error",
                                    &format!("[ingestion] session {session_iri} failed: {error}"),
                                );
                                let (stage, detail, status, attempt) = match retry {
                                    RetryDisposition::Deferred => unreachable!(),
                                    RetryDisposition::RetryAt { attempt, at } => (
                                        "retry_scheduled",
                                        format!(
                                            "Retrying after an explicit processing failure at {at}"
                                        ),
                                        "retrying",
                                        Some(attempt),
                                    ),
                                    RetryDisposition::Terminal { attempt } => (
                                        "failed",
                                        "Processing stopped after a terminal configuration failure"
                                            .to_string(),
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
                            Err(persist_error) => {
                                needs_recovery.store(true, Ordering::Release);
                                crate::commands::log_backend(
                                "error",
                                &format!("[ingestion] failed to persist error for {session_iri}: {persist_error}"),
                            );
                            }
                        }
                    }
                    Err(tauri::Error::JoinError(error)) if error.is_cancelled() => {
                        match mark_session_cancelled(&executor, &session_iri).await {
                            Err(persist_error) => {
                                needs_recovery.store(true, Ordering::Release);
                                crate::commands::log_backend(
                                "error",
                                &format!("[ingestion] failed to persist cancellation for {session_iri}: {persist_error}"),
                            );
                            }
                            Ok(false) => {
                                needs_recovery.store(true, Ordering::Release);
                            }
                            Ok(true) => {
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
                    }
                    Err(error) => {
                        let detail = format!("Ingestion worker task ended unexpectedly: {error}");
                        match mark_session_failed(&executor, &session_iri, &detail).await {
                            Ok(RetryDisposition::Deferred) => {
                                needs_recovery.store(true, Ordering::Release);
                            }
                            Ok(retry) => {
                                let (stage, message, status, attempt) = match retry {
                                    RetryDisposition::Deferred => unreachable!(),
                                    RetryDisposition::RetryAt { attempt, at } => (
                                        "retry_scheduled",
                                        format!(
                                            "Retrying after an explicit worker failure at {at}"
                                        ),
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
                            Err(persist_error) => {
                                needs_recovery.store(true, Ordering::Release);
                                crate::commands::log_backend(
                                "error",
                                &format!("[ingestion] failed to persist task failure for {session_iri}: {persist_error}"),
                            );
                            }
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

async fn recover_processing_sessions(executor: &DbExecutor) -> Result<Option<Vec<String>>, String> {
    executor
        .write(|conn| {
            if crate::core_ontology::ingestion::ingestion_globally_paused(conn).unwrap_or(true) {
                return Ok("null".into());
            }
            ADMITTED_RECOVERIES.fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            if TEST_RECOVERY_FAILURE.swap(false, Ordering::AcqRel) {
                return Err("injected recovery failure".into());
            }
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
            Ok(serde_json::to_string(&Some(recovered_sessions))
                .map_err(|error| error.to_string())?)
        })
        .await
        .and_then(|sessions| serde_json::from_str(&sessions).map_err(|error| error.to_string()))
}

async fn pending_sessions(executor: &DbExecutor) -> Result<Vec<String>, String> {
    let started_at = std::time::Instant::now();
    let ready = executor
        .read(|conn| {
            crate::owl::with_read_snapshot(conn, |conn, _snapshot_tx| {
                if crate::core_ontology::ingestion::ingestion_globally_paused(conn).unwrap_or(true)
                {
                    return Ok(Vec::new());
                }
                ADMITTED_SCANS.fetch_add(1, Ordering::Relaxed);
                #[cfg(test)]
                if let Some((entered, release)) = TEST_SCAN_ADMISSION.lock().unwrap().take() {
                    entered.send(()).unwrap();
                    release.recv().unwrap();
                }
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
                if crate::core_ontology::whatsapp::whatsapp_ingestion_paused(conn)? {
                    let mut eligible = HashSet::new();
                    for iri in ready_sessions {
                        if let Some(session) =
                            Individual::get(conn, &iri).map_err(|error| error.to_string())?
                        {
                            if !is_whatsapp_session(&session) {
                                eligible.insert(iri);
                            }
                        }
                    }
                    ready_sessions = eligible;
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
                    (Option<String>, Option<i64>, Option<i64>, Option<String>),
                > = std::collections::HashMap::with_capacity(items.len());
                for item_chunk in items.chunks(500) {
                    let item_facts = crate::owl::get_predicates_for_subjects(
                        conn,
                        item_chunk,
                        &[
                            "foundation:ingestionSession",
                            "foundation:ingestionReceivedAt",
                            "foundation:ingestionSequence",
                            "foundation:ingestionSourceEntity",
                        ],
                    )
                    .map_err(|error| error.to_string())?;
                    for (item_iri, predicate, value) in item_facts {
                        let metadata = metadata_by_item
                            .entry(item_iri)
                            .or_insert((None, None, None, None));
                        match predicate.as_str() {
                            "foundation:ingestionSession" => {
                                if let Object::Iri(session_iri) = value {
                                    metadata.0 = Some(session_iri);
                                }
                            }
                            "foundation:ingestionReceivedAt" => {
                                let value = match value {
                                    Object::Literal { value, .. } | Object::DateTime(value) => {
                                        value
                                    }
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
                            "foundation:ingestionSourceEntity" => {
                                if let Object::Iri(source_iri) = value {
                                    metadata.3 = Some(source_iri);
                                }
                            }
                            _ => {}
                        }
                    }
                }

                let whatsapp_source_iris = metadata_by_item
                    .values()
                    .filter_map(|(_, _, _, source_iri)| {
                        source_iri
                            .as_ref()
                            .filter(|iri| iri.starts_with("foundation:WhatsAppMessage_"))
                            .cloned()
                    })
                    .collect::<HashSet<_>>();
                let mut ready_whatsapp_sources = HashSet::new();
                for source_chunk in whatsapp_source_iris.iter().collect::<Vec<_>>().chunks(100) {
                    let source_subjects = source_chunk
                        .iter()
                        .map(|iri| (*iri).clone())
                        .collect::<Vec<_>>();
                    let source_facts = crate::owl::get_predicates_for_subjects(
                        conn,
                        &source_subjects,
                        &[
                            "foundation:whatsappMessageMediaType",
                            "foundation:whatsappMessageMediaStatus",
                            "foundation:whatsappMessageAttachment",
                        ],
                    )
                    .map_err(|error| error.to_string())?;
                    let mut source_media = std::collections::HashMap::new();
                    for (source_iri, predicate, value) in source_facts {
                        let media = source_media
                            .entry(source_iri)
                            .or_insert((false, false, false));
                        match predicate.as_str() {
                            "foundation:whatsappMessageMediaType" => media.0 = true,
                            "foundation:whatsappMessageMediaStatus" => {
                                media.0 = true;
                                media.1 = matches!(
                                    value,
                                    Object::Literal { value, .. } if value == "downloaded"
                                );
                            }
                            "foundation:whatsappMessageAttachment" => {
                                media.2 = value.as_iri().is_some();
                            }
                            _ => {}
                        }
                    }
                    for source_iri in source_chunk {
                        let (has_media, is_downloaded, has_attachment) = source_media
                            .get(*source_iri)
                            .copied()
                            .unwrap_or((false, false, false));
                        if !has_media || (is_downloaded && has_attachment) {
                            ready_whatsapp_sources.insert((*source_iri).clone());
                        }
                    }
                }

                let mut newest_by_session = std::collections::HashMap::new();
                for (_, (session, received_at, sequence, source_iri)) in metadata_by_item {
                    if source_iri.as_ref().is_some_and(|source| {
                        source.starts_with("foundation:WhatsAppMessage_")
                            && !ready_whatsapp_sources.contains(source)
                    }) {
                        continue;
                    }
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
                    .map(|(session_iri, (received_at, sequence))| {
                        (received_at, sequence, session_iri)
                    })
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

// @story foundation:UserStory_1794857790492
// @ac foundation:AcceptanceCriterion_1794857802246
// @ac foundation:AcceptanceCriterion_1794857802302
// @ac foundation:AcceptanceCriterion_1794857802353
// @ac foundation:AcceptanceCriterion_1794857802403
// @ac foundation:AcceptanceCriterion_1794886594132
async fn eligible_sessions(executor: &DbExecutor) -> Result<Vec<String>, String> {
    let sessions = pending_sessions(executor).await?;
    let policy = structured::policy();
    if sessions.is_empty() { return Ok(sessions); }
    executor.read(move |conn| {
        Ok(sessions.into_iter().filter(|id| {
            matches!(structured::protection(conn, id), Ok(false))
                || policy.as_ref().is_some_and(|grant| grant.admitted(conn, id))
        }).collect())
    }).await
}

async fn process_session(
    app: &AppHandle,
    executor: &DbExecutor,
    session_iri: &str,
) -> Result<ProcessingOutcome, String> {
    let id = session_iri.to_owned();
    if executor.read(move |conn| structured::protection(conn, &id)).await? {
        let Some(policy) = structured::policy() else {
            return Ok(ProcessingOutcome::Completed);
        };
        return structured::process(executor, session_iri, policy).await;
    }
    // Once the globally newest conversation is selected, drain its frozen batches
    // before selecting another conversation. This preserves conversation context
    // and avoids interleaving unrelated threads between chunks of the same backlog.
    loop {
        if executor
            .read(|conn| crate::core_ontology::ingestion::ingestion_globally_paused(conn))
            .await
            .unwrap_or(true)
        {
            return Ok(ProcessingOutcome::Completed);
        }
        let recovery_active_at_start = app
            .try_state::<crate::commands::WhatsAppService>()
            .is_some_and(|service| service.history_recovery_is_active());
        let config =
            crate::process_automation::agent_runner::resolve_agent_config_without_request_deadline(
                executor, AGENT_IRI,
            )
            .await?;
        let source_token_budget = ingestion_batch_source_token_budget(&config);
        let Some(batch) = freeze_ready_batch(executor, session_iri, source_token_budget).await?
        else {
            return Ok(ProcessingOutcome::Completed);
        };
        let batch_started = std::time::Instant::now();
        let batch_iri = batch.batch_iri.clone();
        if let ProcessingOutcome::Deferred(reason) =
            process_frozen_batch(Some(app), executor, batch, config).await?
        {
            return Ok(ProcessingOutcome::Deferred(reason));
        }
        let recovery_active = recovery_active_at_start
            || app
                .try_state::<crate::commands::WhatsAppService>()
                .is_some_and(|service| service.history_recovery_is_active());
        if recovery_active {
            crate::commands::log_backend(
                "info",
                &format!(
                    "[ingestion] yielding after batch during WhatsApp recovery batch={} session={} batch_ms={} yield_ms={}",
                    batch_iri,
                    session_iri,
                    batch_started.elapsed().as_millis(),
                    RECOVERY_BATCH_YIELD.as_millis(),
                ),
            );
            tokio::time::sleep(RECOVERY_BATCH_YIELD).await;
            return Ok(ProcessingOutcome::Completed);
        }
    }
}

#[cfg(test)]
async fn process_session_with_config(
    app: Option<&AppHandle>,
    executor: &DbExecutor,
    session_iri: &str,
    config: crate::process_automation::agent_runner::AgentConfig,
) -> Result<ProcessingOutcome, String> {
    let source_token_budget = ingestion_batch_source_token_budget(&config);
    let Some(batch) = freeze_ready_batch(executor, session_iri, source_token_budget).await? else {
        return Ok(ProcessingOutcome::Completed);
    };
    process_frozen_batch(app, executor, batch, config).await
}

async fn process_frozen_batch(
    app: Option<&AppHandle>,
    executor: &DbExecutor,
    batch: Batch,
    config: crate::process_automation::agent_runner::AgentConfig,
) -> Result<ProcessingOutcome, String> {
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
    let output = run_if_provider_admitted(
        executor,
        run_tool_loop(
            executor,
            app,
            &config.provider,
            messages,
            ingestion_tool_loop_config(&batch, &conv_iri, &config),
        ),
    )
    .await?;
    let mut output = match output {
        ProviderResult::Started(output) => output,
        ProviderResult::Deferred(reason) => return Ok(ProcessingOutcome::Deferred(reason)),
    };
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
            tool_result_refs: Vec::new(),
            is_context_summary: false,
            is_context_continuation: false,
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
    Ok(ProcessingOutcome::Completed)
}

async fn admit_provider(executor: &DbExecutor) -> ProviderAdmission {
    let result = executor
        .write(|conn| {
            #[cfg(test)]
            if TEST_PROVIDER_FAILURE.swap(false, Ordering::AcqRel) {
                return Err("database is busy".into());
            }
            Ok(
                match crate::core_ontology::ingestion::ingestion_control_state(conn) {
                    Ok(false) => "allowed",
                    Ok(true) => "paused",
                    Err(crate::core_ontology::ingestion::ControlStateError::Storage) => "transient",
                    Err(crate::core_ontology::ingestion::ControlStateError::Invalid) => "invalid",
                }
                .to_string(),
            )
        })
        .await;
    match result {
        Ok(result) if result == "allowed" => ProviderAdmission::Allowed,
        Ok(result) if result == "paused" => ProviderAdmission::Paused,
        Ok(result) if result == "transient" => ProviderAdmission::Transient,
        Err(error) if crate::core_ontology::ingestion::transient_control_database_error(&error) => {
            ProviderAdmission::Transient
        }
        _ => ProviderAdmission::Invalid,
    }
}

async fn run_if_provider_admitted<T, F>(
    executor: &DbExecutor,
    future: F,
) -> Result<ProviderResult<T>, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    match admit_provider(executor).await {
        ProviderAdmission::Allowed => future.await.map(ProviderResult::Started),
        other => Ok(ProviderResult::Deferred(other)),
    }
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
    tools.retain(|tool| config.tool_scope.allows(&tool.name));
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
            source_iri: batch.source_iri.clone(),
            source_type: batch.source_type.clone(),
            source_key: batch.source_key.clone(),
            source_label: batch.source_label.clone(),
        }),
        idempotency_scope: Some({
            let mut source_items = batch.item_iris.clone();
            source_items.sort();
            format!(
                "{}|source-items={}",
                batch.batch_iri,
                source_items.join("\0")
            )
        }),
        budget: config.budget,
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
        match crate::core_ontology::ingestion::ingestion_globally_paused(conn) {
            Ok(false) => {},
            Ok(true) => return Ok("null".to_string()),
            Err(error) => { crate::commands::log_backend("warn", &format!("[ingestion] batch admission denied; global control unavailable: {error}")); return Ok("null".to_string()); }
        }
        let session_obj = get_ingestion_individual(conn, &session)?
            .ok_or_else(|| format!("Ingestion session {session} not found"))?;
        let cursor = value_literal(&session_obj, "foundation:ingestionCursor")
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        let source_type = value_literal(&session_obj, "foundation:ingestionSourceType")
            .or_else(|| value_literal(&session_obj, "foundation:ingestionSourceKind"))
            .unwrap_or_default();
        if is_whatsapp_session(&session_obj)
            && crate::core_ontology::whatsapp::whatsapp_ingestion_paused(conn)?
        {
            return Ok("null".to_string());
        }
        let source_key = value_literal(&session_obj, "foundation:ingestionSourceKey")
            .or_else(|| value_literal(&session_obj, "foundation:ingestionConversationKey"))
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
                && whatsapp_source_media_is_durable(conn, &item)?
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

        let (mut batch_iri, mut upper_bound, mut batch_items, frozen_payload) = if let Some((batch_iri, batch)) = active_batch {
            let frozen_payload = value_literal(&batch, "foundation:ingestionBatchFrozenPayload");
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
            (batch_iri, upper_bound, items, frozen_payload)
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
            (batch_iri, upper_bound, candidates, None)
        };

        if let Some(payload) = frozen_payload {
            let frozen_batch: Batch = serde_json::from_str(&payload)
                .map_err(|error| format!("Frozen ingestion batch payload is invalid: {error}"))?;
            let now = date_time_literal(chrono::Utc::now());
            Individual::new(&frozen_batch.batch_iri)
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:InProgress".into())],
                    "ingestion_recovery",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&frozen_batch.batch_iri)
                .add_property(
                    conn,
                    "foundation:ingestionBatchStatus",
                    vec![literal("Processing")],
                    "ingestion_recovery",
                )
                .map_err(|error| error.to_string())?;
            for item_iri in &frozen_batch.item_iris {
                Individual::new(item_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionItemStatus",
                        vec![literal("Processing")],
                        "ingestion_recovery",
                    )
                    .map_err(|error| error.to_string())?;
            }
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionSessionStatus",
                    vec![literal("Processing")],
                    "ingestion_recovery",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressStage",
                    vec![literal("processing")],
                    "ingestion_recovery",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&session)
                .add_property(
                    conn,
                    "foundation:ingestionProgressUpdatedAt",
                    vec![now],
                    "ingestion_recovery",
                )
                .map_err(|error| error.to_string())?;
            return serde_json::to_string(&Some(frozen_batch)).map_err(|error| error.to_string());
        }

        let chunk_ranges = batch_chunk_ranges_for_items(
            conn,
            &batch_items,
            source_token_budget,
            &source_key,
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
        let mut item_revisions = Vec::new();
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
            let revision = value_literal(&item, "foundation:ingestionContentRevision")
                .or_else(|| {
                    source.as_ref().and_then(|_| {
                        crate::core_ontology::ingestion::source_content_revision(conn, &source_iri)
                            .ok()
                    })
                })
                .ok_or_else(|| format!("Ingestion item {item_iri} has no source revision"))?;
            Individual::new(&item_iri)
                .add_property(
                    conn,
                    "foundation:ingestionContentRevision",
                    vec![literal(&revision)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;
            Individual::new(&item_iri)
                .add_property(
                    conn,
                    "foundation:ingestionProcessingRevision",
                    vec![literal(&revision)],
                    "ingestion",
                )
                .map_err(|error| error.to_string())?;

            let previously_produced = source
                .as_ref()
                .map(|source| {
                    source
                        .properties
                        .iter()
                        .filter(|(property, _)| property == "foundation:ingestionProducedEntity")
                        .filter_map(|(_, value)| value.as_iri())
                        .filter_map(|iri| get_ingestion_individual(conn, iri).ok().flatten())
                        .map(|entity| render_entity_facts(&entity))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            content.push(format!(
                "### New content item {sequence}\nSource entity: {source_iri}\n{facts}{}",
                if previously_produced.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\nPreviously recorded facts from this source (reuse or update these entities; do not create duplicates):\n{}",
                        previously_produced.join("\n\n")
                    )
                }
            ));
            item_iris.push(item_iri);
            item_sequences.push(sequence);
            item_revisions.push(revision);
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
            &source_key,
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
                    "Processing {} items {first_sequence}–{upper_bound}",
                    if source_type == "conversation" { "conversation" } else { "source" }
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
        let (source_iri, source_type, source_key, source_label) =
            crate::core_ontology::ingestion::source_context(conn, &session)?;
        let (source_conversation_iri, conversation_label) =
            if source_type.as_deref() == Some("conversation") {
                (source_iri.clone(), source_label.clone())
            } else {
                (None, None)
            };
        let batch = Batch {
            source_iri,
            source_type,
            source_key,
            source_label,
            source_conversation_iri,
            conversation_label,
            session_iri: session,
            conversation_iri,
            batch_iri,
            upper_bound,
            item_iris,
            item_sequences,
            item_revisions,
            attachment_iris,
            prompt,
        };
        let frozen_payload = serde_json::to_string(&batch).map_err(|error| error.to_string())?;
        Individual::new(&batch.batch_iri)
            .add_property(
                conn,
                "foundation:ingestionBatchFrozenPayload",
                vec![literal(&frozen_payload)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
        serde_json::to_string(&Some(batch)).map_err(|error| error.to_string())
    }).await?;
    serde_json::from_str(&frozen).map_err(|error| error.to_string())
}

fn is_whatsapp_session(session: &Individual) -> bool {
    let source_type = value_literal(session, "foundation:ingestionSourceType");
    let source_kind = value_literal(session, "foundation:ingestionSourceKind");
    is_whatsapp_source(source_type.as_deref(), source_kind.as_deref())
}

fn is_whatsapp_source(source_type: Option<&str>, source_kind: Option<&str>) -> bool {
    [source_type, source_kind]
        .into_iter()
        .flatten()
        .any(|value| matches!(value, "whatsapp" | "whatsapp_status"))
}

fn whatsapp_source_media_is_durable(
    conn: &crate::owl::Connection,
    item: &Individual,
) -> Result<bool, String> {
    let Some(source_iri) = value_iri(item, "foundation:ingestionSourceEntity") else {
        return Ok(true);
    };
    if !source_iri.starts_with("foundation:WhatsAppMessage_") {
        return Ok(true);
    }
    let has_media =
        crate::owl::get_literal_property(conn, &source_iri, "foundation:whatsappMessageMediaType")
            .map_err(|error| error.to_string())?
            .is_some()
            || crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:whatsappMessageMediaStatus",
            )
            .map_err(|error| error.to_string())?
            .is_some();
    if !has_media {
        return Ok(true);
    }
    let media_status = crate::owl::get_literal_property(
        conn,
        &source_iri,
        "foundation:whatsappMessageMediaStatus",
    )
    .map_err(|error| error.to_string())?;
    let attachment =
        crate::owl::get_iri_property(conn, &source_iri, "foundation:whatsappMessageAttachment")
            .map_err(|error| error.to_string())?;
    Ok(media_status.as_deref() == Some("downloaded") && attachment.is_some())
}

fn build_ingestion_prompt(
    source_key: &str,
    cursor: i64,
    item_count: usize,
    first_sequence: i64,
    upper_bound: i64,
    expected_sequences: &str,
    expected_attachments: &str,
    content: &str,
) -> String {
    format!(
        "Ingest new content from source `{source_key}`.\n\nThe confirmed contiguous sequence cursor is {cursor}. This frozen batch contains {item_count} pending items, covering sequence {first_sequence} through {upper_bound}. The exact sequences that must be reviewed are {expected_sequences}. Review every listed item independently while preserving available source context; do not stop after the first or newest item. This completion confirms the whole batch, not one source item.\n\nRecord all information worth retaining, whether long-lived or time-bound: people, preferences, plans, commitments, decisions, events, dates, entities, and each distinct record in structured lists, including newsletters, alerts, forecasts, and other dated reports. A fact does not become irrelevant only because it expires; preserve its date/validity period, place, units, attribution, and source context so it is not mistaken for current information. Preserve opinions as opinions attributed to their author; do not turn them into objective facts or infer missing details. Casual reactions, greetings, and jokes may remain only as source content when they add no useful information. The source item is provenance and raw content, not a substitute for structuring the information it contains.\n\nBefore writing, build an internal inventory of the atomic facts and distinct records stated in each item and attachment. For every explicit number or amount, preserve its meaning and unit (including currency, percentage, quantity, duration, or range), the relevant date/period/validity, and who or what it is attributed to. Keep the source wording when a unit, date, or attribution is absent; never guess or normalize by inventing missing information. For each distinct entry in a list or bulletin, create or reuse a separate ontology individual when it represents a distinct real-world record, and capture every explicitly available useful field instead of only its title. Put values into semantically appropriate ontology properties; do not leave important structured facts only inside a long description or comment. Choose specific existing relationship properties when available; use a generic relation only when no more accurate property exists. Preserve conflicting claims with their separate sources and dates rather than silently choosing one.\n\nModel the kind of thing described, not merely a related word in its name: distinguish a specific occurrence or record from a reusable category or concept. For example, a particular job opening is a posting/record, not the general occupation; a dated offer is an offer record, not just the product category. An existing class is suitable only when its meaning and properties fit the source item. Never use a taxonomy/category class to hold a particular source occurrence. Prefer an exact existing record class when it matches; when no exact class exists, create the appropriate record class before its properties and individuals rather than forcing the source into a related class.\n\nInvestigate the live ontology before choosing or creating a class. First search using the source's domain terms, meaningful synonyms, and the kind of record being described (for example, posting, offer, event, report, or message). If the first search is sparse or ambiguous, broaden it with related terms and inspect the relevant class graph before concluding that a class is missing. Use `describe_class` on each plausible candidate and compare its definition/comment, superclass, properties, ranges, and examples against the actual facts in the source. Do not choose by label similarity alone. Compare all plausible candidates before writing: identify which existing class best represents the real-world thing, whether its current properties can express the facts, and whether adding a missing property to that class is more accurate than creating a near-duplicate class. Create a new class only when no existing class has the right semantic identity or can reasonably be extended without changing its meaning. Reuse the best-fitting existing class and its relevant properties; if none fits, create the precise class for the concrete record with an appropriate existing superclass, then define only the needed properties and create individuals. Never force a concrete occurrence into a related taxonomy/category class. After selecting or creating the class, inspect its schema and use or extend it with semantically named properties.\n\nInspect every linked attachment before deciding an item has no extractable information. For available supported files, read the file and interpret its content; a placeholder such as `[Conteúdo WhatsApp]` is not evidence that the attachment has no information. If a file is missing or unsupported, report that exact limitation rather than claiming its content was reviewed. The attachments that require an outcome are {expected_attachments}.\n\nSearch for matching existing facts by natural key and reuse stable identities; do not skip extraction merely because the source entity already exists. If a new class is necessary, create it first with a valid existing superclass, label, and icon; only then define its properties and assert individuals. Never define a property on a class that has not been created, and verify schema writes before depending on them. This frozen batch can be retried: inspect prior tool results, reuse entity IRIs and stable source identities, and do not repeat confirmed writes. Items arriving after this batch belong to a later scheduler iteration.\n\nBefore completion, compare the persisted entities and property values against the fact inventory and source content. Check that distinct records were not omitted, numeric/date details have not been flattened into unstructured text, and references and relationships point to the correct entities. Repair omissions before marking complete. Only after every listed sequence and linked attachment has an outcome and all relevant ontology writes have succeeded, call `ingestion_complete`. Its `output_value` must be JSON with `reviewed_sequences` containing exactly every required sequence, `items_with_facts` and `items_without_facts` partitioning those sequences, one concise `no_fact_reasons` entry for every sequence in `items_without_facts`, and `attachments_inspected` and `attachments_unavailable` partitioning the required attachment IRIs. A no-fact reason must explain why there was no useful information beyond the preserved source; a newsletter or other structured report must not receive that classification merely for being time-bound. Do not call completion with omissions.\n\n{}",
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
    advance_batch(executor, batch, None).await
}

async fn advance_batch(
    executor: &DbExecutor,
    batch: &Batch,
    policy: Option<structured::Policy>,
) -> Result<(), String> {
    commit_reviewed_batch(executor, batch, move |conn, batch| {
        if let Some(p) = policy.as_ref() {
            structured::verify_batch(conn, batch, p)?;
        } else if structured::protection(conn, &batch.session_iri)? {
            return Err("Missing verified evidence for protected ingestion".into());
        }
        Ok(())
    }).await
}

// Verification and the entire cursor update must see one snapshot, even
// when a new revision or an authorization change races the worker.
async fn commit_reviewed_batch(
    executor: &DbExecutor,
    batch: &Batch,
    verify: impl FnOnce(&crate::owl::Connection, &Batch) -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let batch = batch.clone();
    let queued_at = std::time::Instant::now();
    executor
        .write(move |conn| foundation_core::eavto::with_transaction(conn, |conn| {
            let queue_wait = queued_at.elapsed();
            let started = std::time::Instant::now();
            verify(conn, &batch)?;
            for (index, item_iri) in batch.item_iris.iter().enumerate() {
                let item = get_ingestion_individual(conn, item_iri)?
                    .ok_or_else(|| format!("Ingestion item {item_iri} disappeared"))?;
                let processed_revision = batch.item_revisions.get(index).ok_or_else(|| {
                    format!(
                        "Batch {} is missing revision for {item_iri}",
                        batch.batch_iri
                    )
                })?;
                let current_revision = value_literal(&item, "foundation:ingestionContentRevision");
                if current_revision.as_deref() != Some(processed_revision.as_str()) {
                    crate::core_ontology::ingestion::enqueue_next_revision(
                        conn,
                        item_iri,
                        &batch.session_iri,
                    )?;
                    continue;
                }
                Individual::new(item_iri)
                    .add_property(
                        conn,
                        "foundation:ingestionProcessedRevision",
                        vec![literal(processed_revision)],
                        "ingestion",
                    )
                    .map_err(|error| error.to_string())?;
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
            let item_updates = started.elapsed();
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
            let session_item_count = session_items.len();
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
            let batch_and_cursor_scan = started.elapsed().saturating_sub(item_updates);
            let session_updates_started = std::time::Instant::now();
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
            let elapsed = started.elapsed();
            if elapsed.as_millis() >= 100 {
                crate::diagnostics::log_backend(
                    "info",
                    &format!(
                        "[INGESTION] complete_batch queue_wait_ms={} item_updates_ms={} batch_and_cursor_scan_ms={} session_updates_ms={} total_ms={} batch_items={} session_items={}",
                        queue_wait.as_millis(),
                        item_updates.as_millis(),
                        batch_and_cursor_scan.as_millis(),
                        session_updates_started.elapsed().as_millis(),
                        elapsed.as_millis(),
                        batch.item_iris.len(),
                        session_item_count
                    ),
                );
            }
            Ok(String::new())
        }))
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
            if crate::core_ontology::ingestion::ingestion_globally_paused(conn).unwrap_or(true) {
                return Ok("null".into());
            }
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
    if state == "null" {
        return Ok(RetryDisposition::Deferred);
    }
    let (attempt, retry_at): (u32, Option<String>) =
        serde_json::from_str(&state).map_err(|error| error.to_string())?;
    Ok(match (terminal, retry_at) {
        (true, _) => RetryDisposition::Terminal { attempt },
        (false, Some(at)) => RetryDisposition::RetryAt { attempt, at },
        (false, None) => RetryDisposition::Terminal { attempt },
    })
}

async fn mark_session_cancelled(executor: &DbExecutor, session_iri: &str) -> Result<bool, String> {
    let session = session_iri.to_string();
    let state = executor
        .write(move |conn| {
            if crate::core_ontology::ingestion::ingestion_globally_paused(conn).unwrap_or(true) {
                return Ok("deferred".into());
            }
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
    Ok(state != "deferred")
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
    let plain_body = entity
        .properties
        .iter()
        .find(|(predicate, _)| predicate == "foundation:content")
        .and_then(|(_, value)| object_text(value));
    let mut html_body = None;
    for (predicate, value) in &entity.properties {
        if predicate == "foundation:hasStatus" {
            continue;
        }
        if predicate == "foundation:messageHtmlContent" {
            if text_body_is_missing(plain_body.as_deref()) {
                html_body = object_text(value).map(|html| html_to_readable_markdown(&html));
            }
            continue;
        }
        if predicate == "foundation:content"
            && text_body_is_missing(plain_body.as_deref())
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
    if let Some(body) = html_body.filter(|body| !body.trim().is_empty()) {
        lines.push(format!("foundation:contentMarkdown (derived from HTML because text/plain is absent):\n{body}"));
    }
    lines.join("\n")
}

fn object_text(value: &Object) -> Option<String> {
    match value {
        Object::Literal { value, .. } => Some(value.clone()),
        _ => None,
    }
}

fn text_body_is_missing(body: Option<&str>) -> bool {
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
    format!("foundation:{kind}_{}", hex::encode(digest))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn health_retry_is_bounded_and_wakes_on_control_event() {
        let signal = tokio::sync::Notify::new();
        let mut retries = 5;
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(30),
            super::wait_for_health_retry(&signal, &mut retries, "test-worker")
        )
        .await
        .is_err());
        assert_eq!(retries, 5);
        signal.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            super::wait_for_health_retry(&signal, &mut retries, "test-worker"),
        )
        .await
        .unwrap();
        assert_eq!(retries, 0);
        signal.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            super::wait_for_health_retry(&signal, &mut retries, "test-worker"),
        )
        .await
        .unwrap();
        assert_eq!(retries, 0);
    }
    #[test]
    fn worker_transition_contains_only_aggregate_fields() {
        let id = uuid::Uuid::new_v4().to_string();
        for (phase, reason) in [
            ("started", "startup"),
            ("waiting", "pause_confirmed"),
            ("waiting", "control_unavailable"),
            ("waiting", "recovery_failed"),
            ("awakened", "control_changed"),
            ("resumed", "control_allowed"),
        ] {
            let value = super::worker_transition_record(&id, phase, reason);
            let object = value.as_object().unwrap();
            assert_eq!(object.len(), 8);
            assert_eq!(object["worker_id"], id);
            assert_eq!(object["phase"], phase);
            assert_eq!(object["reason"], reason);
            assert_eq!(object["test"], true);
            assert!(!value.to_string().contains("foundation:"));
        }
    }
    #[test]
    fn recovery_waits_for_active_work_and_keeps_concurrent_request() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let request = AtomicBool::new(true);
        assert!(!super::admit_recovery(&request, true));
        assert!(request.load(Ordering::Acquire));
        assert!(super::admit_recovery(&request, false));
        std::thread::scope(|scope| {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let request = &request;
            scope.spawn(move || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                request.store(true, Ordering::Release);
            });
            entered_rx.recv().unwrap();
            release_tx.send(()).unwrap();
        });
        assert!(request.load(Ordering::Acquire));
        assert!(!super::admit_recovery(&request, true));
        assert!(super::admit_recovery(&request, false));
    }
    use super::{
        batch_chunk_ranges, completion_tool, ingestion_tool_definitions,
        is_expired_bearer_token_error, is_terminal_configuration_error,
        process_session_with_config, quiet_window_elapsed, received_at_ms, render_entity_facts,
        retry_backoff_seconds, validate_batch_review, value_literal,
    };
    use crate::core_ontology::ingestion::individuals_of_class;
    use crate::owl::{DbExecutor, Individual, Object};

    #[tokio::test]
    async fn global_pause_listener_preserves_early_wake_and_ignores_unrelated_entities() {
        let app = tauri::test::mock_app();
        let signal = std::sync::Arc::new(tokio::sync::Notify::new());
        let tracked =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::from([
                "test:duplicate".to_string(),
            ])));
        super::install_control_listener(app.handle(), signal.clone(), tracked);
        crate::realtime::emit_entity_changed_internal(
            app.handle(),
            "test:unrelated",
            &["rdf:type".into()],
            1,
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(40), signal.notified())
                .await
                .is_err()
        );
        crate::realtime::emit_entity_changed_internal(
            app.handle(),
            "test:duplicate",
            &["rdf:type".into()],
            2,
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), signal.notified())
            .await
            .unwrap();
        crate::realtime::emit_entity_changed_internal(
            app.handle(),
            "test:control",
            &[crate::core_ontology::ingestion::CONTROL_PAUSED.into()],
            3,
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), signal.notified())
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn import_remains_durable_during_real_ingestion_writes() {
        use crate::ai::{providers::OpenRouterProvider, AiProvider};
        use crate::core_ontology::ingestion::{enqueue_source_item, individuals_of_class};
        use crate::process_automation::agent_runner::AgentConfig;
        use crate::whatsapp_store::{persist_received_messages, IncomingWhatsAppMessage};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut measurements = Vec::new();
        for with_backlog in [false, true, false, true, false, true] {
            let directory = tempfile::tempdir().unwrap();
            let db_path = directory.path().join("ingestion-import.db");
            let mut conn = crate::owl::initialize_db(&db_path).unwrap();
            crate::owl::seed_icon_library(&mut conn);
            crate::core_ontology::ingestion::sync_schema(&mut conn).unwrap();
            for (iri, label) in [
                ("foundation:TestActiveStatus", "Ativo"),
                ("foundation:TestLivingStatus", "Vivo"),
                ("foundation:Pending", "Pending"),
                ("foundation:InProgress", "In Progress"),
                ("foundation:Completed", "Completed"),
                ("foundation:Blocked", "Blocked"),
            ] {
                if Individual::get(&conn, iri).unwrap().is_none() {
                    Individual::new(iri)
                        .assert_without_icon(
                            &mut conn,
                            "foundation:Status",
                            label,
                            "ingestion_test",
                        )
                        .unwrap();
                }
            }
            crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
            if Individual::get(&conn, "foundation:ThisUser")
                .unwrap()
                .is_none()
            {
                Individual::new("foundation:ThisUser")
                    .assert_without_icon(
                        &mut conn,
                        "foundation:Person",
                        "Fixture user",
                        "ingestion_test",
                    )
                    .unwrap();
            }
            if Individual::get(&conn, super::AGENT_IRI).unwrap().is_none() {
                Individual::new(super::AGENT_IRI)
                    .assert_without_icon(
                        &mut conn,
                        "foundation:SoftwareAgent",
                        "Ontologist",
                        "ingestion_test",
                    )
                    .unwrap();
            }
            let source = "foundation:Email_BacklogFixture";
            Individual::new(source)
                .assert_without_icon(&mut conn, "foundation:Message", "Fixture", "ingestion_test")
                .unwrap();
            enqueue_source_item(
                &mut conn,
                "imap_email",
                "backlog-fixture",
                source,
                "fixture-1",
            )
            .unwrap();
            for iri in individuals_of_class(&conn, "foundation:IngestionItem").unwrap() {
                Individual::new(&iri)
                    .add_property(
                        &mut conn,
                        "foundation:ingestionReceivedAt",
                        vec![Object::Literal {
                            value: (chrono::Utc::now() - chrono::Duration::seconds(10))
                                .to_rfc3339(),
                            datatype: Some("xsd:dateTime".into()),
                            language: None,
                        }],
                        "ingestion_test",
                    )
                    .unwrap();
            }
            let session = individuals_of_class(&conn, "foundation:IngestionSession")
                .unwrap()
                .remove(0);
            let executor = DbExecutor::new(conn, db_path);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (arrived_tx, arrived_rx) = tokio::sync::oneshot::channel();
            let (writes_tx, writes_rx) = tokio::sync::oneshot::channel();
            let (finished_writes_tx, finished_writes_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut arrived_tx, mut writes_tx, mut finished_writes_tx, mut release_rx) = (
                    Some(arrived_tx),
                    Some(writes_tx),
                    Some(finished_writes_tx),
                    Some(release_rx),
                );
                for phase in 0..3 {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = vec![0u8; 262144];
                    let _ = socket.read(&mut buf).await.unwrap();
                    if phase == 0 {
                        let _ = arrived_tx.take().unwrap().send(());
                    }
                    let calls = if phase < 2 {
                        let range = if phase == 0 { 0..1 } else { 1..201 };
                        range.map(|n| {
                            let arguments = serde_json::json!({"operations":[{"iri":"foundation:Email_BacklogFixture","property_iri":"foundation:identifier","values":[format!("fixture fact {n}")]}]}).to_string();
                            serde_json::json!({"id":format!("fixture-{n}"),"type":"function","function":{"name":"add_property_values","arguments":arguments}})
                        }).collect::<Vec<_>>()
                    } else {
                        let _ = finished_writes_tx.take().unwrap().send(());
                        let _ = release_rx.take().unwrap().await;
                        let arguments = serde_json::json!({"output_value":{"reviewed_sequences":[1],"items_with_facts":[1],"items_without_facts":[],"no_fact_reasons":[],"attachments_inspected":[],"attachments_unavailable":[]},"message":"done"}).to_string();
                        vec![
                            serde_json::json!({"id":"fixture-complete","type":"function","function":{"name":"ingestion_complete","arguments":arguments}}),
                        ]
                    };
                    let body = serde_json::json!({"model":"fixture","choices":[{"finish_reason":"tool_calls","message":{"content":"","tool_calls":calls}}]}).to_string();
                    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    socket.write_all(response.as_bytes()).await.unwrap();
                    if phase == 1 {
                        let _ = writes_tx.take().unwrap().send(());
                    }
                }
            });
            let config = AgentConfig {
                tool_scope: crate::ai::tool_scope::Scope::legacy(),
                provider: AiProvider::OpenRouter(OpenRouterProvider::with_model(
                    "fixture".into(),
                    format!("http://{address}"),
                    "fixture".into(),
                    vec![],
                    30,
                )),
                model_identifier: "fixture".into(),
                system_prompt: "Fixture".into(),
                max_input_tokens: 32000,
                budget: Default::default(),
            };
            let worker_executor = executor.clone();
            let mut worker = tokio::spawn(async move {
                super::process_session_with_config(None, &worker_executor, &session, config).await
            });
            tokio::select! {
                result = arrived_rx => result.expect("local provider signal"),
                result = &mut worker => panic!("worker ended before provider: {result:?}"),
                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => panic!("worker did not reach provider"),
            }
            writes_rx
                .await
                .expect("provider supplied ontology writes after first completed write");
            let mut finished_writes_rx = Some(finished_writes_rx);
            let (mut worker, mut server, mut release_tx) =
                (Some(worker), Some(server), Some(release_tx));
            if !with_backlog {
                finished_writes_rx
                    .take()
                    .unwrap()
                    .await
                    .expect("worker finished ontology writes");
                release_tx.take().unwrap().send(()).unwrap();
                worker.take().unwrap().await.unwrap().unwrap();
                server.take().unwrap().await.unwrap();
            }
            let messages = (1..=10)
                .map(|index| IncomingWhatsAppMessage {
                    conversation_key: "fixture@s.whatsapp.net".into(),
                    conversation_name: Some("Fixture".into()),
                    message_key: format!("msg-{index}|15551234567@s.whatsapp.net|false"),
                    sender: "15551234567@s.whatsapp.net".into(),
                    sender_identity: "15551234567@s.whatsapp.net".into(),
                    sender_name: Some("Fixture".into()),
                    sender_is_self: false,
                    direction_observed: Some(false),
                    recipient_identity: "self".into(),
                    recipient_name: None,
                    recipient_is_self: true,
                    recipient_is_conversation: false,
                    content: format!("Fixture {index}"),
                    payload_type: "conversation".into(),
                    extraction_status: "available".into(),
                    raw_payload: None,
                    timestamp_seconds: 1_800_000_000 + index,
                    media_type: None,
                    media: None,
                    origin: "history",
                })
                .collect::<Vec<_>>();
            let started = std::time::Instant::now();
            let comments_before = executor
                .read(|conn| {
                    Ok(Individual::get(conn, "foundation:Email_BacklogFixture")
                        .map_err(|e| e.to_string())?
                        .unwrap()
                        .properties
                        .iter()
                        .filter(|(p, _)| p == "foundation:identifier")
                        .count())
                })
                .await
                .unwrap();
            assert_eq!(
                persist_received_messages(&executor, messages.clone())
                    .await
                    .unwrap(),
                10
            );
            let comments_after = executor
                .read(|conn| {
                    Ok(Individual::get(conn, "foundation:Email_BacklogFixture")
                        .map_err(|e| e.to_string())?
                        .unwrap()
                        .properties
                        .iter()
                        .filter(|(p, _)| p == "foundation:identifier")
                        .count())
                })
                .await
                .unwrap();
            if with_backlog {
                assert!(comments_after > comments_before, "ontology writes must progress during import: {comments_before} -> {comments_after}");
            }
            let ack = crate::commands::whatsapp::settle_history_page(
                true,
                || async { Ok(()) },
                || async { Ok(()) },
            )
            .await
            .unwrap();
            assert!(ack);
            let elapsed = started.elapsed();
            assert_eq!(
                persist_received_messages(&executor, messages)
                    .await
                    .unwrap(),
                0
            );
            measurements.push((
                with_backlog,
                elapsed.as_millis(),
                comments_before,
                comments_after,
            ));
            if with_backlog {
                finished_writes_rx
                    .take()
                    .unwrap()
                    .await
                    .expect("worker finished ontology writes");
                release_tx.take().unwrap().send(()).unwrap();
                worker.take().unwrap().await.unwrap().unwrap();
                server.take().unwrap().await.unwrap();
            }
        }
        eprintln!("import durations ms and ontology writes: {measurements:?}");
    }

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
    fn whatsapp_pause_classifies_source_kind_independently_of_type() {
        assert!(super::is_whatsapp_source(
            Some("conversation"),
            Some("whatsapp")
        ));
        assert!(super::is_whatsapp_source(
            Some("status"),
            Some("whatsapp_status")
        ));
        assert!(super::is_whatsapp_source(Some("whatsapp_status"), None));
        assert!(!super::is_whatsapp_source(
            Some("conversation"),
            Some("email")
        ));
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
    async fn pending_whatsapp_media_does_not_block_text_and_releases_same_item_after_file_commit() {
        use crate::core_ontology::ingestion::{
            enqueue_source_item_with_context, individuals_of_class, sync_schema,
        };

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("whatsapp-media-eligibility.db");
        let mut conn = crate::owl::initialize_db(&db_path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        sync_schema(&mut conn).unwrap();
        if crate::core_ontology::status::resolve_active_status(&conn).is_err() {
            Individual::new("foundation:TestActiveStatus")
                .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "ingestion_test")
                .unwrap();
        }
        crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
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
                        "ingestion_test",
                    )
                    .unwrap();
            }
        }

        let conversation_key = "media-text-fixture@s.whatsapp.net";
        let conversation_iri = super::stable_iri("WhatsAppConversation", conversation_key);
        Individual::new(&conversation_iri)
            .assert_without_icon(
                &mut conn,
                "foundation:WhatsAppConversation",
                "Media and text fixture",
                "ingestion_test",
            )
            .unwrap();
        let text_message_iri = "foundation:WhatsAppMessage_text_fixture";
        let media_message_iri = "foundation:WhatsAppMessage_media_fixture";
        for (iri, label, content) in [
            (text_message_iri, "Text message", "text can proceed"),
            (media_message_iri, "Media message", "image caption"),
        ] {
            Individual::new(iri)
                .assert_without_icon(
                    &mut conn,
                    "foundation:WhatsAppMessage",
                    label,
                    "ingestion_test",
                )
                .unwrap();
            Individual::new(iri)
                .add_property(
                    &mut conn,
                    "foundation:whatsappMessageContent",
                    vec![Object::Literal {
                        value: content.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "ingestion_test",
                )
                .unwrap();
        }
        Individual::new(media_message_iri)
            .add_property(
                &mut conn,
                "foundation:whatsappMessageMediaType",
                vec![Object::Literal {
                    value: "image/jpeg".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "ingestion_test",
            )
            .unwrap();
        Individual::new(media_message_iri)
            .add_property(
                &mut conn,
                "foundation:whatsappMessageMediaStatus",
                vec![Object::Literal {
                    value: "retry_pending".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "ingestion_test",
            )
            .unwrap();
        for (iri, stable_key) in [
            (text_message_iri, text_message_iri),
            (media_message_iri, media_message_iri),
        ] {
            enqueue_source_item_with_context(
                &mut conn,
                "whatsapp",
                conversation_key,
                iri,
                stable_key,
                Some((&conversation_iri, "Media and text fixture")),
            )
            .unwrap();
        }
        let session_iri = individuals_of_class(&conn, "foundation:IngestionSession")
            .unwrap()
            .remove(0);
        let item_iris = individuals_of_class(&conn, "foundation:IngestionItem").unwrap();
        let mut text_item_iri = None;
        let mut media_item_iri = None;
        for item_iri in item_iris {
            let item = Individual::get(&conn, &item_iri).unwrap().unwrap();
            let source = super::value_iri(&item, "foundation:ingestionSourceEntity").unwrap();
            if source == text_message_iri {
                text_item_iri = Some(item_iri.clone());
            } else if source == media_message_iri {
                media_item_iri = Some(item_iri.clone());
            }
            Individual::new(&item_iri)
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
        }
        let text_item_iri = text_item_iri.unwrap();
        let media_item_iri = media_item_iri.unwrap();
        drop(conn);

        let executor = DbExecutor::new(
            crate::owl::Connection::open(&db_path).unwrap(),
            db_path.clone(),
        );
        executor
            .write(|conn| {
                crate::core_ontology::whatsapp::set_whatsapp_ingestion_paused(conn, true)?;
                Ok(String::new())
            })
            .await
            .unwrap();
        assert!(!super::pending_sessions(&executor)
            .await
            .unwrap()
            .contains(&session_iri));
        assert!(
            super::freeze_ready_batch(&executor, &session_iri, usize::MAX)
                .await
                .unwrap()
                .is_none()
        );
        let sessions_json = executor
            .write(move |conn| {
                for kind in ["whatsapp_status", "email"] {
                    enqueue_source_item_with_context(
                        conn,
                        kind,
                        "pause-fixture",
                        "foundation:WhatsAppMessage_text_fixture",
                        kind,
                        None,
                    )?;
                }
                for iri in individuals_of_class(conn, "foundation:IngestionItem")? {
                    Individual::new(&iri)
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
                        .map_err(|e| e.to_string())?;
                }
                let sessions = individuals_of_class(conn, "foundation:IngestionSession")?;
                let mut status = String::new();
                let mut email = String::new();
                for iri in sessions {
                    let session = Individual::get(conn, &iri)
                        .map_err(|e| e.to_string())?
                        .unwrap();
                    match super::value_literal(&session, "foundation:ingestionSourceKind")
                        .as_deref()
                    {
                        Some("whatsapp_status") => status = iri,
                        Some("email") => email = iri,
                        _ => {}
                    }
                }
                Ok(serde_json::json!([status, email]).to_string())
            })
            .await
            .unwrap();
        let sessions: Vec<String> = serde_json::from_str(&sessions_json).unwrap();
        let (status_session, email_session) = (&sessions[0], &sessions[1]);
        assert!(!status_session.is_empty() && !email_session.is_empty());
        let (resolve_entered_tx, resolve_entered_rx) = std::sync::mpsc::channel();
        let (resolve_release_tx, resolve_release_rx) = std::sync::mpsc::channel();
        *crate::process_automation::agent_runner::TEST_RESOLUTION_BARRIER
            .lock()
            .unwrap() = Some((resolve_entered_tx, resolve_release_rx));
        let resolve_executor = executor.clone();
        let resolution = tokio::spawn(async move {
            crate::process_automation::agent_runner::resolve_agent_config_without_request_deadline(
                &resolve_executor,
                "test:agent-without-configuration",
            )
            .await
        });
        tokio::task::spawn_blocking(move || resolve_entered_rx.recv().unwrap())
            .await
            .unwrap();
        let (scan_entered_tx, scan_entered_rx) = std::sync::mpsc::channel();
        let (scan_release_tx, scan_release_rx) = std::sync::mpsc::channel();
        *super::TEST_SCAN_ADMISSION.lock().unwrap() = Some((scan_entered_tx, scan_release_rx));
        let scan_executor = executor.clone();
        let admitted_scan =
            tokio::spawn(async move { super::pending_sessions(&scan_executor).await });
        tokio::task::spawn_blocking(move || scan_entered_rx.recv().unwrap())
            .await
            .unwrap();
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(true)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        resolve_release_tx.send(()).unwrap();
        assert!(resolution.await.unwrap().is_err());
        assert!(matches!(
            super::mark_session_failed(&executor, email_session, "config resolution failed")
                .await
                .unwrap(),
            super::RetryDisposition::Deferred
        ));
        scan_release_tx.send(()).unwrap();
        assert!(admitted_scan
            .await
            .unwrap()
            .unwrap()
            .contains(email_session));
        assert!(
            super::freeze_ready_batch(&executor, email_session, usize::MAX)
                .await
                .unwrap()
                .is_none()
        );
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(false)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let pause_executor = executor.clone();
        let pause = tokio::spawn(async move {
            pause_executor
                .write(move |conn| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                        .add_property(
                            conn,
                            crate::core_ontology::ingestion::CONTROL_PAUSED,
                            vec![Object::Boolean(true)],
                            "test",
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(String::new())
                })
                .await
        });
        tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
            .await
            .unwrap();
        let competing_executor = executor.clone();
        let competing_session = email_session.clone();
        let competing = tokio::spawn(async move {
            super::freeze_ready_batch(&competing_executor, &competing_session, usize::MAX).await
        });
        release_tx.send(()).unwrap();
        pause.await.unwrap().unwrap();
        assert!(competing.await.unwrap().unwrap().is_none());
        assert!(super::pending_sessions(&executor).await.unwrap().is_empty());
        assert!(super::recover_processing_sessions(&executor)
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            super::mark_session_failed(&executor, email_session, "config failure")
                .await
                .unwrap(),
            super::RetryDisposition::Deferred
        ));
        assert!(!super::mark_session_cancelled(&executor, email_session)
            .await
            .unwrap());
        let consumed_event = tokio::sync::Notify::new();
        consumed_event.notify_one();
        consumed_event.notified().await;
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(false)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        assert_eq!(
            super::admit_provider(&executor).await,
            super::ProviderAdmission::Allowed
        );
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(true)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        consumed_event.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(1), consumed_event.notified())
            .await
            .unwrap();
        for session in [&session_iri, status_session, email_session] {
            assert!(super::freeze_ready_batch(&executor, session, usize::MAX)
                .await
                .unwrap()
                .is_none());
        }
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(false)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        let ready = super::pending_sessions(&executor).await.unwrap();
        assert!(ready.contains(email_session));
        assert!(!ready.contains(status_session));
        assert!(
            super::freeze_ready_batch(&executor, status_session, usize::MAX)
                .await
                .unwrap()
                .is_none()
        );
        let email_batch = super::freeze_ready_batch(&executor, email_session, usize::MAX)
            .await
            .unwrap()
            .expect("email remains eligible during WhatsApp pause");
        assert_eq!(
            super::admit_provider(&executor).await,
            super::ProviderAdmission::Allowed
        );
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(true)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        assert_eq!(
            super::admit_provider(&executor).await,
            super::ProviderAdmission::Paused
        );
        assert!(matches!(
            super::mark_session_failed(&executor, email_session, "batch failure")
                .await
                .unwrap(),
            super::RetryDisposition::Deferred
        ));
        assert!(!super::mark_session_cancelled(&executor, email_session)
            .await
            .unwrap());
        let provider = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider_address = provider.local_addr().unwrap();
        let blocked = super::run_if_provider_admitted(&executor, async move {
            tokio::net::TcpStream::connect(provider_address)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
        .await
        .unwrap();
        assert!(matches!(
            blocked,
            super::ProviderResult::Deferred(super::ProviderAdmission::Paused)
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), provider.accept())
                .await
                .is_err()
        );
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(false)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        super::TEST_PROVIDER_FAILURE.store(true, std::sync::atomic::Ordering::Release);
        let failed = super::run_if_provider_admitted(&executor, async move {
            tokio::net::TcpStream::connect(provider_address)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
        .await
        .unwrap();
        assert!(matches!(
            failed,
            super::ProviderResult::Deferred(super::ProviderAdmission::Transient)
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), provider.accept())
                .await
                .is_err()
        );
        let retry_signal = tokio::sync::Notify::new();
        let mut retries = 0;
        let scans_before = super::ADMITTED_SCANS.load(std::sync::atomic::Ordering::Relaxed);
        let recoveries_before =
            super::ADMITTED_RECOVERIES.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..5 {
            super::TEST_PROVIDER_FAILURE.store(true, std::sync::atomic::Ordering::Release);
            let denied = super::run_if_provider_admitted(&executor, async move {
                tokio::net::TcpStream::connect(provider_address)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
            .await
            .unwrap();
            assert!(matches!(
                denied,
                super::ProviderResult::Deferred(super::ProviderAdmission::Transient)
            ));
            super::wait_for_health_retry(&retry_signal, &mut retries, "test-worker").await;
            super::recover_processing_sessions(&executor)
                .await
                .unwrap()
                .unwrap();
            assert!(super::pending_sessions(&executor)
                .await
                .unwrap()
                .contains(email_session));
            let retried = super::freeze_ready_batch(&executor, email_session, usize::MAX)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(retried.batch_iri, email_batch.batch_iri);
        }
        assert_eq!(retries, 5);
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(30),
            super::wait_for_health_retry(&retry_signal, &mut retries, "test-worker")
        )
        .await
        .is_err());
        assert_eq!(
            super::ADMITTED_SCANS.load(std::sync::atomic::Ordering::Relaxed) - scans_before,
            5
        );
        assert_eq!(
            super::ADMITTED_RECOVERIES.load(std::sync::atomic::Ordering::Relaxed)
                - recoveries_before,
            5
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), provider.accept())
                .await
                .is_err()
        );
        retry_signal.notify_one();
        super::wait_for_health_retry(&retry_signal, &mut retries, "test-worker").await;
        assert_eq!(retries, 0);
        let (provider_admitted_tx, provider_admitted_rx) = tokio::sync::oneshot::channel();
        let (provider_release_tx, provider_release_rx) = tokio::sync::oneshot::channel();
        let provider_executor = executor.clone();
        let admitted = tokio::spawn(async move {
            super::run_if_provider_admitted(&provider_executor, async move {
                provider_admitted_tx.send(()).unwrap();
                provider_release_rx.await.unwrap();
                tokio::net::TcpStream::connect(provider_address)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
            .await
        });
        provider_admitted_rx.await.unwrap();
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(true)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        provider_release_tx.send(()).unwrap();
        assert!(matches!(
            admitted.await.unwrap().unwrap(),
            super::ProviderResult::Started(())
        ));
        tokio::time::timeout(std::time::Duration::from_secs(1), provider.accept())
            .await
            .unwrap()
            .unwrap();
        executor
            .write(|conn| {
                Individual::new(crate::core_ontology::ingestion::CONTROL_IRI)
                    .add_property(
                        conn,
                        crate::core_ontology::ingestion::CONTROL_PAUSED,
                        vec![Object::Boolean(false)],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        let pending_recovery = std::sync::atomic::AtomicBool::new(true);
        let running = std::sync::Mutex::new(std::collections::HashSet::from([
            "task-a".to_string(),
            "task-b".to_string(),
        ]));
        assert!(matches!(
            super::attempt_recovery(&executor, &pending_recovery, &running).await,
            super::RecoveryAttempt::Busy
        ));
        running.lock().unwrap().remove("task-a");
        assert!(matches!(
            super::attempt_recovery(&executor, &pending_recovery, &running).await,
            super::RecoveryAttempt::Busy
        ));
        running.lock().unwrap().remove("task-b");
        super::TEST_RECOVERY_FAILURE.store(true, std::sync::atomic::Ordering::Release);
        assert!(matches!(
            super::attempt_recovery(&executor, &pending_recovery, &running).await,
            super::RecoveryAttempt::Failed(_)
        ));
        assert!(pending_recovery.load(std::sync::atomic::Ordering::Acquire));
        let recovered = match super::attempt_recovery(&executor, &pending_recovery, &running).await
        {
            super::RecoveryAttempt::Recovered(sessions) => sessions,
            _ => panic!("recovery should run after all tasks drain"),
        };
        assert!(recovered.contains(email_session));
        let resumed_batch = super::freeze_ready_batch(&executor, email_session, usize::MAX)
            .await
            .unwrap()
            .expect("frozen batch resumes");
        assert_eq!(email_batch.batch_iri, resumed_batch.batch_iri);
        // This test simulates a reviewed queue item to exercise media order.
        // The production path must reject the same unverified source.
        assert!(super::complete_batch(&executor, &resumed_batch).await.is_err());
        super::commit_reviewed_batch(&executor, &resumed_batch, |_, _| Ok(())).await.unwrap();
        let status_to_complete = status_session.clone();
        executor
            .write(move |conn| {
                for iri in individuals_of_class(conn, "foundation:IngestionItem")? {
                    let item = Individual::get(conn, &iri)
                        .map_err(|e| e.to_string())?
                        .unwrap();
                    if super::value_iri(&item, "foundation:ingestionSession").as_deref()
                        == Some(&status_to_complete)
                    {
                        Individual::new(&iri)
                            .add_property(
                                conn,
                                "foundation:ingestionItemStatus",
                                vec![super::literal("Completed")],
                                "ingestion_test",
                            )
                            .map_err(|e| e.to_string())?;
                    }
                }
                Ok(String::new())
            })
            .await
            .unwrap();
        executor
            .write(|conn| {
                crate::core_ontology::whatsapp::set_whatsapp_ingestion_paused(conn, false)?;
                Ok(String::new())
            })
            .await
            .unwrap();
        assert_eq!(
            super::pending_sessions(&executor).await.unwrap(),
            vec![session_iri.clone()],
            "ready text keeps the conversation schedulable while media waits"
        );
        let batch = super::freeze_ready_batch(&executor, &session_iri, usize::MAX)
            .await
            .unwrap()
            .expect("pending text should freeze while media is unavailable");
        assert_eq!(batch.item_iris, vec![text_item_iri.clone()]);
        executor
            .write(|conn| {
                crate::core_ontology::whatsapp::set_whatsapp_ingestion_paused(conn, true)?;
                Ok(String::new())
            })
            .await
            .unwrap();
        let media_pending = media_item_iri.clone();
        assert!(!executor
            .read(move |conn| {
                let item = Individual::get(conn, &media_pending)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "media queue item missing".to_string())?;
                super::whatsapp_source_media_is_durable(conn, &item)
            })
            .await
            .unwrap());

        // This test simulates a reviewed queue item to exercise media order.
        // The production path must reject the same unverified source.
        assert!(super::complete_batch(&executor, &batch).await.is_err());
        super::commit_reviewed_batch(&executor, &batch, |_, _| Ok(())).await.unwrap();
        assert!(
            super::freeze_ready_batch(&executor, &session_iri, usize::MAX)
                .await
                .unwrap()
                .is_none()
        );
        executor
            .write(|conn| {
                crate::core_ontology::whatsapp::set_whatsapp_ingestion_paused(conn, false)?;
                Ok(String::new())
            })
            .await
            .unwrap();
        assert!(
            super::pending_sessions(&executor).await.unwrap().is_empty(),
            "media-only pending session must not be selected in a scheduler loop"
        );

        let media_message = media_message_iri.to_string();
        let media_item_for_release = media_item_iri.clone();
        let session_for_release = session_iri.clone();
        let conversation_key_for_release = conversation_key.to_string();
        let conversation_iri_for_release = conversation_iri.clone();
        executor
            .write(move |conn| {
                foundation_core::eavto::with_transaction(conn, |conn| {
                    crate::owl::Class::new("foundation:File")
                        .assert(
                            conn,
                            crate::owl::ClassType::OwlClass,
                            "File",
                            "attach_file",
                            Some("foundation:AbstractContinuant"),
                            "ingestion_test",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new("foundation:File_media_fixture")
                        .assert_without_icon(
                            conn,
                            "foundation:File",
                            "Fixture image",
                            "ingestion_test",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new(&media_message)
                        .add_property(
                            conn,
                            "foundation:whatsappMessageAttachment",
                            vec![Object::Iri("foundation:File_media_fixture".into())],
                            "ingestion_test",
                        )
                        .map_err(|error| error.to_string())?;
                    Individual::new(&media_message)
                        .add_property(
                            conn,
                            "foundation:whatsappMessageMediaStatus",
                            vec![super::literal("downloaded")],
                            "ingestion_test",
                        )
                        .map_err(|error| error.to_string())?;
                    enqueue_source_item_with_context(
                        conn,
                        "whatsapp",
                        &conversation_key_for_release,
                        &media_message,
                        &media_message,
                        Some((&conversation_iri_for_release, "Media and text fixture")),
                    )?;
                    let item = Individual::get(conn, &media_item_for_release)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| "media item identity changed after release".to_string())?;
                    if super::value_literal(&item, "foundation:ingestionItemStatus").as_deref()
                        != Some("Pending")
                    {
                        return Err(
                            "released media item did not remain the same pending item".into()
                        );
                    }
                    let session = Individual::get(conn, &session_for_release)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| "media ingestion session missing".to_string())?;
                    let _ = session;
                    Ok(String::new())
                })
            })
            .await
            .unwrap();

        assert!(executor
            .read(move |conn| {
                let item = Individual::get(conn, &media_item_iri)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "released media item missing".to_string())?;
                super::whatsapp_source_media_is_durable(conn, &item)
            })
            .await
            .unwrap());

        assert_eq!(
            super::pending_sessions(&executor).await.unwrap(),
            vec![session_iri],
            "durable attachment wakes the existing pending item"
        );
        assert_eq!(
            executor
                .read(|conn| individuals_of_class(conn, "foundation:IngestionItem"))
                .await
                .unwrap()
                .len(),
            4,
            "media release must reuse the original queue item"
        );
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

        let executor = DbExecutor::new(
            crate::owl::Connection::open(&db_path).unwrap(),
            db_path.clone(),
        );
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
        assert_eq!(progress["detail"], "Processing source items 1–1");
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
                crate::owl::Class::new("foundation:File")
                    .assert(
                        conn,
                        crate::owl::ClassType::OwlClass,
                        "File",
                        "attach_file",
                        Some("foundation:AbstractContinuant"),
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new("foundation:File_late_media")
                    .assert_without_icon(
                        conn,
                        "foundation:File",
                        "Late media fixture",
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new("foundation:source1")
                    .add_property(
                        conn,
                        "foundation:attachments",
                        vec![Object::Iri("foundation:File_late_media".into())],
                        "ingestion_test",
                    )
                    .map_err(|error| error.to_string())?;
                enqueue_source_item(conn, "fixture", "conversation", "foundation:source1", "one")?;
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

        drop(executor);
        let executor = DbExecutor::new(
            crate::owl::Connection::open(&db_path).unwrap(),
            db_path.clone(),
        );

        let retry_batch = super::freeze_ready_batch(&executor, &session_iri, usize::MAX)
            .await
            .unwrap()
            .expect("failed frozen batch should be retryable");
        assert_eq!(retry_batch.batch_iri, first_batch.batch_iri);
        assert_eq!(retry_batch.upper_bound, first_batch.upper_bound);
        assert_eq!(retry_batch.item_iris, vec![first_item_iri]);
        assert_eq!(retry_batch.item_revisions, first_batch.item_revisions);
        assert_eq!(retry_batch.attachment_iris, first_batch.attachment_iris);
        assert_eq!(retry_batch.prompt, first_batch.prompt);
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

        super::complete_batch(&executor, &retry_batch)
            .await
            .unwrap();
        let item_for_revision_check = retry_batch.item_iris[0].clone();
        let revision_state = executor
            .read(move |conn| {
                let item = Individual::get(conn, &item_for_revision_check)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "recovered item disappeared".to_string())?;
                Ok(serde_json::json!({
                    "status": super::value_literal(&item, "foundation:ingestionItemStatus"),
                    "sequence": super::value_literal(&item, "foundation:ingestionSequence"),
                    "processed": super::value_literal(&item, "foundation:ingestionProcessedRevision"),
                    "current": super::value_literal(&item, "foundation:ingestionContentRevision"),
                }).to_string())
            })
            .await
            .unwrap();
        let revision_state: serde_json::Value = serde_json::from_str(&revision_state).unwrap();
        assert_eq!(revision_state["status"], "Pending");
        assert_eq!(revision_state["sequence"], "3");
        assert_ne!(revision_state["processed"], revision_state["current"]);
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
    fn message_ingestion_uses_text_body_and_excludes_rendering_html() {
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
        let mut email = Individual::new("foundation:Message_fixture");
        email.label = Some("Job alert".into());
        email.properties.extend([
            (
                "foundation:content".into(),
                Object::Literal {
                    value: body,
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            (
                "foundation:messageHtmlContent".into(),
                Object::Literal {
                    value: "<html><script>tracking noise</script></html>".into(),
                    datatype: Some("xsd:string".into()),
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
        assert!(!facts.contains("foundation:messageHtmlContent"));
        assert!(!facts.contains("tracking noise"));
    }

    #[test]
    fn message_ingestion_derives_readable_content_from_html_when_plain_text_is_missing() {
        let mut email = Individual::new("foundation:Message_html_fixture");
        email.label = Some("Opportunity alert".into());
        email.properties.extend([
            (
                "foundation:content".into(),
                Object::Literal {
                    value: " \n ".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            (
                "foundation:messageHtmlContent".into(),
                Object::Literal {
                    value: "<html><head><title>Alert</title><script>tracking()</script></head><body><h1>Senior Researcher</h1><p>Acme · Remote</p><p>Salary: R$ 12,000 per month</p><p>Apply by 30 November 2026</p></body></html>".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
        ]);

        let facts = render_entity_facts(&email);
        assert!(facts.contains("foundation:contentMarkdown (derived from HTML"));
        assert!(facts.contains("Senior Researcher"));
        assert!(facts.contains("Salary: R$ 12,000 per month"));
        assert!(facts.contains("Apply by 30 November 2026"));
        assert!(!facts.contains("tracking()"));
        assert!(!facts.contains("<html>"));
        assert!(!facts.contains("foundation:messageHtmlContent"));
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

        let email_iri = "foundation:Message_IngestionProviderEval";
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
                "foundation:Message",
                "LinkedIn job alert",
                "mail",
                "ingestion_eval",
            )
            .unwrap();
        email
            .add_property(
                &mut conn,
                "rdfs:label",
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
                "foundation:content",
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
                "foundation:messageHtmlContent",
                vec![Object::Literal {
                    value: "<html><script>tracking noise</script>not ingestion input</html>".into(),
                    datatype: Some("xsd:string".into()),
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

#[cfg(test)]
mod verified_tests;
