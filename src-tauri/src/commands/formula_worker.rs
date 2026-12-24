use crate::owl::materialization::{
    emit_progress, MaterializationCorrelation, MaterializationTerminal,
};
use crate::owl::Connection;
use foundation_core::owl::materialization::ComputedPropertyKind;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tauri::{Emitter, Manager, Runtime};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone)]
pub(crate) struct FormulaJobIntent {
    pub(crate) id: String,
    pub(crate) property_iri: String,
    pub(crate) property_label: Option<String>,
    pub(crate) class_iri: String,
    pub(crate) class_label: Option<String>,
    pub(crate) instance_iri: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct NewFormulaRecalcJob {
    pub(crate) id: String,
    pub(crate) property_iri: String,
    pub(crate) property_label: Option<String>,
    pub(crate) class_iri: String,
    pub(crate) class_label: Option<String>,
    pub(crate) instance_iri: Option<String>,
    /// Present only for jobs created by one startup recovery scan. The total is
    /// the exact number of property/instance jobs in that full recovery scan.
    pub(crate) startup_batch_id: Option<String>,
    pub(crate) startup_total_work: Option<usize>,
}

#[derive(Debug)]
pub enum WorkerCommand {
    Enqueue {
        job: NewFormulaRecalcJob,
        generation: u64,
    },
    EnqueueCorrelated {
        job: NewFormulaRecalcJob,
        correlations: Vec<MaterializationCorrelation>,
        barrier_ids: Vec<u64>,
        generation: u64,
    },
    Retry {
        job: NewFormulaRecalcJob,
        generation: u64,
        attempt: u32,
    },
}

mod temporal;

type FormulaJobKey = (String, Option<String>, u64);
const FORMULA_WORKER_CHANNEL_CAPACITY: usize = 1024;
const FORMULA_WORKER_PENDING_CAPACITY: usize = 1024;
const STARTUP_RECALC_PAGE_SIZE: usize = 128;
const STARTUP_REPLAY_PAGE_SIZE: usize = 500;
const FORMULA_RETRY_BASE_DELAY: Duration = Duration::from_millis(250);
const FORMULA_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

fn transient_database_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "unable to open database file",
        "too many open files",
        "database is locked",
        "database is busy",
        "disk i/o error",
        "sqlite_busy",
        "sqlite_locked",
        "sqlite_cantopen",
        "database or disk is full",
        "resource temporarily unavailable",
        "temporal snapshot conflict:",
    ]
    .iter()
    .any(|needle| error.contains(needle))
}

fn retry_delay(attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(7);
    FORMULA_RETRY_BASE_DELAY
        .saturating_mul(1u32 << exponent)
        .min(FORMULA_RETRY_MAX_DELAY)
}

async fn retry_transient_database_operation<T, F, Fut>(
    context: &'static str,
    mut operation: F,
) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let mut attempt = 0u32;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) if transient_database_error(&error) => {
                attempt = attempt.saturating_add(1);
                let delay = retry_delay(attempt);
                crate::diagnostics::log_backend(
                    "warn",
                    &format!(
                        "[FORMULA_WORKER] transient database failure; retrying {context} (attempt={attempt}, delay_ms={}, error={error})",
                        delay.as_millis()
                    ),
                );
                tokio::time::sleep(delay).await;
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Default, Clone)]
struct JobSubscribers {
    correlations: Vec<MaterializationCorrelation>,
    barrier_ids: HashSet<u64>,
    /// A source update arrived while this job was in flight. Re-run once after
    /// the current snapshot is committed so the newer transaction is not lost.
    rerun_requested: bool,
}

pub struct FormulaWorker {
    pub sender: mpsc::Sender<WorkerCommand>,
    pending_commands: Mutex<VecDeque<WorkerCommand>>,
    recovery_requested: AtomicBool,
    waiters: Mutex<HashMap<u64, oneshot::Sender<Result<(), MaterializationTerminal>>>>,
    remaining_jobs: Mutex<HashMap<u64, usize>>,
    next_barrier_id: AtomicU64,
    active_jobs: Mutex<HashSet<FormulaJobKey>>,
    property_generations: Mutex<HashMap<String, u64>>,
    formula_errors: Mutex<HashMap<(String, String), String>>,
    scheduled_jobs: Mutex<HashMap<FormulaJobKey, JobSubscribers>>,
    temporal_wakes: Mutex<HashMap<(String, String), tokio::task::AbortHandle>>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FormulaProgressEvent {
    pub job_id: String,
    pub property_iri: String,
    pub property_label: String,
    pub class_iri: String,
    pub class_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<u32>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_entity_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_update_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_tx: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_batch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_total_work: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_batch_terminal: Option<bool>,
}

fn emit_formula_progress<R: Runtime>(
    app: &tauri::AppHandle<R>,
    event: FormulaProgressEvent,
    correlations: &[MaterializationCorrelation],
) {
    // @story foundation:UserStory_1796447679010
    // @ac foundation:AcceptanceCriterion_1796447697984
    if correlations.is_empty() {
        app.emit("formula-recalc-progress", event).ok();
        return;
    }

    for correlation in correlations {
        let mut correlated_event = event.clone();
        correlated_event.source_entity_iri = correlation.source_entity_iri.clone();
        correlated_event.source_update_id = correlation.source_update_id.clone();
        correlated_event.source_tx = correlation.source_tx;
        app.emit("formula-recalc-progress", correlated_event).ok();
    }
}

fn formula_property_label(job: &NewFormulaRecalcJob) -> String {
    job.property_label
        .as_deref()
        .filter(|label| !label.trim().is_empty())
        .unwrap_or("Campo calculado")
        .to_string()
}

fn emit_formula_terminal<R: Runtime>(
    app: &tauri::AppHandle<R>,
    job: &NewFormulaRecalcJob,
    terminal: &MaterializationTerminal,
    correlations: &[MaterializationCorrelation],
) {
    // @story foundation:UserStory_1796447679010
    // @ac foundation:AcceptanceCriterion_1796577915861
    let (status, error) = match terminal {
        MaterializationTerminal::Failed(error) => ("failed", Some(error.clone())),
        MaterializationTerminal::Cancelled(reason) => ("cancelled", Some(reason.clone())),
    };
    emit_formula_progress(
        app,
        FormulaProgressEvent {
            job_id: job.id.clone(),
            property_iri: job.property_iri.clone(),
            property_label: formula_property_label(job),
            class_iri: job.class_iri.clone(),
            class_label: job.class_label.clone().unwrap_or_default(),
            percent: None,
            status: status.into(),
            error,
            source_entity_iri: job.instance_iri.clone(),
            source_update_id: None,
            source_tx: None,
            startup_batch_id: job.startup_batch_id.clone(),
            startup_total_work: job.startup_total_work,
            startup_batch_terminal: None,
        },
        correlations,
    );
}

fn emit_startup_batch_terminal<R: Runtime>(
    app: &tauri::AppHandle<R>,
    batch_id: &str,
    total_work: usize,
    terminal: Result<(), String>,
) {
    let (status, percent, error) = match terminal {
        Ok(()) => ("completed", Some(100), None),
        Err(error) => ("failed", None, Some(error)),
    };
    emit_formula_progress(
        app,
        FormulaProgressEvent {
            job_id: format!("startup-terminal-{batch_id}"),
            property_iri: "foundation:CalculatedProperty".to_string(),
            property_label: "Campos calculados".to_string(),
            class_iri: String::new(),
            class_label: String::new(),
            percent,
            status: status.to_string(),
            error,
            source_entity_iri: None,
            source_update_id: None,
            source_tx: None,
            startup_batch_id: Some(batch_id.to_string()),
            startup_total_work: Some(total_work),
            startup_batch_terminal: Some(true),
        },
        &[],
    );
}

fn emit_formula_completed<R: Runtime>(
    app: &tauri::AppHandle<R>,
    job: &NewFormulaRecalcJob,
    correlations: &[MaterializationCorrelation],
) {
    emit_formula_progress(
        app,
        FormulaProgressEvent {
            job_id: job.id.clone(),
            property_iri: job.property_iri.clone(),
            property_label: formula_property_label(job),
            class_iri: job.class_iri.clone(),
            class_label: job.class_label.clone().unwrap_or_default(),
            percent: Some(100),
            status: "completed".into(),
            error: None,
            source_entity_iri: job.instance_iri.clone(),
            source_update_id: None,
            source_tx: None,
            startup_batch_id: job.startup_batch_id.clone(),
            startup_total_work: job.startup_total_work,
            startup_batch_terminal: None,
        },
        correlations,
    );
}

impl FormulaWorker {
    pub fn spawn<R: Runtime + 'static>(
        app: tauri::AppHandle<R>,
        executor: crate::owl::DbExecutor,
    ) -> Self {
        let (tx, mut rx) = mpsc::channel::<WorkerCommand>(FORMULA_WORKER_CHANNEL_CAPACITY);

        let supervisor_app = app.clone();
        let worker_task = tauri::async_runtime::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                if let Some(worker) = app.try_state::<FormulaWorker>() {
                    worker.flush_pending_commands();
                    if worker.recovery_requested.swap(false, Ordering::AcqRel) {
                        let recovery_app = app.clone();
                        let recovery_executor = executor.clone();
                        tauri::async_runtime::spawn(async move {
                            match run_startup_recovery_with_retry(
                                &recovery_app,
                                &recovery_executor,
                                None,
                            )
                            .await
                            {
                                Ok(jobs) => crate::diagnostics::log_backend(
                                    "warn",
                                    &format!("[FORMULA_WORKER] bounded queue overflow recovery scan completed; processed {jobs} calculated values"),
                                ),
                                Err(error) => crate::diagnostics::log_backend(
                                    "error",
                                    &format!(
                                        "[FORMULA_WORKER] overflow recovery scan failed: {error}"
                                    ),
                                ),
                            }
                        });
                    }
                }
                let (job, generation, attempt, correlations, barrier_ids) = match cmd {
                    WorkerCommand::Enqueue { job, generation } => {
                        (job, generation, 0, Vec::new(), Vec::new())
                    }
                    WorkerCommand::EnqueueCorrelated {
                        job,
                        correlations,
                        barrier_ids,
                        generation,
                    } => (job, generation, 0, correlations, barrier_ids),
                    WorkerCommand::Retry {
                        job,
                        generation,
                        attempt,
                    } => {
                        let key = (
                            job.property_iri.clone(),
                            job.instance_iri.clone(),
                            generation,
                        );
                        let subscribers = app
                            .try_state::<FormulaWorker>()
                            .map(|worker| {
                                worker
                                    .lock_scheduled_jobs()
                                    .get(&key)
                                    .cloned()
                                    .unwrap_or_default()
                            })
                            .unwrap_or_default();
                        (
                            job,
                            generation,
                            attempt,
                            subscribers.correlations,
                            subscribers.barrier_ids.into_iter().collect(),
                        )
                    }
                };
                let key = (
                    job.property_iri.clone(),
                    job.instance_iri.clone(),
                    generation,
                );
                let Some(worker) = app.try_state::<FormulaWorker>() else {
                    continue;
                };
                worker.register_job(key.clone());
                let result = process_job(
                    &app,
                    &executor,
                    &job,
                    generation,
                    &correlations,
                    &barrier_ids,
                )
                .await;
                if let Err(MaterializationTerminal::Failed(error)) = &result {
                    if transient_database_error(error) {
                        schedule_formula_retry(&app, job, generation, attempt.saturating_add(1));
                        continue;
                    }
                }
                let subscribers = worker.finish_job(&key, result.as_ref().err());
                match result {
                    Ok(()) if subscribers.rerun_requested => {
                        let barriers = subscribers.barrier_ids.iter().copied().collect::<Vec<_>>();
                        if let Err(error) =
                            worker.enqueue(job, subscribers.correlations, barriers.clone())
                        {
                            fail_barriers(&app, &barriers, MaterializationTerminal::Failed(error));
                        }
                    }
                    Ok(()) => {
                        emit_formula_completed(&app, &job, &subscribers.correlations);
                        complete_barrier_jobs(
                            &app,
                            &subscribers.barrier_ids.iter().copied().collect::<Vec<_>>(),
                        );
                    }
                    Err(error) => {
                        emit_formula_terminal(&app, &job, &error, &subscribers.correlations);
                        for correlation in &subscribers.correlations {
                            emit_progress(
                                &app,
                                correlation,
                                "calculated-properties",
                                if matches!(error, MaterializationTerminal::Cancelled(_)) {
                                    "cancelled"
                                } else {
                                    "failed"
                                },
                                job.instance_iri.as_deref().unwrap_or(""),
                                Some(&job.property_iri),
                                None,
                                None,
                                Some(&error.to_string()),
                            );
                        }
                        app.emit(
                            "formula-recalc-error",
                            serde_json::json!({"jobId": job.id, "propertyIri": job.property_iri, "error": error.to_string()}),
                        ).ok();
                        fail_barriers(
                            &app,
                            &subscribers.barrier_ids.iter().copied().collect::<Vec<_>>(),
                            error,
                        );
                    }
                }
            }
        });
        tauri::async_runtime::spawn(supervise_worker(supervisor_app, worker_task));

        FormulaWorker {
            sender: tx,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        }
    }

    fn register_job(&self, key: FormulaJobKey) {
        self.active_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key);
    }

    fn finish_job(
        &self,
        key: &FormulaJobKey,
        error: Option<&MaterializationTerminal>,
    ) -> JobSubscribers {
        self.active_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
        let subscribers = self
            .scheduled_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key)
            .unwrap_or_default();
        if let Some(message) = error.map(ToString::to_string) {
            if let Some(instance) = key.1.as_ref() {
                self.formula_errors
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert((instance.clone(), key.0.clone()), message);
            }
        } else if let Some(instance) = key.1.as_ref() {
            self.formula_errors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&(instance.clone(), key.0.clone()));
        }
        subscribers
    }

    fn lock_scheduled_jobs(&self) -> MutexGuard<'_, HashMap<FormulaJobKey, JobSubscribers>> {
        match self.scheduled_jobs.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let guard = poisoned.into_inner();
                self.scheduled_jobs.clear_poison();
                crate::diagnostics::log_backend(
                    "warn",
                    "[FORMULA_WORKER] recovered poisoned scheduled-job state; retained jobs and barriers remain available for retry",
                );
                guard
            }
        }
    }

    pub fn enqueue(
        &self,
        job: NewFormulaRecalcJob,
        correlations: Vec<MaterializationCorrelation>,
        barrier_ids: Vec<u64>,
    ) -> Result<(), String> {
        self.enqueue_with_permit(job, correlations, barrier_ids, None)
    }

    async fn enqueue_waiting_for_capacity(
        &self,
        job: NewFormulaRecalcJob,
        correlations: Vec<MaterializationCorrelation>,
        barrier_ids: Vec<u64>,
    ) -> Result<(), String> {
        let permit = self
            .sender
            .reserve()
            .await
            .map_err(|error| error.to_string())?;
        self.enqueue_with_permit(job, correlations, barrier_ids, Some(permit))
    }

    fn enqueue_with_permit(
        &self,
        job: NewFormulaRecalcJob,
        correlations: Vec<MaterializationCorrelation>,
        barrier_ids: Vec<u64>,
        permit: Option<mpsc::Permit<'_, WorkerCommand>>,
    ) -> Result<(), String> {
        let generation = *self
            .property_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(job.property_iri.clone())
            .or_insert(0);
        let key = (
            job.property_iri.clone(),
            job.instance_iri.clone(),
            generation,
        );
        let is_active = self
            .active_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&key);
        let mut scheduled = self.lock_scheduled_jobs();
        if let Some(subscribers) = scheduled.get_mut(&key) {
            // A queued job has not taken its snapshot yet, so one execution
            // will already observe the newest facts. Only an in-flight job
            // needs a rerun to cover changes that arrived during evaluation.
            subscribers.rerun_requested |= is_active;
            for correlation in &correlations {
                if !subscribers.correlations.contains(correlation) {
                    subscribers.correlations.push(correlation.clone());
                }
            }
            let mut duplicate_barriers = Vec::new();
            for barrier_id in barrier_ids {
                if !subscribers.barrier_ids.insert(barrier_id) {
                    duplicate_barriers.push(barrier_id);
                }
            }
            drop(scheduled);
            for barrier_id in duplicate_barriers {
                self.complete_duplicate_barrier_job(barrier_id);
            }
            return Ok(());
        }
        let mut subscribers = JobSubscribers::default();
        subscribers.correlations = correlations.clone();
        subscribers.barrier_ids.extend(barrier_ids.iter().copied());
        scheduled.insert(key.clone(), subscribers);
        drop(scheduled);
        let command = if barrier_ids.is_empty() && correlations.is_empty() {
            WorkerCommand::Enqueue { job, generation }
        } else {
            WorkerCommand::EnqueueCorrelated {
                job,
                correlations,
                barrier_ids,
                generation,
            }
        };
        match permit {
            Some(permit) => {
                permit.send(command);
            }
            None => match self.sender.try_send(command) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(command)) => {
                    let mut pending = self
                        .pending_commands
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if pending.len() < FORMULA_WORKER_PENDING_CAPACITY {
                        pending.push_back(command);
                    } else {
                        self.scheduled_jobs
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(&key);
                        // Never grow an unbounded in-memory queue. The durable
                        // ontology remains authoritative; request a class-wide
                        // recovery scan so dropped derived work is replayed.
                        self.recovery_requested.store(true, Ordering::Release);
                        return Err("formula queue reached its bounded capacity; a recovery scan was scheduled".into());
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_command)) => {
                    self.scheduled_jobs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&key);
                    return Err("formula worker channel is closed".to_string());
                }
            },
        }
        Ok(())
    }

    /// Move deferred, deduplicated jobs into the bounded channel whenever the
    /// consumer frees capacity. A full channel must defer work, not fail the
    /// calculated-property barrier that owns it.
    fn flush_pending_commands(&self) {
        let mut pending = self
            .pending_commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Some(command) = pending.pop_front() {
            match self.sender.try_send(command) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(command)) => {
                    pending.push_front(command);
                    break;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => break,
            }
        }
    }

    pub fn cancel_property(&self, property_iri: &str) {
        let mut generations = self
            .property_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *generations.entry(property_iri.to_string()).or_insert(0) += 1;
        drop(generations);
        self.temporal_wakes.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(prop, _), task| {
                if prop == property_iri {
                    task.abort();
                    return false;
                }
                true
            });
    }

    fn is_generation_current(&self, property_iri: &str, generation: u64) -> bool {
        self.property_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(property_iri)
            .copied()
            .unwrap_or(0)
            == generation
    }

    fn complete_duplicate_barrier_job(&self, barrier_id: u64) {
        let done = {
            let mut remaining = self
                .remaining_jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match remaining.get_mut(&barrier_id) {
                Some(count) => {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        remaining.remove(&barrier_id);
                        true
                    } else {
                        false
                    }
                }
                None => false,
            }
        };
        if done {
            if let Some(waiter) = self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&barrier_id)
            {
                let _ = waiter.send(Ok(()));
            }
        }
    }

    pub fn formula_error(&self, instance_iri: &str, property_iri: &str) -> Option<String> {
        self.formula_errors
            .lock()
            .ok()?
            .get(&(instance_iri.to_string(), property_iri.to_string()))
            .cloned()
    }

    /// Queue every calculated property of `instance_iri`'s class and wait until
    /// they have all been recomputed.
    ///
    /// This is what lets a caller read a derived value and know it reflects the
    /// writes that just happened. Without it, a total computed from a value written
    /// a moment ago is read stale, and nothing about the read says so.
    pub async fn await_drained<R: Runtime>(
        app: &tauri::AppHandle<R>,
        executor: &crate::owl::DbExecutor,
        instance_iri: &str,
        mut correlation: MaterializationCorrelation,
    ) -> Result<(), MaterializationTerminal> {
        let Some(worker) = app.try_state::<FormulaWorker>() else {
            return Err(MaterializationTerminal::Failed(
                "formula worker is unavailable during materialization barrier".to_string(),
            ));
        };

        correlation.source_tx = Some(executor.current_snapshot_tx().await.map_err(|error| {
            MaterializationTerminal::Failed(format!(
                "failed to capture formula source revision: {}",
                error
            ))
        })?);

        let iri = instance_iri.to_string();
        let jobs = create_class_calculated_recalc_jobs(executor, &iri)
            .await
            .map_err(|error| {
                MaterializationTerminal::Failed(format!(
                    "failed to create formula recalculation jobs: {}",
                    error
                ))
            })?;

        // Nothing derived on this class: already settled, by definition.
        if jobs.is_empty() {
            emit_progress(
                app,
                &correlation,
                "calculated-properties",
                "completed",
                instance_iri,
                None,
                Some(0),
                Some(0),
                None,
            );
            return Ok(());
        }

        let (tx, rx) = oneshot::channel::<Result<(), MaterializationTerminal>>();
        let barrier_id = worker.next_barrier_id.fetch_add(1, Ordering::AcqRel);
        worker
            .waiters
            .lock()
            .map_err(|error| MaterializationTerminal::Failed(error.to_string()))?
            .insert(barrier_id, tx);
        worker
            .remaining_jobs
            .lock()
            .map_err(|error| MaterializationTerminal::Failed(error.to_string()))?
            .insert(barrier_id, jobs.len());
        emit_progress(
            app,
            &correlation,
            "calculated-properties",
            "running",
            instance_iri,
            None,
            Some(0),
            Some(jobs.len()),
            None,
        );

        for job in jobs {
            if let Err(error) = worker
                .enqueue_waiting_for_capacity(job, vec![correlation.clone()], vec![barrier_id])
                .await
            {
                let terminal = MaterializationTerminal::Failed(format!(
                    "formula_worker enqueue failed for {}: {}",
                    instance_iri, error
                ));
                fail_barriers(app, &[barrier_id], terminal.clone());
                return Err(terminal);
            }
        }

        match rx.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(MaterializationTerminal::Failed(format!(
                "formula worker stopped before calculating properties of {}",
                instance_iri
            ))),
        }
    }
}

fn schedule_formula_retry<R: Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    job: NewFormulaRecalcJob,
    generation: u64,
    attempt: u32,
) {
    let key = (
        job.property_iri.clone(),
        job.instance_iri.clone(),
        generation,
    );
    let Some(worker) = app.try_state::<FormulaWorker>() else {
        return;
    };
    if !worker.lock_scheduled_jobs().contains_key(&key) {
        return;
    }
    let delay = retry_delay(attempt);
    crate::diagnostics::log_backend(
        "warn",
        &format!(
            "[FORMULA_WORKER] retaining calculated-field job for retry (job_id={}, property={}, attempt={}, delay_ms={})",
            job.id, job.property_iri, attempt, delay.as_millis()
        ),
    );
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        let Some(worker) = app.try_state::<FormulaWorker>() else {
            return;
        };
        if !worker.lock_scheduled_jobs().contains_key(&key) {
            return;
        }
        let sender = worker.sender.clone();
        if let Err(error) = sender
            .send(WorkerCommand::Retry {
                job: job.clone(),
                generation,
                attempt,
            })
            .await
        {
            crate::diagnostics::log_backend(
                "error",
                &format!(
                    "[FORMULA_WORKER] retry channel closed for retained job {}: {error}",
                    job.id
                ),
            );
            if let Some(worker) = app.try_state::<FormulaWorker>() {
                let subscribers = worker.finish_job(
                    &key,
                    Some(&MaterializationTerminal::Failed(error.to_string())),
                );
                fail_barriers(
                    &app,
                    &subscribers.barrier_ids.iter().copied().collect::<Vec<_>>(),
                    MaterializationTerminal::Failed(
                        "formula worker stopped before retrying a retained job".into(),
                    ),
                );
            }
        }
    });
}

fn complete_barrier_jobs<R: Runtime>(app: &tauri::AppHandle<R>, barrier_ids: &[u64]) {
    let Some(worker) = app.try_state::<FormulaWorker>() else {
        return;
    };
    let mut completed = Vec::new();
    let mut remaining = worker
        .remaining_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for barrier_id in barrier_ids {
        if let Some(count) = remaining.get_mut(barrier_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                remaining.remove(barrier_id);
                completed.push(*barrier_id);
            }
        }
    }
    let mut waiters = worker
        .waiters
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for barrier_id in completed {
        if let Some(sender) = waiters.remove(&barrier_id) {
            let _ = sender.send(Ok(()));
        }
    }
}

fn register_barrier_jobs<R: Runtime>(
    app: &tauri::AppHandle<R>,
    barrier_ids: &[u64],
    count: usize,
) -> Result<(), String> {
    if count == 0 || barrier_ids.is_empty() {
        return Ok(());
    }
    let Some(worker) = app.try_state::<FormulaWorker>() else {
        return Err(
            "formula worker state disappeared while registering dependent work".to_string(),
        );
    };
    let mut remaining = worker
        .remaining_jobs
        .lock()
        .map_err(|error| format!("formula barrier lock failed: {}", error))?;
    for barrier_id in barrier_ids {
        let count_for_barrier = remaining.get_mut(barrier_id).ok_or_else(|| {
            format!(
                "formula barrier {} disappeared before dependent work was registered",
                barrier_id
            )
        })?;
        *count_for_barrier += count;
    }
    Ok(())
}

fn fail_barriers<R: Runtime>(
    app: &tauri::AppHandle<R>,
    barrier_ids: &[u64],
    terminal: MaterializationTerminal,
) {
    let Some(worker) = app.try_state::<FormulaWorker>() else {
        return;
    };
    let mut senders = Vec::new();
    let mut waiters = worker
        .waiters
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut remaining = worker
        .remaining_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for barrier_id in barrier_ids {
        remaining.remove(barrier_id);
        if let Some(sender) = waiters.remove(barrier_id) {
            senders.push(sender);
        }
    }
    for sender in senders {
        let _ = sender.send(Err(terminal.clone()));
    }
}

fn fail_all_waiters<R: Runtime>(app: &tauri::AppHandle<R>, terminal: MaterializationTerminal) {
    let Some(worker) = app.try_state::<FormulaWorker>() else {
        return;
    };
    if let Ok(mut remaining) = worker.remaining_jobs.lock() {
        remaining.clear();
    }
    let mut waiters = worker
        .waiters
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let senders = waiters
        .drain()
        .map(|(_, sender)| sender)
        .collect::<Vec<_>>();
    for sender in senders {
        let _ = sender.send(Err(terminal.clone()));
    }
}

async fn supervise_worker<R: Runtime>(
    app: tauri::AppHandle<R>,
    worker_task: tauri::async_runtime::JoinHandle<()>,
) {
    let failure = match worker_task.await {
        Err(error) => format!("formula worker terminated unexpectedly: {}", error),
        Ok(()) => "formula worker command channel closed".to_string(),
    };
    fail_all_waiters(&app, MaterializationTerminal::Failed(failure.clone()));
}

const COUNT_REPLAY_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);
const COUNT_REPLAY_MAX_TRANSACTIONS: usize = 500;
const COUNT_REPLAY_MAX_GROUPS_PER_TX: usize = 20_000;

fn count_aggregation_source(
    conn: &Connection,
    property_iri: &str,
) -> Option<(String, Vec<String>)> {
    let aggregation =
        crate::owl::query_by_entity_predicate(conn, property_iri, "foundation:aggregation")
            .ok()?
            .triples
            .into_iter()
            .max_by_key(|triple| triple.tx)?
            .object
            .as_literal()?;
    let call = foundation_core::owl::aggregation::parse_aggregation_call(&aggregation).ok()?;
    (call.temporal.is_none() && call.func == foundation_core::owl::aggregation::AggregationFunc::Count).then_some((
        call.source_prop,
        call.filters
            .into_iter()
            .map(|filter| filter.property_iri)
            .collect(),
    ))
}

fn calculated_checkpoint_iri(instance_iri: &str, property_iri: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(instance_iri.as_bytes());
    hash.update([0]);
    hash.update(property_iri.as_bytes());
    format!(
        "foundation:CalculatedPropertyCheckpoint_{}",
        hex::encode(hash.finalize())
    )
}

fn checkpoint_identity(
    checkpoint_iri: &str,
    instance_iri: &str,
    property_iri: &str,
) -> Vec<crate::owl::Triple> {
    use crate::owl::{Object, Triple};
    vec![
        Triple::new(
            checkpoint_iri,
            "rdf:type",
            Object::Iri("foundation:CalculatedPropertyCheckpoint".into()),
        ),
        Triple::new(
            checkpoint_iri,
            "rdfs:label",
            Object::Literal {
                value: "Calculated property checkpoint".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        ),
        Triple::new(
            checkpoint_iri,
            "foundation:checkpointForInstance",
            Object::Iri(instance_iri.into()),
        ),
        Triple::new(
            checkpoint_iri,
            "foundation:checkpointForProperty",
            Object::Iri(property_iri.into()),
        ),
    ]
}

fn current_integer(conn: &Connection, subject: &str, predicate: &str) -> Option<i64> {
    crate::owl::query_by_entity_predicate(conn, subject, predicate)
        .ok()?
        .triples
        .into_iter()
        .max_by_key(|triple| triple.tx)?
        .object
        .as_literal()?
        .parse()
        .ok()
}

fn latest_current_tx(conn: &Connection, subject: &str, predicate: &str) -> Option<i64> {
    crate::owl::query_by_entity_predicate(conn, subject, predicate)
        .ok()?
        .triples
        .into_iter()
        .map(|triple| triple.tx)
        .max()
}

fn count_configuration_tx(
    conn: &Connection,
    instance_iri: &str,
    property_iri: &str,
    source_prop: &str,
) -> Option<i64> {
    [
        latest_current_tx(conn, property_iri, "foundation:aggregation"),
        latest_current_tx(conn, source_prop, "rdfs:domain"),
        latest_current_tx(conn, instance_iri, "rdf:type"),
    ]
    .into_iter()
    .flatten()
    .max()
}

fn is_inverse_count_navigation(conn: &Connection, instance_iri: &str, source_prop: &str) -> bool {
    let domain = crate::owl::query_by_entity_predicate(conn, source_prop, "rdfs:domain")
        .ok()
        .and_then(|result| result.triples.into_iter().max_by_key(|triple| triple.tx))
        .and_then(|triple| triple.object.as_iri().map(str::to_owned));
    let types = crate::owl::query_by_entity_predicate(conn, instance_iri, "rdf:type")
        .ok()
        .map(|result| {
            result
                .triples
                .into_iter()
                .filter_map(|triple| triple.object.as_iri().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    domain.is_some_and(|domain| !types.iter().any(|kind| kind == &domain))
}

#[cfg(test)]
fn count_relation_delta(
    transactions: &[crate::owl::PredicateReplayTransaction],
    source_prop: &str,
    instance_iri: &str,
    inverse: bool,
) -> i64 {
    transactions
        .iter()
        .flat_map(|transaction| transaction.changes.iter())
        .filter(|change| change.predicate == source_prop)
        .map(|change| {
            let (added, removed): (i64, i64) = if inverse {
                (
                    change
                        .added
                        .iter()
                        .filter(|value| value.as_iri() == Some(instance_iri))
                        .count() as i64,
                    change
                        .removed
                        .iter()
                        .filter(|value| value.as_iri() == Some(instance_iri))
                        .count() as i64,
                )
            } else if change.subject == instance_iri {
                (
                    change
                        .added
                        .iter()
                        // The full COUNT query counts any non-null EAVTO `object`
                        // column. IRI and blank-node objects populate that column;
                        // literals and numeric values do not.
                        .filter(|value| {
                            value.as_iri().is_some()
                                || matches!(value, crate::owl::Object::Blank(_))
                        })
                        .count() as i64,
                    change
                        .removed
                        .iter()
                        .filter(|value| {
                            value.as_iri().is_some()
                                || matches!(value, crate::owl::Object::Blank(_))
                        })
                        .count() as i64,
                )
            } else {
                (0, 0)
            };
            added - removed
        })
        .sum()
}

fn count_transaction_delta(
    conn: &Connection,
    owner_iri: &str,
    property_iri: &str,
    source_prop: &str,
    filter_props: &[String],
    inverse: bool,
    transaction: &crate::owl::PredicateReplayTransaction,
) -> Result<i64, String> {
    let tx = transaction.tx;
    let mut candidates = HashSet::new();
    for change in &transaction.changes {
        if filter_props.contains(&change.predicate) {
            candidates.insert(change.subject.clone());
        }
        if change.predicate == source_prop {
            if inverse {
                if change
                    .added
                    .iter()
                    .chain(&change.removed)
                    .any(|value| value.as_iri() == Some(owner_iri))
                {
                    candidates.insert(change.subject.clone());
                }
            } else if change.subject == owner_iri {
                candidates.extend(
                    change
                        .added
                        .iter()
                        .chain(&change.removed)
                        .filter_map(|value| value.as_iri().map(str::to_owned)),
                );
            }
        }
    }
    let mut delta = 0;
    for candidate in candidates {
        let before = tx > 0
            && foundation_core::owl::aggregation::aggregation_count_candidate_eligible_as_of(
                conn,
                owner_iri,
                property_iri,
                &candidate,
                tx - 1,
            )?;
        let after = foundation_core::owl::aggregation::aggregation_count_candidate_eligible_as_of(
            conn,
            owner_iri,
            property_iri,
            &candidate,
            tx,
        )?;
        delta += (if after { 1 } else { 0 }) - (if before { 1 } else { 0 });
    }
    Ok(delta)
}

#[cfg(test)]
mod incremental_count_tests {
    use super::*;
    use foundation_core::eavto::{
        query::{PredicateReplayTransaction, PredicateValueDelta},
        Object,
    };

    #[test]
    fn filter_data_changes_do_not_invalidate_count_definition_checkpoint() {
        let conn = foundation_core::eavto::test_helpers::setup_test_db();
        conn.execute(
            "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
            [],
        )
        .unwrap();
        let definition_tx = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted,is_current) VALUES ('p:count','foundation:aggregation',?1,'literal','xsd:string',1,?2,0,0,1)",
            rusqlite::params![r#"CONTAR({{p:hasItem}}) FILTER {"filters":[{"propertyIri":"p:status","operator":"eq","value":"active"}]}"#, definition_tx],
        ).unwrap();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object,object_type,object_datatype,origin_id,tx,created_at,retracted,is_current) VALUES ('p:hasItem','rdfs:domain','p:Parent','iri','xsd:string',1,?1,0,0,1)",
            [definition_tx],
        ).unwrap();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object,object_type,object_datatype,origin_id,tx,created_at,retracted,is_current) VALUES ('inst:parent','rdf:type','p:Parent','iri','xsd:string',1,?1,0,0,1)",
            [definition_tx],
        ).unwrap();
        conn.execute(
            "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
            [],
        )
        .unwrap();
        let filter_change_tx = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted,is_current) VALUES ('inst:item','p:status','active','literal','xsd:string',1,?1,0,0,1)",
            [filter_change_tx],
        ).unwrap();

        assert!(filter_change_tx > definition_tx);
        assert_eq!(
            count_configuration_tx(&conn, "inst:parent", "p:count", "p:hasItem"),
            Some(definition_tx)
        );
    }

    fn transaction(
        added: Vec<Object>,
        removed: Vec<Object>,
        subject: &str,
    ) -> PredicateReplayTransaction {
        PredicateReplayTransaction {
            tx: 1,
            changes: vec![PredicateValueDelta {
                subject: subject.into(),
                predicate: "test:related".into(),
                added,
                removed,
            }],
        }
    }

    #[test]
    fn count_deltas_cover_forward_and_inverse_additions_and_removals() {
        let forward = transaction(
            vec![Object::Iri("test:a".into()), Object::Iri("test:b".into())],
            vec![Object::Iri("test:c".into())],
            "test:owner",
        );
        assert_eq!(
            count_relation_delta(&[forward], "test:related", "test:owner", false),
            1
        );

        let inverse = transaction(
            vec![Object::Iri("test:owner".into())],
            vec![
                Object::Iri("test:owner".into()),
                Object::Iri("test:other".into()),
            ],
            "test:related-subject",
        );
        assert_eq!(
            count_relation_delta(&[inverse], "test:related", "test:owner", true),
            0
        );
    }

    #[test]
    fn conditional_count_filter_change_applies_one_signed_delta() {
        let conn = foundation_core::eavto::test_helpers::setup_test_db();
        conn.execute(
            "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
            [],
        )
        .unwrap();
        let before_tx = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('p:count','foundation:aggregation',?1,'literal','xsd:string',1,?2,0,0)",
            rusqlite::params![r#"CONTAR({{p:hasItem}}) FILTER {"filters":[{"propertyIri":"p:status","operator":"eq","value":"active"}]}"#, before_tx],
        ).unwrap();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('inst:parent','p:hasItem','inst:item','iri','xsd:string',1,?1,0,0)",
            [before_tx],
        ).unwrap();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('inst:item','p:status','active','literal','xsd:string',1,?1,0,0)",
            [before_tx],
        ).unwrap();
        conn.execute(
            "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
            [],
        )
        .unwrap();
        let after_tx = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('inst:item','p:status','inactive','literal','xsd:string',1,?1,0,0)",
            [after_tx],
        ).unwrap();
        let delta = PredicateReplayTransaction {
            tx: after_tx,
            changes: vec![PredicateValueDelta {
                subject: "inst:item".into(),
                predicate: "p:status".into(),
                added: vec![Object::Literal {
                    value: "inactive".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                removed: vec![Object::Literal {
                    value: "active".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
            }],
        };
        assert_eq!(
            count_transaction_delta(
                &conn,
                "inst:parent",
                "p:count",
                "p:hasItem",
                &["p:status".into()],
                false,
                &delta
            )
            .unwrap(),
            -1
        );
    }

    #[test]
    fn conditional_count_source_additions_only_count_eligible_candidates_once() {
        let conn = foundation_core::eavto::test_helpers::setup_test_db();
        conn.execute(
            "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
            [],
        )
        .unwrap();
        let tx1 = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('p:count','foundation:aggregation',?1,'literal','xsd:string',1,?2,0,0)",
            rusqlite::params![r#"CONTAR({{p:hasItem}}) FILTER {"filters":[{"propertyIri":"p:status","operator":"eq","value":"active"}]}"#, tx1],
        ).unwrap();
        conn.execute(
            "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
            [],
        )
        .unwrap();
        let tx2 = conn.last_insert_rowid();
        conn.execute("INSERT INTO triples (subject,predicate,object,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('inst:parent','p:hasItem','inst:inactive','iri','xsd:string',1,?1,0,0)", [tx2]).unwrap();
        conn.execute("INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('inst:inactive','p:status','inactive','literal','xsd:string',1,?1,0,0)", [tx2]).unwrap();
        let inactive_added = PredicateReplayTransaction {
            tx: tx2,
            changes: vec![
                PredicateValueDelta {
                    subject: "inst:parent".into(),
                    predicate: "p:hasItem".into(),
                    added: vec![Object::Iri("inst:inactive".into())],
                    removed: vec![],
                },
                PredicateValueDelta {
                    subject: "inst:inactive".into(),
                    predicate: "p:status".into(),
                    added: vec![Object::Literal {
                        value: "inactive".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    removed: vec![],
                },
            ],
        };
        assert_eq!(
            count_transaction_delta(
                &conn,
                "inst:parent",
                "p:count",
                "p:hasItem",
                &["p:status".into()],
                false,
                &inactive_added
            )
            .unwrap(),
            0
        );

        conn.execute(
            "INSERT INTO transactions (origin, created_at) VALUES ('test', 0)",
            [],
        )
        .unwrap();
        let tx3 = conn.last_insert_rowid();
        conn.execute("INSERT INTO triples (subject,predicate,object,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('inst:parent','p:hasItem','inst:active','iri','xsd:string',1,?1,0,0)", [tx3]).unwrap();
        conn.execute("INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,origin_id,tx,created_at,retracted) VALUES ('inst:active','p:status','active','literal','xsd:string',1,?1,0,0)", [tx3]).unwrap();
        let active_added = PredicateReplayTransaction {
            tx: tx3,
            changes: vec![
                PredicateValueDelta {
                    subject: "inst:parent".into(),
                    predicate: "p:hasItem".into(),
                    added: vec![Object::Iri("inst:active".into())],
                    removed: vec![],
                },
                PredicateValueDelta {
                    subject: "inst:active".into(),
                    predicate: "p:status".into(),
                    added: vec![Object::Literal {
                        value: "active".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    removed: vec![],
                },
            ],
        };
        assert_eq!(
            count_transaction_delta(
                &conn,
                "inst:parent",
                "p:count",
                "p:hasItem",
                &["p:status".into()],
                false,
                &active_added
            )
            .unwrap(),
            1
        );
        let predicates = vec!["p:hasItem".to_string(), "p:status".to_string()];
        let first = foundation_core::owl::replay_predicate_value_deltas(
            &conn,
            &predicates,
            tx2,
            Some(tx3),
            10,
            COUNT_REPLAY_MAX_GROUPS_PER_TX,
        )
        .unwrap();
        assert_eq!(
            first
                .transactions
                .iter()
                .map(|transaction| transaction.tx)
                .collect::<Vec<_>>(),
            vec![tx3]
        );
        let retry = foundation_core::owl::replay_predicate_value_deltas(
            &conn,
            &predicates,
            first.processed_through_tx,
            Some(first.snapshot_tx),
            10,
            COUNT_REPLAY_MAX_GROUPS_PER_TX,
        )
        .unwrap();
        assert!(
            retry.transactions.is_empty(),
            "the persisted exclusive watermark must prevent replaying the same transaction"
        );
    }
}

async fn persist_count_checkpoint(
    executor: &crate::owl::DbExecutor,
    instance_iri: &str,
    property_iri: &str,
    checkpoint_iri: &str,
    value: i64,
    processed_through_tx: i64,
) -> Result<(), MaterializationTerminal> {
    foundation_core::owl::materialization::write_computed_property_and_watermark(
        executor,
        instance_iri.to_string(),
        property_iri.to_string(),
        value,
        checkpoint_iri.to_string(),
        "foundation:processedThroughTx".into(),
        processed_through_tx,
        checkpoint_identity(checkpoint_iri, instance_iri, property_iri),
        ComputedPropertyKind::Aggregation,
        "foundation:formula".into(),
        "foundation:aggregation".into(),
    )
    .await
    .map(|_| ())
    .map_err(MaterializationTerminal::Failed)
}

async fn update_incremental_count(
    executor: &crate::owl::DbExecutor,
    instance_iri: &str,
    property_iri: &str,
    source_prop: &str,
    filter_props: &[String],
) -> Result<i64, MaterializationTerminal> {
    let checkpoint = calculated_checkpoint_iri(instance_iri, property_iri);
    let state_iri = checkpoint.clone();
    let output_iri = instance_iri.to_string();
    let output_property = property_iri.to_string();
    let aggregation_owner = property_iri.to_string();
    let source_owner = source_prop.to_string();
    let instance_owner = instance_iri.to_string();
    let existing = executor
        .read(move |conn| {
            Ok((
                current_integer(conn, &state_iri, "foundation:processedThroughTx"),
                current_integer(conn, &output_iri, &output_property),
                count_configuration_tx(conn, &instance_owner, &aggregation_owner, &source_owner),
            ))
        })
        .await
        .map_err(|error| MaterializationTerminal::Failed(error.to_string()))?;

    let (mut value, mut processed_through_tx) = match (existing.0, existing.1, existing.2) {
        (Some(watermark), Some(value), Some(metadata_tx))
            if watermark >= 0 && value >= 0 && metadata_tx <= watermark =>
        {
            (value, watermark)
        }
        _ => {
            // A new checkpoint must not commit a stale baseline after purge
            // removed an older anchor. Retry if an input changed since the read.
            const MAX_SNAPSHOT_RETRIES: usize = 8;
            let mut last_conflict = String::new();
            for _ in 0..MAX_SNAPSHOT_RETRIES {
                let instance = instance_iri.to_string();
                let property = property_iri.to_string();
                let baseline = executor
                    .read(move |conn| {
                        crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                            let value = crate::owl::aggregation::evaluate_aggregation_for_instance(
                                conn, &instance, &property,
                            )?.parse::<i64>()
                                .map_err(|error| format!("COUNT result is not an integer: {error}"))?;
                            Ok((snapshot, value))
                        })
                    })
                    .await
                    .map_err(|error| MaterializationTerminal::Failed(error.to_string()))?;
                let mut dependencies = vec![
                    (String::new(), source_prop.to_string()),
                    (instance_iri.to_string(), "rdf:type".into()),
                    (property_iri.to_string(), "foundation:aggregation".into()),
                    (source_prop.to_string(), "rdfs:domain".into()),
                    (checkpoint.clone(), "foundation:processedThroughTx".into()),
                ];
                dependencies.extend(filter_props.iter().cloned().map(|predicate| (String::new(), predicate)));
                let mut facts = checkpoint_identity(&checkpoint, instance_iri, property_iri);
                facts.push(crate::owl::Triple::new(&checkpoint, "foundation:processedThroughTx", crate::owl::Object::Integer(baseline.0)));
                match foundation_core::owl::materialization::write_computed_property_if_snapshot_current(
                    executor, instance_iri.to_string(), property_iri.to_string(), baseline.1.to_string(),
                    "xsd:integer".into(), baseline.0, dependencies, facts, ComputedPropertyKind::Aggregation,
                    "foundation:formula".into(), "foundation:aggregation".into(),
                ).await {
                    Ok(_) => return Ok(baseline.1),
                    Err(error) if error.starts_with("calculated-property snapshot conflict") => {
                        last_conflict = error;
                        tokio::task::yield_now().await;
                    }
                    Err(error) => return Err(MaterializationTerminal::Failed(error)),
                }
            }
            return Err(MaterializationTerminal::Failed(format!(
                "temporal snapshot conflict: COUNT baseline remained contended: {last_conflict}"
            )));
        }
    };

    let mut fixed_snapshot = None;
    loop {
        tokio::time::sleep(COUNT_REPLAY_WINDOW).await;
        let source = source_prop.to_string();
        let property_for_delta = property_iri.to_string();
        let mut replay_predicates = vec![source.clone()];
        replay_predicates.extend(filter_props.iter().cloned());
        let instance = instance_iri.to_string();
        let after_tx = processed_through_tx;
        let snapshot = fixed_snapshot;
        let (
            page,
            transaction_deltas,
            query_elapsed_ms,
            delta_elapsed_ms,
            transaction_count,
            group_count,
        ) = executor
            .read(move |conn| {
                let inverse = is_inverse_count_navigation(conn, &instance, &source);
                let query_started = std::time::Instant::now();
                let page = foundation_core::owl::replay_predicate_value_deltas(
                    conn,
                    &replay_predicates,
                    after_tx,
                    snapshot,
                    COUNT_REPLAY_MAX_TRANSACTIONS,
                    COUNT_REPLAY_MAX_GROUPS_PER_TX,
                )
                .map_err(|error| error.to_string())?;
                let query_elapsed_ms = query_started.elapsed().as_millis();
                let transaction_count = page.transactions.len();
                let group_count = page
                    .transactions
                    .iter()
                    .map(|transaction| transaction.changes.len())
                    .sum::<usize>();
                let delta_started = std::time::Instant::now();
                let mut transaction_deltas = Vec::new();
                for transaction in &page.transactions {
                    transaction_deltas.push(count_transaction_delta(
                        conn,
                        &instance,
                        &property_for_delta,
                        &source,
                        &replay_predicates[1..],
                        inverse,
                        transaction,
                    )?);
                }
                let delta_elapsed_ms = delta_started.elapsed().as_millis();
                Ok((
                    page,
                    transaction_deltas,
                    query_elapsed_ms,
                    delta_elapsed_ms,
                    transaction_count,
                    group_count,
                ))
            })
            .await
            .map_err(|error| MaterializationTerminal::Failed(error.to_string()))?;
        crate::diagnostics::log_backend(
            "info",
            &format!(
                "[formula-count-replay] query_ms={} delta_ms={} transactions={} groups={} has_more={}",
                query_elapsed_ms, delta_elapsed_ms, transaction_count, group_count, page.has_more
            ),
        );
        for delta in &transaction_deltas {
            value += delta;
        }
        if value < 0 {
            return Err(MaterializationTerminal::Failed(format!(
                "COUNT replay produced a negative result for {instance_iri} / {property_iri}; checkpoint retained for retry"
            )));
        }
        processed_through_tx = page.processed_through_tx;
        fixed_snapshot = page.has_more.then_some(page.snapshot_tx);
        persist_count_checkpoint(
            executor,
            instance_iri,
            property_iri,
            &checkpoint,
            value,
            processed_through_tx,
        )
        .await?;
        if !page.has_more {
            break;
        }
    }
    Ok(value)
}

fn coalesce_class_wide_dependents(
    dependents: Vec<FormulaJobIntent>,
    seen_properties: &mut HashSet<String>,
) -> Vec<FormulaJobIntent> {
    dependents
        .into_iter()
        .filter_map(|mut job| {
            if !seen_properties.insert(job.property_iri.clone()) {
                return None;
            }
            // One class-wide source recomputation will update every instance
            // before its dependent job reaches the single consumer. Recompute
            // each dependent property once for its domain instead of queueing
            // one job per source instance.
            job.instance_iri = None;
            job.id = format!("job_class_dependent_{}", job.property_iri.replace(':', "_"));
            Some(job)
        })
        .collect()
}

async fn process_job<R: Runtime>(
    app: &tauri::AppHandle<R>,
    executor: &crate::owl::DbExecutor,
    job: &NewFormulaRecalcJob,
    generation: u64,
    correlations: &[MaterializationCorrelation],
    barrier_ids: &[u64],
) -> Result<(), MaterializationTerminal> {
    // A cancelled job must not complete its barrier even when its class has no instances.
    let ensure_current_generation = || {
        let worker = app.try_state::<FormulaWorker>().ok_or_else(|| {
            MaterializationTerminal::Failed("formula worker state disappeared".into())
        })?;
        if !worker.is_generation_current(&job.property_iri, generation) {
            return Err(MaterializationTerminal::Cancelled(format!(
                "formula job for {} cancelled by a newer write",
                job.property_iri
            )));
        }
        Ok(())
    };
    ensure_current_generation()?;
    // Emit immediately so recovery/startup jobs are visible even before their
    // class-wide snapshot has been loaded. No percentage is claimed yet.
    emit_formula_progress(
        app,
        FormulaProgressEvent {
            job_id: job.id.clone(),
            property_iri: job.property_iri.clone(),
            property_label: formula_property_label(job),
            class_iri: job.class_iri.clone(),
            class_label: job.class_label.clone().unwrap_or_default(),
            percent: None,
            status: "running".into(),
            error: None,
            source_entity_iri: job.instance_iri.clone(),
            source_update_id: None,
            source_tx: None,
            startup_batch_id: job.startup_batch_id.clone(),
            startup_total_work: job.startup_total_work,
            startup_batch_terminal: None,
        },
        correlations,
    );
    let class_iri = if job.class_iri.is_empty() {
        let property = job.property_iri.clone();
        executor
            .read(move |conn| Ok(fetch_domain(conn, &property)))
            .await
            .map_err(|e| MaterializationTerminal::Failed(e.to_string()))?
    } else {
        job.class_iri.clone()
    };
    let instances = if let Some(instance) = job.instance_iri.as_ref() {
        vec![instance.clone()]
    } else {
        let class = class_iri.clone();
        executor
            .read(move |conn| query_class_instances(conn, &class, 0))
            .await
            .map_err(|e| MaterializationTerminal::Failed(e.to_string()))?
    };
    let total = instances.len();
    let property_for_aggregation = job.property_iri.clone();
    let (count_source, temporal_source) = if total > 0 {
        executor
            .read(move |conn| Ok((
                count_aggregation_source(conn, &property_for_aggregation),
                temporal::definition(conn, &property_for_aggregation)?,
            )))
            .await
            .map_err(|e| MaterializationTerminal::Failed(e.to_string()))?
    } else {
        (None, None)
    };
    emit_formula_progress(
        app,
        FormulaProgressEvent {
            job_id: job.id.clone(),
            property_iri: job.property_iri.clone(),
            property_label: formula_property_label(job),
            class_iri: class_iri.clone(),
            class_label: job.class_label.clone().unwrap_or_default(),
            percent: Some(0),
            status: "running".into(),
            error: None,
            source_entity_iri: job.instance_iri.clone(),
            source_update_id: None,
            source_tx: None,
            startup_batch_id: job.startup_batch_id.clone(),
            startup_total_work: job.startup_total_work,
            startup_batch_terminal: None,
        },
        correlations,
    );
    let mut class_wide_dependents_seen = HashSet::new();
    let mut last_pct = 0;
    for correlation in correlations {
        emit_progress(
            app,
            correlation,
            "calculated-properties",
            "running",
            job.instance_iri.as_deref().unwrap_or(""),
            Some(&job.property_iri),
            Some(0),
            Some(total),
            None,
        );
    }
    for (index, instance_iri) in instances.iter().enumerate() {
        let Some(worker) = app.try_state::<FormulaWorker>() else {
            return Err(MaterializationTerminal::Failed(
                "formula worker state disappeared".into(),
            ));
        };
        if !worker.is_generation_current(&job.property_iri, generation) {
            return Err(MaterializationTerminal::Cancelled(format!(
                "formula job for {} cancelled by a newer write",
                job.property_iri
            )));
        }
        let instance = instance_iri.clone();
        let property = job.property_iri.clone();
        let incremental_count = if let Some((source_prop, filter_props)) = count_source.as_ref() {
            Some(
                update_incremental_count(
                    executor,
                    instance_iri,
                    &job.property_iri,
                    &source_prop,
                    &filter_props,
                )
                .await?,
            )
        } else {
            None
        };
        // @story foundation:UserStory_1797955838984
        // @ac foundation:AcceptanceCriterion_1797955881524
        // @ac foundation:AcceptanceCriterion_1797955881541
        let mut value = if let Some(definition) = &temporal_source {
            let result = temporal::update(executor, instance_iri, &property, definition, chrono::Utc::now())
                .await.map_err(MaterializationTerminal::Failed)?;
            temporal::schedule(app, job, generation, instance_iri, result.next_wake);
            result.json
        } else if let Some(count) = incremental_count {
            count.to_string()
        } else {
            let evaluated = executor
                .read(move |conn| Ok(evaluate_formula_for_instance(conn, &instance, &property)))
                .await
                .map_err(|e| MaterializationTerminal::Failed(e.to_string()))?;
            match evaluated {
                Ok(value) => value,
                Err(message) if is_missing_formula_input(&message) => String::new(),
                Err(message) => {
                    if let Some(worker) = app.try_state::<FormulaWorker>() {
                        worker
                            .formula_errors
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(
                                (instance_iri.clone(), job.property_iri.clone()),
                                message.clone(),
                            );
                    }
                    return Err(MaterializationTerminal::Failed(message));
                }
            }
        };
        let instance = instance_iri.clone();
        let property = job.property_iri.clone();
        let computed = executor
            .read(move |conn| {
                let datatype = resolve_calculated_datatype(conn, &property);
                let kind = resolve_calculated_kind(conn, &property);
                let dependent =
                    collect_instance_recalc_job_intents(conn, &instance, &property, None);
                Ok((datatype, kind, dependent))
            })
            .await
            .map_err(|e| MaterializationTerminal::Failed(e.to_string()))?;
        if incremental_count.is_none() && temporal_source.is_none() {
            if computed.1 == ComputedPropertyKind::Formula {
                const MAX_SNAPSHOT_RETRIES: usize = 8;
                let mut committed = false;
                let mut waiting_for_input = false;
                let mut last_conflict = String::new();
                for _ in 0..MAX_SNAPSHOT_RETRIES {
                    let instance = instance_iri.clone();
                    let property = job.property_iri.clone();
                    let evaluation = executor
                        .read(move |conn| {
                            crate::owl::with_read_snapshot(conn, |conn, snapshot_tx| {
                                let dependencies =
                                    formula_dependency_keys(conn, &instance, &property);
                                let value =
                                    evaluate_formula_for_instance(conn, &instance, &property);
                                Ok((snapshot_tx, value, dependencies))
                            })
                        })
                        .await
                        .map_err(MaterializationTerminal::Failed)?;
                    let source_snapshot_tx = evaluation.0;
                    let write = match evaluation.1 {
                        Ok(candidate_value) => {
                            crate::core_ontology::materialization::append_formula_result_if_fresh(
                                executor,
                                instance_iri.clone(),
                                job.property_iri.clone(),
                                candidate_value.clone(),
                                computed.0.clone(),
                                source_snapshot_tx,
                                evaluation.2,
                            )
                            .await
                            .map(|_| candidate_value)
                        }
                        Err(error) if is_missing_formula_input(&error) => {
                            waiting_for_input = true;
                            crate::core_ontology::materialization::append_formula_waiting_if_fresh(
                                executor,
                                instance_iri.clone(),
                                job.property_iri.clone(),
                                source_snapshot_tx,
                                evaluation.2,
                            )
                            .await
                            .map(|_| String::new())
                        }
                        Err(error) => return Err(MaterializationTerminal::Failed(error)),
                    };
                    match write {
                        Ok(_) => {
                            committed = true;
                            break;
                        }
                        Err(error)
                            if error.starts_with("calculated-property snapshot conflict") =>
                        {
                            last_conflict = error;
                            tokio::task::yield_now().await;
                        }
                        Err(error) => return Err(MaterializationTerminal::Failed(error)),
                    }
                }
                if !committed {
                    return Err(MaterializationTerminal::Failed(
                        if last_conflict.is_empty() {
                            "formula could not obtain a stable source snapshot".into()
                        } else {
                            format!("formula remained contended after retries: {last_conflict}")
                        },
                    ));
                }
                if waiting_for_input {
                    // The explicit materialization marker is the checkpoint.
                    // Startup discovery will skip it until one of its formula
                    // dependencies changes after the recorded source snapshot.
                    value.clear();
                }
            } else {
                crate::core_ontology::materialization::append_calculated_value(
                    executor,
                    instance_iri.clone(),
                    job.property_iri.clone(),
                    value,
                    computed.0,
                    computed.1,
                )
                .await
                .map_err(MaterializationTerminal::Failed)?;
            }
        }
        if let Some(worker) = app.try_state::<FormulaWorker>() {
            worker
                .formula_errors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&(instance_iri.clone(), job.property_iri.clone()));
        }
        let mut dependents = if job.instance_iri.is_none() {
            coalesce_class_wide_dependents(computed.2, &mut class_wide_dependents_seen)
        } else {
            computed.2
        };
        register_barrier_jobs(app, barrier_ids, dependents.len())?;
        let mut dependent_correlations = correlations.to_vec();
        for correlation in &mut dependent_correlations {
            correlation.source_tx = executor.current_snapshot_tx().await.ok();
        }
        for dependent in dependents.drain(..) {
            let job = NewFormulaRecalcJob {
                id: dependent.id,
                property_iri: dependent.property_iri,
                property_label: dependent.property_label,
                class_iri: dependent.class_iri,
                class_label: dependent.class_label,
                instance_iri: dependent.instance_iri,
                startup_batch_id: job.startup_batch_id.clone(),
                startup_total_work: None,
            };
            let worker = app.try_state::<FormulaWorker>().ok_or_else(|| {
                MaterializationTerminal::Failed(
                    "formula worker state disappeared while queuing dependent work".to_string(),
                )
            })?;
            worker
                .enqueue(job, dependent_correlations.clone(), barrier_ids.to_vec())
                .map_err(MaterializationTerminal::Failed)?;
        }
        let pct = ((index + 1) * 100 / total.max(1)) as u32;
        if pct != last_pct {
            last_pct = pct;
            emit_formula_progress(
                app,
                FormulaProgressEvent {
                    job_id: job.id.clone(),
                    property_iri: job.property_iri.clone(),
                    property_label: formula_property_label(job),
                    class_iri: class_iri.clone(),
                    class_label: job.class_label.clone().unwrap_or_default(),
                    percent: Some(pct),
                    status: "running".into(),
                    error: None,
                    source_entity_iri: None,
                    source_update_id: None,
                    source_tx: None,
                    startup_batch_id: job.startup_batch_id.clone(),
                    startup_total_work: job.startup_total_work,
                    startup_batch_terminal: None,
                },
                correlations,
            );
        }
        for correlation in correlations {
            emit_progress(
                app,
                correlation,
                "calculated-properties",
                "running",
                instance_iri,
                Some(&job.property_iri),
                Some(index + 1),
                Some(total),
                None,
            );
        }
    }
    ensure_current_generation()?;
    Ok(())
}

fn is_missing_formula_input(error: &str) -> bool {
    error == "missing value" || error.contains("Missing value for {{")
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn evaluate_formula_for_instance(
    conn: &Connection,
    instance_iri: &str,
    property_iri: &str,
) -> Result<String, String> {
    // Respect the immutable TX model: the predicate with the highest tx is the current intent.
    // A property may have historical aggregation triples with retracted=0 that predate a formula
    // update — checking COUNT(*) would incorrectly prefer the stale aggregation.
    let mode = crate::owl::query_by_entity(conn, property_iri)
        .ok()
        .and_then(|result| {
            result
                .triples
                .into_iter()
                .filter(|triple| {
                    triple.predicate == "foundation:formula"
                        || triple.predicate == "foundation:aggregation"
                })
                .max_by_key(|triple| triple.tx)
                .map(|triple| triple.predicate)
        });

    match mode.as_deref() {
        Some("foundation:aggregation") => {
            crate::owl::aggregation::evaluate_aggregation_for_instance(
                conn,
                instance_iri,
                property_iri,
            )
        }
        Some("foundation:formula") => {
            crate::owl::formula::evaluate_formula_for_instance_raw(conn, instance_iri, property_iri)
        }
        _ => Err(format!(
            "Property '{}' has no formula or aggregation",
            property_iri
        )),
    }
}

fn formula_dependency_keys(
    conn: &Connection,
    instance_iri: &str,
    property_iri: &str,
) -> Vec<(Option<String>, String)> {
    let mut dependencies = HashSet::new();
    let mut pending = vec![property_iri.to_string()];
    let mut visited = HashSet::new();
    dependencies.insert((Some(instance_iri.to_string()), "rdf:type".to_string()));
    dependencies.insert((Some(property_iri.to_string()), "rdfs:domain".to_string()));

    while let Some(property) = pending.pop() {
        if !visited.insert(property.clone()) {
            continue;
        }
        let formula = crate::owl::query_by_entity_predicate(conn, &property, "foundation:formula")
            .ok()
            .and_then(|result| result.triples.into_iter().max_by_key(|triple| triple.tx))
            .and_then(|triple| triple.object.as_literal());
        if let Some(formula) = formula {
            dependencies.insert((Some(property.clone()), "foundation:formula".into()));
            dependencies.insert((Some(property.clone()), "rdfs:range".into()));
            for reference in foundation_core::owl::formula::extract_references(&formula) {
                dependencies.insert((Some(instance_iri.to_string()), reference.clone()));
                dependencies.insert((Some(reference.clone()), "rdfs:range".into()));
                let referenced_formula =
                    crate::owl::query_by_entity_predicate(conn, &reference, "foundation:formula")
                        .ok()
                        .and_then(|result| {
                            result.triples.into_iter().max_by_key(|triple| triple.tx)
                        });
                if referenced_formula.is_some() {
                    pending.push(reference.clone());
                } else if let Some(aggregation) = crate::owl::query_by_entity_predicate(
                    conn,
                    &reference,
                    "foundation:aggregation",
                )
                .ok()
                .and_then(|result| result.triples.into_iter().max_by_key(|triple| triple.tx))
                .and_then(|triple| triple.object.as_literal())
                {
                    dependencies.insert((Some(reference.clone()), "foundation:aggregation".into()));
                    if let Ok(call) =
                        foundation_core::owl::aggregation::parse_aggregation_call(&aggregation)
                    {
                        dependencies.insert((None, call.source_prop));
                        dependencies.extend(
                            call.filters
                                .into_iter()
                                .map(|filter| (None, filter.property_iri)),
                        );
                    }
                }
            }
        }
    }
    let mut dependencies = dependencies.into_iter().collect::<Vec<_>>();
    dependencies.sort();
    dependencies
}

fn formula_startup_dependencies(
    conn: &Connection,
    instance_iri: &str,
    property_iri: &str,
) -> Vec<(Option<String>, String)> {
    formula_dependency_keys(conn, instance_iri, property_iri)
}

#[cfg(test)]
fn formula_materialization_snapshot_tx(
    conn: &Connection,
    instance_iri: &str,
    property_iri: &str,
) -> Option<i64> {
    let materialization = crate::core_ontology::materialization::formula_materialization_iri(
        instance_iri,
        property_iri,
    );
    crate::owl::query_by_entity_predicate(conn, &materialization, "foundation:sourceSnapshotTx")
        .ok()?
        .triples
        .into_iter()
        .max_by_key(|triple| triple.tx)?
        .object
        .as_literal()?
        .parse()
        .ok()
}

#[cfg(test)]
fn formula_output_exists(conn: &Connection, instance_iri: &str, property_iri: &str) -> bool {
    crate::owl::query_by_entity_predicate(conn, instance_iri, property_iri)
        .is_ok_and(|result| !result.triples.is_empty())
}

#[cfg(test)]
fn formula_needs_startup_recalc(conn: &Connection, instance_iri: &str, property_iri: &str) -> bool {
    if !formula_output_exists(conn, instance_iri, property_iri) {
        return true;
    }
    let Some(snapshot_tx) = formula_materialization_snapshot_tx(conn, instance_iri, property_iri)
    else {
        // Pre-provenance values are deliberately left unchanged and unverified.
        return false;
    };
    let dependencies = formula_startup_dependencies(conn, instance_iri, property_iri);
    foundation_core::owl::materialization::dependencies_changed_since(
        conn,
        snapshot_tx,
        &dependencies,
    )
    .unwrap_or(true)
}

/// Decides the `object_datatype` to store for a calculated value, from the
/// property's declared `rdfs:range`. Numbers stay numbers (integer ranges become
/// `xsd:integer`, the rest `xsd:decimal`) so downstream formats them correctly;
/// text, boolean and date ranges are stored as themselves.
fn resolve_calculated_datatype(conn: &Connection, property_iri: &str) -> String {
    const INTEGER_RANGES: &[&str] = &[
        "xsd:integer",
        "xsd:int",
        "xsd:long",
        "xsd:short",
        "xsd:byte",
        "xsd:nonNegativeInteger",
        "xsd:positiveInteger",
    ];
    let range: Option<String> =
        crate::owl::query_by_entity_predicate(conn, property_iri, "rdfs:range")
            .ok()
            .and_then(|r| r.triples.into_iter().next())
            .and_then(|t| t.object.as_iri().map(|s| s.to_string()));
    match range.as_deref() {
        Some(r) if INTEGER_RANGES.contains(&r) => "xsd:integer".to_string(),
        // A calculated property is no longer always a number: a formula can build
        // text or answer a yes/no. Storing "Overdue" as xsd:decimal would make every
        // reader downstream try to parse it as one.
        Some("rdf:JSON") => "rdf:JSON".to_string(),
        Some("xsd:string") => "xsd:string".to_string(),
        Some("xsd:boolean") => "xsd:boolean".to_string(),
        Some("xsd:date") => "xsd:date".to_string(),
        Some("xsd:dateTime") => "xsd:dateTime".to_string(),
        _ => "xsd:decimal".to_string(),
    }
}

fn resolve_calculated_kind(conn: &Connection, property_iri: &str) -> ComputedPropertyKind {
    crate::owl::query_by_entity(conn, property_iri)
        .ok()
        .and_then(|result| {
            result
                .triples
                .into_iter()
                .filter(|triple| {
                    triple.predicate == "foundation:formula"
                        || triple.predicate == "foundation:aggregation"
                })
                .max_by_key(|triple| triple.tx)
        })
        .map(|triple| {
            if triple.predicate == "foundation:aggregation" {
                ComputedPropertyKind::Aggregation
            } else {
                ComputedPropertyKind::Formula
            }
        })
        .unwrap_or(ComputedPropertyKind::Formula)
}

fn fetch_label(conn: &Connection, iri: &str) -> String {
    crate::owl::query_by_entity_predicate(conn, iri, "rdfs:label")
        .ok()
        .and_then(|r| r.triples.into_iter().next())
        .and_then(|t| t.object.as_literal().map(|s| s.to_string()))
        .unwrap_or_default()
}

fn fetch_domain(conn: &Connection, iri: &str) -> String {
    crate::owl::query_by_entity_predicate(conn, iri, "rdfs:domain")
        .ok()
        .and_then(|r| r.triples.into_iter().next())
        .and_then(|t| t.object.as_iri().map(|s| s.to_string()))
        .unwrap_or_default()
}

fn query_class_instances(
    conn: &Connection,
    class_iri: &str,
    offset: i64,
) -> Result<Vec<String>, String> {
    crate::owl::query_by_predicate_object(conn, "rdf:type", class_iri)
        .map(|result| {
            let mut instances = result
                .triples
                .into_iter()
                .map(|triple| triple.subject)
                .collect::<Vec<_>>();
            instances.sort();
            instances.dedup();
            instances.into_iter().skip(offset.max(0) as usize).collect()
        })
        .map_err(|error| error.to_string())
}

fn query_formula_properties_by_reference(
    conn: &Connection,
    placeholder: &str,
) -> Vec<(String, String, String)> {
    ["foundation:formula", "foundation:aggregation"]
        .into_iter()
        .flat_map(|predicate| {
            crate::owl::query_by_predicate(conn, predicate)
                .map(|result| result.triples)
                .unwrap_or_default()
                .into_iter()
                .filter_map(move |triple| {
                    triple
                        .object
                        .as_literal()
                        .map(|formula| (triple.subject, formula.to_string(), predicate.to_string()))
                })
                .filter(|(_, formula, _)| formula.contains(placeholder))
                .collect::<Vec<_>>()
        })
        .collect()
}

pub async fn cancel_and_create_property_job(
    executor: &crate::owl::DbExecutor,
    property_iri: &str,
) -> Result<NewFormulaRecalcJob, String> {
    let property = property_iri.to_string();
    let job: NewFormulaRecalcJob = executor
        .read(move |conn| {
            let class_iri = fetch_domain(conn, &property);
            let class_label = (!class_iri.is_empty()).then(|| fetch_label(conn, &class_iri));
            let now = now_millis();
            Ok(NewFormulaRecalcJob {
                id: format!("job_{}_{}", now, property.replace(':', "_")),
                property_iri: property.clone(),
                property_label: Some(fetch_label(conn, &property)),
                class_iri,
                class_label,
                instance_iri: None,
                startup_batch_id: None,
                startup_total_work: None,
            })
        })
        .await?;
    Ok(job)
}

/// Find aggregation properties whose source value or COUNT filter uses this property.
fn find_aggregation_props_by_subprop(
    conn: &Connection,
    subprop_iri: &str,
) -> Vec<(String, String)> {
    crate::owl::query_by_predicate(conn, "foundation:aggregation")
        .map(|result| {
            result
                .triples
                .into_iter()
                .filter_map(|triple| {
                    let formula = triple.object.as_literal()?;
                    crate::owl::aggregation::parse_aggregation_call(formula.trim())
                        .ok()
                        .filter(|call| {
                            call.source_prop == subprop_iri
                                || call.sub_prop.as_deref() == Some(subprop_iri)
                                || call.temporal.as_ref().is_some_and(|spec| spec.timestamp_property == subprop_iri)
                                || call
                                    .filters
                                    .iter()
                                    .any(|filter| filter.property_iri == subprop_iri)
                        })
                        .map(|call| (triple.subject, call.source_prop))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Create recalc jobs for all parent instances that aggregate a sub-property that just changed.
///
/// When `changed_subprop_iri` changes on `changed_instance_iri`, this function finds all
/// aggregation properties whose sub-property is `changed_subprop_iri`, then for each one
/// locates parent instances that link to `changed_instance_iri` via the source ObjectProperty,
/// and creates recalc jobs for those parents.
fn collect_reverse_aggregation_recalc_jobs(
    conn: &Connection,
    changed_instance_iri: &str,
    changed_subprop_iri: &str,
) -> Vec<NewFormulaRecalcJob> {
    let agg_props = find_aggregation_props_by_subprop(conn, changed_subprop_iri);
    let now = now_millis();
    let mut jobs = Vec::new();

    for (agg_prop_iri, source_prop_iri) in agg_props {
        // Determine traversal direction from the formula's OWNER class, not the changed
        // instance type. When source_prop has the same class on both sides (e.g.
        // previousMonthBudget: MonthlyBudget→MonthlyBudget), comparing domain to the
        // instance type is ambiguous and picks the wrong direction.
        //
        // - If the aggregation owner sits at source_prop.domain, the formula walks
        //   Owner --source_prop--> Target (forward). The changed instance is the Target,
        //   so we find Owners by reverse lookup (WHERE object = changed_instance).
        // - Otherwise the formula uses inverse navigation (Target --source_prop--> Owner,
        //   e.g. Obligation aggregating SOMA({{settles}}.amount) where Payment.settles
        //   points TO Obligation). The changed instance is the source, so we find Owners
        //   by forward lookup (WHERE subject = changed_instance).
        let source_domain = fetch_domain(conn, &source_prop_iri);
        let agg_owner_class = fetch_domain(conn, &agg_prop_iri);
        let owner_at_source_domain = !source_domain.is_empty()
            && !agg_owner_class.is_empty()
            && agg_owner_class == source_domain;
        let prop_from_instance = !owner_at_source_domain;

        // The direction above is only trustworthy when BOTH domains are declared.
        // With either missing, the comparison degrades to "not equal" and always
        // picks the same branch — so an undeclared ontology silently produces no
        // job at all, and the aggregate never updates.
        let direction_is_grounded = !source_domain.is_empty() && !agg_owner_class.is_empty();

        let lookup_forward = |conn: &Connection| -> Vec<String> {
            crate::owl::query_by_entity_predicate(conn, changed_instance_iri, &source_prop_iri)
                .map(|result| {
                    result
                        .triples
                        .into_iter()
                        .filter_map(|triple| triple.object.as_iri().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let lookup_reverse = |conn: &Connection| -> Vec<String> {
            crate::owl::query_by_predicate_object(conn, &source_prop_iri, changed_instance_iri)
                .map(|result| {
                    result
                        .triples
                        .into_iter()
                        .map(|triple| triple.subject)
                        .collect()
                })
                .unwrap_or_default()
        };

        let mut parent_iris: Vec<String> = if prop_from_instance {
            lookup_forward(conn)
        } else {
            lookup_reverse(conn)
        };

        // Ungrounded guess that found nothing: the link exists in the other
        // direction. Try it rather than dropping the recalculation on the floor.
        if parent_iris.is_empty() && !direction_is_grounded {
            parent_iris = if prop_from_instance {
                lookup_reverse(conn)
            } else {
                lookup_forward(conn)
            };
        }

        let property_label = fetch_label(conn, &agg_prop_iri);
        let class_iri = fetch_domain(conn, &agg_prop_iri);
        let class_label = if class_iri.is_empty() {
            String::new()
        } else {
            fetch_label(conn, &class_iri)
        };

        for parent_iri in &parent_iris {
            let job_id = format!(
                "job_{}_{}_{}",
                now,
                agg_prop_iri.replace(':', "_"),
                parent_iri.replace(':', "_")
            );
            jobs.push(NewFormulaRecalcJob {
                id: job_id,
                property_iri: agg_prop_iri.clone(),
                property_label: Some(property_label.clone()),
                class_iri: class_iri.clone(),
                class_label: Some(class_label.clone()),
                instance_iri: Some(parent_iri.clone()),
                startup_batch_id: None,
                startup_total_work: None,
            });
        }
    }

    jobs
}

fn entity_exists(conn: &Connection, iri: &str) -> bool {
    crate::owl::query_by_entity_predicate(conn, iri, "rdf:type")
        .map(|result| !result.triples.is_empty())
        .unwrap_or(false)
}

/// Queues a whole-class recompute for every property whose formula reads the clock.
///
/// These values go stale on their own: nothing writes to the instance, but "days
/// overdue" is wrong the moment the date rolls over. Every other calculated value
/// is refreshed by the write that invalidated it — these are the only ones with no
/// write to react to, so they need a clock of their own.
fn collect_clock_dependent_recalc_jobs(conn: &Connection) -> Vec<NewFormulaRecalcJob> {
    let calculated = crate::owl::query_by_predicate(conn, "foundation:formula")
        .map(|result| result.triples)
        .unwrap_or_default();
    let mut jobs = Vec::new();

    let now = now_millis();
    for triple in calculated {
        let prop_iri = triple.subject;
        let Some(formula) = triple.object.as_literal() else {
            continue;
        };
        if !crate::owl::expr::depends_on_clock(&formula) {
            continue;
        }
        let class_iri = fetch_domain(conn, &prop_iri);
        if class_iri.is_empty() {
            continue;
        }
        // instance_iri stays NULL: this is the whole-class recompute path, which
        // pages through instances instead of loading them all at once.
        let job_id = format!("job_clock_{}_{}", now, prop_iri.replace(':', "_"));
        jobs.push(NewFormulaRecalcJob {
            id: job_id,
            property_iri: prop_iri.clone(),
            property_label: Some(fetch_label(conn, &prop_iri)),
            class_iri: class_iri.clone(),
            class_label: Some(fetch_label(conn, &class_iri)),
            instance_iri: None,
            startup_batch_id: None,
            startup_total_work: None,
        });
    }

    jobs
}

/// Refreshes clock-dependent values once at startup and once a day after that.
pub fn spawn_daily_clock_refresh(app: tauri::AppHandle, executor: crate::owl::DbExecutor) {
    tauri::async_runtime::spawn(async move {
        loop {
            let jobs = create_clock_dependent_recalc_jobs(&executor)
                .await
                .unwrap_or_default();

            if !jobs.is_empty() {
                if let Some(worker) = app.try_state::<FormulaWorker>() {
                    for job in jobs {
                        if let Err(error) = worker
                            .enqueue_waiting_for_capacity(job, vec![], vec![])
                            .await
                        {
                            crate::commands::log_backend(
                                "error",
                                &format!("daily formula recalculation enqueue failed: {error}"),
                            );
                        }
                    }
                }
            }

            tokio::time::sleep(std::time::Duration::from_secs(24 * 60 * 60)).await;
        }
    });
}

/// Every calculated property declared on an instance's own class, queued for
/// recompute against that instance.
///
/// The reference-driven path only fires when someone names the property that
/// changed, which misses the case the automation engine needs: a node writes to
/// the control instance and the NEXT node has to read totals derived from that
/// write. Here the trigger is the class, not the write — so the engine can settle
/// every derived value it owns before advancing, without knowing what changed.
fn collect_class_calculated_recalc_jobs(
    conn: &Connection,
    instance_iri: &str,
) -> Vec<NewFormulaRecalcJob> {
    let types = crate::owl::query_by_entity_predicate(conn, instance_iri, "rdf:type")
        .map(|result| {
            result
                .triples
                .into_iter()
                .filter_map(|triple| triple.object.as_iri().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut jobs = Vec::new();
    if types.is_empty() {
        return jobs;
    }

    let now = now_millis();
    for class_iri in types {
        let props = ["foundation:formula", "foundation:aggregation"]
            .into_iter()
            .flat_map(|predicate| {
                crate::owl::query_by_predicate(conn, predicate)
                    .map(|result| result.triples)
                    .unwrap_or_default()
            })
            .filter(|triple| {
                crate::owl::query_by_entity_predicate(conn, &triple.subject, "rdfs:domain")
                    .map(|result| {
                        result
                            .triples
                            .iter()
                            .any(|domain| domain.object.as_iri() == Some(class_iri.as_str()))
                    })
                    .unwrap_or(false)
            })
            .map(|triple| triple.subject)
            .collect::<Vec<_>>();

        for prop_iri in props {
            let property_label = fetch_label(conn, &prop_iri);
            let class_label = fetch_label(conn, &class_iri);
            let job_id = format!(
                "job_{}_{}_{}",
                now,
                prop_iri.replace(':', "_"),
                instance_iri.replace(':', "_"),
            );
            jobs.push(NewFormulaRecalcJob {
                id: job_id,
                property_iri: prop_iri,
                property_label: Some(property_label),
                class_iri: class_iri.clone(),
                class_label: Some(class_label),
                instance_iri: Some(instance_iri.to_string()),
                startup_batch_id: None,
                startup_total_work: None,
            });
        }
    }

    jobs
}

pub(crate) fn collect_instance_recalc_job_intents(
    conn: &Connection,
    instance_iri: &str,
    changed_property_iri: &str,
    relation_change_snapshots: Option<(i64, i64)>,
) -> Vec<FormulaJobIntent> {
    if relation_change_snapshots.is_some_and(|(before_tx, after_tx)| after_tx <= before_tx) {
        return Vec::new();
    }

    let placeholder = format!("{{{{{}}}}}", changed_property_iri);
    let formula_rows = query_formula_properties_by_reference(conn, &placeholder);

    let now = now_millis();
    let mut intents = Vec::new();
    let instance_type = crate::owl::query_by_entity_predicate(conn, instance_iri, "rdf:type")
        .ok()
        .and_then(|result| {
            result
                .triples
                .into_iter()
                .filter_map(|triple| triple.object.as_iri().map(str::to_string))
                .next()
        });

    for (formula_prop_iri, _, pred) in formula_rows {
        let target_iris: Vec<String> = if pred == "foundation:aggregation" {
            // An aggregate lives on ONE side of a link and the write happens on the
            // other. Getting the side wrong recalculates an instance nobody asked
            // about and leaves the real total stale.
            let formula_domain = fetch_domain(conn, &formula_prop_iri);
            let changed_domain = fetch_domain(conn, changed_property_iri);
            let is_inverse = match (&instance_type, formula_domain.as_str()) {
                // The aggregate is declared on a different class than the instance
                // that changed: the instance sits on the far side of the link.
                (Some(t), d) if !d.is_empty() => t.as_str() != d,
                // The aggregate's own domain is undeclared, so it can't name the
                // side. Fall back to the link being aggregated: when the changed
                // property is declared on the changed instance's class, this
                // instance is the SOURCE and the aggregate lives on its target.
                (Some(t), _) => !changed_domain.is_empty() && changed_domain == *t,
                _ => false,
            };
            if is_inverse {
                let mut owners = HashSet::new();
                if let Some((before_tx, after_tx)) = relation_change_snapshots {
                    for snapshot_tx in [before_tx, after_tx] {
                        let values = crate::owl::entity_predicate_values_as_of(
                            conn,
                            instance_iri,
                            changed_property_iri,
                            snapshot_tx,
                        );
                        if let Ok(values) = values {
                            owners.extend(
                                values.into_iter().filter_map(|triple| {
                                    triple.object.as_iri().map(str::to_string)
                                }),
                            );
                        }
                    }
                } else if let Ok(values) =
                    crate::owl::query_by_entity_predicate(conn, instance_iri, changed_property_iri)
                {
                    owners.extend(
                        values
                            .triples
                            .into_iter()
                            .filter_map(|triple| triple.object.as_iri().map(str::to_string)),
                    );
                }

                // Inverse aggregates depend on both endpoints of a changed link.
                // Snapshot reads keep this bounded to the changed item's old/new
                // relation groups instead of scanning historical owners.
                owners
                    .into_iter()
                    .filter(|owner| entity_exists(conn, owner))
                    .collect::<Vec<_>>()
            } else {
                vec![instance_iri.to_string()]
            }
        } else {
            vec![instance_iri.to_string()]
        };

        let property_label = fetch_label(conn, &formula_prop_iri);
        let class_iri = fetch_domain(conn, &formula_prop_iri);
        let class_label = if class_iri.is_empty() {
            String::new()
        } else {
            fetch_label(conn, &class_iri)
        };

        for target_iri in target_iris {
            let job_id = format!(
                "job_{}_{}_{}",
                now,
                formula_prop_iri.replace(':', "_"),
                target_iri.replace(':', "_"),
            );
            intents.push(FormulaJobIntent {
                id: job_id,
                property_iri: formula_prop_iri.clone(),
                property_label: Some(property_label.clone()),
                class_iri: class_iri.clone(),
                class_label: Some(class_label.clone()),
                instance_iri: Some(target_iri),
            });
        }
    }

    intents.extend(
        collect_reverse_aggregation_recalc_jobs(conn, instance_iri, changed_property_iri)
            .into_iter()
            .map(|job| FormulaJobIntent {
                id: job.id,
                property_iri: job.property_iri,
                property_label: job.property_label,
                class_iri: job.class_iri,
                class_label: job.class_label,
                instance_iri: job.instance_iri,
            }),
    );

    // Creating an entity changes its calculated-property domain membership.
    // `assert_individual` emits this predicate so formulas/aggregations owned
    // by the newly created instance are initialized in the same async pipeline.
    if changed_property_iri == "rdf:type" {
        intents.extend(
            collect_class_calculated_recalc_jobs(conn, instance_iri)
                .into_iter()
                .map(|job| FormulaJobIntent {
                    id: job.id,
                    property_iri: job.property_iri,
                    property_label: job.property_label,
                    class_iri: job.class_iri,
                    class_label: job.class_label,
                    instance_iri: Some(
                        job.instance_iri.unwrap_or_else(|| instance_iri.to_string()),
                    ),
                }),
        );
    }

    let mut seen_jobs = HashSet::new();
    intents.retain(|intent| {
        seen_jobs.insert((intent.property_iri.clone(), intent.instance_iri.clone()))
    });

    intents
}

pub async fn create_instance_recalc_jobs(
    executor: &crate::owl::DbExecutor,
    instance_iri: &str,
    changed_property_iri: &str,
) -> Result<Vec<NewFormulaRecalcJob>, String> {
    create_instance_recalc_jobs_with_snapshots(executor, instance_iri, changed_property_iri, None)
        .await
}

pub async fn create_instance_recalc_jobs_for_change(
    executor: &crate::owl::DbExecutor,
    instance_iri: &str,
    changed_property_iri: &str,
    before_tx: i64,
    after_tx: i64,
) -> Result<Vec<NewFormulaRecalcJob>, String> {
    create_instance_recalc_jobs_with_snapshots(
        executor,
        instance_iri,
        changed_property_iri,
        Some((before_tx, after_tx)),
    )
    .await
}

/// Schedule calculated-property work for every predicate changed in a committed
/// database write. This is the generic dependency hook: callers do not need to
/// know which formulas or COUNT filters depend on the changed predicate.
// @story foundation:UserStory_1776116459755
// @ac foundation:AcceptanceCriterion_1796435303978
pub(crate) async fn enqueue_recalcs_for_committed_write<R: Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    executor: &crate::owl::DbExecutor,
    changed_subjects: std::collections::HashMap<String, Vec<String>>,
    before_tx: i64,
    after_tx: i64,
) -> Result<(), String> {
    if after_tx <= before_tx {
        return Ok(());
    }
    let worker = app
        .try_state::<FormulaWorker>()
        .ok_or_else(|| "FormulaWorker is not available".to_string())?;
    let mut changed = HashSet::new();
    for (instance_iri, predicates) in changed_subjects {
        for predicate_iri in predicates {
            changed.insert((instance_iri.clone(), predicate_iri));
        }
    }

    for (instance_iri, predicate_iri) in changed {
        let jobs = create_instance_recalc_jobs_for_change(
            executor,
            &instance_iri,
            &predicate_iri,
            before_tx,
            after_tx,
        )
        .await?;
        for job in jobs {
            worker.enqueue(job, vec![], vec![])?;
        }
    }
    Ok(())
}

async fn create_instance_recalc_jobs_with_snapshots(
    executor: &crate::owl::DbExecutor,
    instance_iri: &str,
    changed_property_iri: &str,
    relation_change_snapshots: Option<(i64, i64)>,
) -> Result<Vec<NewFormulaRecalcJob>, String> {
    let instance = instance_iri.to_string();
    let changed = changed_property_iri.to_string();
    executor
        .read(move |conn| {
            let intents = collect_instance_recalc_job_intents(
                conn,
                &instance,
                &changed,
                relation_change_snapshots,
            );
            let jobs = intents
                .into_iter()
                .map(|intent| NewFormulaRecalcJob {
                    id: intent.id,
                    property_iri: intent.property_iri,
                    property_label: intent.property_label,
                    class_iri: intent.class_iri,
                    class_label: intent.class_label,
                    instance_iri: intent.instance_iri,
                    startup_batch_id: None,
                    startup_total_work: None,
                })
                .collect::<Vec<_>>();
            Ok(jobs)
        })
        .await
}

async fn create_class_calculated_recalc_jobs(
    executor: &crate::owl::DbExecutor,
    instance_iri: &str,
) -> Result<Vec<NewFormulaRecalcJob>, String> {
    let instance = instance_iri.to_string();
    executor
        .read(move |conn| Ok(collect_class_calculated_recalc_jobs(conn, &instance)))
        .await
}

async fn create_clock_dependent_recalc_jobs(
    executor: &crate::owl::DbExecutor,
) -> Result<Vec<NewFormulaRecalcJob>, String> {
    executor
        .read(|conn| Ok(collect_clock_dependent_recalc_jobs(conn)))
        .await
}

#[derive(Debug, Clone)]
struct StartupCalculatedProperty {
    temporal: bool,
    property_iri: String,
    domains: Vec<String>,
    property_label: String,
}

#[derive(Debug, Clone)]
struct StartupMaterializationMarker {
    instance_iri: String,
    source_snapshot_tx: i64,
}

fn startup_calculated_properties(
    conn: &Connection,
) -> Result<Vec<StartupCalculatedProperty>, String> {
    let mut calculated = HashSet::new();
    let mut temporal = HashSet::new();
    for predicate in ["foundation:formula", "foundation:aggregation"] {
        for triple in crate::owl::query_by_predicate(conn, predicate)
            .map_err(|error| error.to_string())?.triples
        {
            if predicate == "foundation:aggregation" && triple.object.as_literal()
                .is_some_and(|value| value.trim_start().starts_with('{')) {
                temporal.insert(triple.subject.clone());
            }
            calculated.insert(triple.subject);
        }
    }
    let mut domains: HashMap<String, Vec<String>> = HashMap::new();
    for triple in crate::owl::query_by_predicate(conn, "rdfs:domain")
        .map_err(|error| error.to_string())?
        .triples
    {
        if calculated.contains(&triple.subject) {
            if let Some(domain) = triple.object.as_iri() {
                domains
                    .entry(triple.subject)
                    .or_default()
                    .push(domain.to_string());
            }
        }
    }
    let mut properties = calculated
        .into_iter()
        .filter_map(|property_iri| {
            let mut property_domains = domains.remove(&property_iri).unwrap_or_default();
            property_domains.sort();
            property_domains.dedup();
            (!property_domains.is_empty()).then(|| StartupCalculatedProperty {
                temporal: temporal.contains(&property_iri),
                property_label: fetch_label(conn, &property_iri),
                property_iri,
                domains: property_domains,
            })
        })
        .collect::<Vec<_>>();
    properties.sort_by(|left, right| left.property_iri.cmp(&right.property_iri));
    Ok(properties)
}

fn startup_missing_jobs_page(
    conn: &Connection,
    property: &StartupCalculatedProperty,
    domain: &str,
) -> Result<Vec<NewFormulaRecalcJob>, String> {
    use foundation_core::eavto::query::PropertyFilter;

    let filter = PropertyFilter::Compare(&property.property_iri, "", "not_exists");
    // The finder internally computes a total for pagination. We deliberately
    // ignore it: discovery is a stream, and the UI uses an indeterminate state
    // until the bounded scan finishes.
    let (instances, _) =
        foundation_core::owl::Individual::find_by_class_and_properties_with_options(
            conn,
            domain,
            &[filter],
            false,
            STARTUP_RECALC_PAGE_SIZE,
            0,
            None,
        )
        .map_err(|error| error.to_string())?;
    let now = now_millis();
    Ok(instances
        .into_iter()
        .filter(|instance_iri| {
            !formula_is_waiting_without_new_inputs(conn, instance_iri, &property.property_iri)
        })
        .map(|instance_iri| NewFormulaRecalcJob {
            id: format!(
                "startup_{now}_{}_{}",
                property.property_iri.replace(':', "_"),
                instance_iri.replace(':', "_")
            ),
            property_iri: property.property_iri.clone(),
            property_label: Some(property.property_label.clone()),
            class_iri: domain.to_string(),
            class_label: Some(fetch_label(conn, domain)),
            instance_iri: Some(instance_iri),
            startup_batch_id: None,
            startup_total_work: None,
        })
        .collect())
}

fn formula_is_waiting_without_new_inputs(
    conn: &Connection,
    instance_iri: &str,
    property_iri: &str,
) -> bool {
    let marker = crate::core_ontology::materialization::formula_materialization_iri(
        instance_iri,
        property_iri,
    );
    if read_marker_value(conn, &marker, "foundation:materializationState").as_deref()
        != Some("awaiting_input")
    {
        return false;
    }
    let Some(source_tx) = read_marker_value(conn, &marker, "foundation:sourceSnapshotTx")
        .and_then(|value| value.parse::<i64>().ok())
    else {
        return false;
    };
    let dependencies = formula_startup_dependencies(conn, instance_iri, property_iri);
    for (subject, predicate) in dependencies {
        let changed: Result<bool, _> = if let Some(subject) = subject {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM triples WHERE subject=?1 AND predicate=?2 AND tx>?3 LIMIT 1)",
                rusqlite::params![subject, predicate, source_tx],
                |row| row.get(0),
            )
        } else {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM triples WHERE predicate=?1 AND tx>?2 LIMIT 1)",
                rusqlite::params![predicate, source_tx],
                |row| row.get(0),
            )
        };
        if changed.unwrap_or(true) {
            return false;
        }
    }
    true
}

fn read_marker_value(conn: &Connection, marker_iri: &str, predicate: &str) -> Option<String> {
    crate::owl::query_by_entity_predicate(conn, marker_iri, predicate)
        .ok()?
        .triples
        .into_iter()
        .max_by_key(|triple| triple.tx)?
        .object
        .as_literal()
}

fn read_marker_iri(conn: &Connection, marker_iri: &str, predicate: &str) -> Option<String> {
    crate::owl::query_by_entity_predicate(conn, marker_iri, predicate)
        .ok()?
        .triples
        .into_iter()
        .max_by_key(|triple| triple.tx)?
        .object
        .as_iri()
        .map(str::to_string)
}

fn startup_stale_jobs_page(
    conn: &Connection,
    property: &StartupCalculatedProperty,
    offset: usize,
) -> Result<(Vec<NewFormulaRecalcJob>, usize), String> {
    use foundation_core::eavto::query::{
        PredicateReplayCursor, PropertyFilter, SortDirection, SortSpec,
    };

    if property.temporal {
        return temporal::recovery_page(conn, property, offset);
    }
    let property_filter = PropertyFilter::Compare(
        "foundation:materializationProperty",
        &property.property_iri,
        "=",
    );
    let (marker_iris, _) =
        foundation_core::owl::Individual::find_by_class_and_properties_with_options(
            conn,
            "foundation:CalculatedValueMaterialization",
            &[property_filter],
            false,
            STARTUP_RECALC_PAGE_SIZE,
            offset,
            Some(&SortSpec {
                property_iri: "foundation:materializationSubject".into(),
                direction: SortDirection::Asc,
            }),
        )
        .map_err(|error| error.to_string())?;
    if marker_iris.is_empty() {
        return Ok((Vec::new(), 0));
    }

    let snapshot_tx = crate::owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?;
    let scanned_count = marker_iris.len();
    let mut markers = Vec::with_capacity(scanned_count);
    for marker_iri in marker_iris {
        let Some(instance_iri) =
            read_marker_iri(conn, &marker_iri, "foundation:materializationSubject")
        else {
            continue;
        };
        let Some(source_snapshot_tx) =
            read_marker_value(conn, &marker_iri, "foundation:sourceSnapshotTx")
                .and_then(|value| value.parse::<i64>().ok())
        else {
            // A malformed/incomplete provenance row is not sufficient grounds
            // to mass-recompute the legacy value.
            continue;
        };
        markers.push(StartupMaterializationMarker {
            instance_iri,
            source_snapshot_tx,
        });
    }
    if markers.is_empty() {
        return Ok((Vec::new(), scanned_count));
    }

    let dependencies = markers
        .iter()
        .map(|marker| {
            formula_startup_dependencies(conn, &marker.instance_iri, &property.property_iri)
                .into_iter()
                .map(|dependency| {
                    (
                        marker.instance_iri.clone(),
                        marker.source_snapshot_tx,
                        dependency,
                    )
                })
                .collect::<Vec<_>>()
        })
        .flatten()
        .collect::<Vec<_>>();
    let mut predicates = dependencies
        .iter()
        .map(|(_, _, (_, predicate))| predicate.clone())
        .collect::<Vec<_>>();
    predicates.sort();
    predicates.dedup();
    let minimum_source_tx = markers
        .iter()
        .map(|marker| marker.source_snapshot_tx)
        .min()
        .unwrap_or(snapshot_tx);
    let mut stale_instances = HashSet::new();

    for predicate_chunk in predicates.chunks(50) {
        let chunk = predicate_chunk.to_vec();
        let mut cursor: Option<PredicateReplayCursor> = None;
        loop {
            let page = crate::owl::replay_predicate_changes(
                conn,
                &chunk,
                minimum_source_tx,
                Some(snapshot_tx),
                cursor.as_ref(),
                STARTUP_REPLAY_PAGE_SIZE,
            )
            .map_err(|error| error.to_string())?;
            for change in &page.changes {
                // A global dependency (e.g. an aggregate member predicate)
                // can invalidate markers other than the changed subject.
                for (instance, source_tx, (subject, dependency_predicate)) in &dependencies {
                    if *source_tx < change.cursor.tx
                        && dependency_predicate == &change.cursor.predicate
                        && subject
                            .as_deref()
                            .is_none_or(|expected| expected == change.cursor.subject)
                    {
                        stale_instances.insert(instance.clone());
                    }
                }
            }
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Err("predicate replay indicated more rows without a cursor".into());
            }
        }
    }

    let now = now_millis();
    let domain = property.domains.first().cloned().unwrap_or_default();
    let class_label = fetch_label(conn, &domain);
    let jobs = markers
        .into_iter()
        .filter(|marker| stale_instances.contains(&marker.instance_iri))
        .map(|marker| NewFormulaRecalcJob {
            id: format!(
                "startup_{now}_{}_{}",
                property.property_iri.replace(':', "_"),
                marker.instance_iri.replace(':', "_")
            ),
            property_iri: property.property_iri.clone(),
            property_label: Some(property.property_label.clone()),
            class_iri: domain.clone(),
            class_label: Some(class_label.clone()),
            instance_iri: Some(marker.instance_iri),
            startup_batch_id: None,
            startup_total_work: None,
        })
        .collect();
    Ok((jobs, scanned_count))
}

/// Test helper for small fixtures. Runtime recovery uses the streaming scanner
/// below and never materializes the complete worklist.
#[cfg(test)]
pub async fn create_startup_recalc_jobs(
    executor: &crate::owl::DbExecutor,
) -> Result<Vec<NewFormulaRecalcJob>, String> {
    let properties = executor
        .read(|conn| startup_calculated_properties(conn))
        .await?;
    let mut jobs = HashMap::new();
    for property in properties {
        for domain in &property.domains {
            let page = executor
                .read({
                    let property = property.clone();
                    let domain = domain.clone();
                    move |conn| startup_missing_jobs_page(conn, &property, &domain)
                })
                .await?;
            for job in page {
                jobs.entry((job.property_iri.clone(), job.instance_iri.clone()))
                    .or_insert(job);
            }
        }
        let mut offset = 0;
        loop {
            let (page, scanned) = executor
                .read({
                    let property = property.clone();
                    move |conn| startup_stale_jobs_page(conn, &property, offset)
                })
                .await?;
            if scanned == 0 {
                break;
            }
            for job in page {
                jobs.entry((job.property_iri.clone(), job.instance_iri.clone()))
                    .or_insert(job);
            }
            offset += scanned;
        }
    }
    let mut jobs = jobs.into_values().collect::<Vec<_>>();
    let batch_id = uuid::Uuid::new_v4().to_string();
    let total = jobs.len();
    for job in &mut jobs {
        job.startup_batch_id = Some(batch_id.clone());
        job.startup_total_work = Some(total);
    }
    Ok(jobs)
}

async fn enqueue_startup_page<R: Runtime>(
    app: &tauri::AppHandle<R>,
    jobs: Vec<NewFormulaRecalcJob>,
    batch_id: &str,
) -> Result<(), String> {
    if jobs.is_empty() {
        return Ok(());
    }
    let worker = app
        .try_state::<FormulaWorker>()
        .ok_or_else(|| "formula worker is unavailable during startup recovery".to_string())?;
    let (completed_tx, completed_rx) = oneshot::channel();
    let barrier_id = worker.next_barrier_id.fetch_add(1, Ordering::AcqRel);
    worker
        .waiters
        .lock()
        .map_err(|error| format!("formula startup recovery waiters are unavailable: {error}"))?
        .insert(barrier_id, completed_tx);
    worker
        .remaining_jobs
        .lock()
        .map_err(|error| format!("formula startup recovery progress is unavailable: {error}"))?
        .insert(barrier_id, jobs.len());

    for mut job in jobs {
        job.startup_batch_id = Some(batch_id.to_string());
        // Exact total is intentionally unknown during streaming discovery.
        job.startup_total_work = None;
        if let Err(error) = worker
            .enqueue_waiting_for_capacity(job, vec![], vec![barrier_id])
            .await
        {
            fail_barriers(
                app,
                &[barrier_id],
                MaterializationTerminal::Failed(error.clone()),
            );
            return Err(error);
        }
    }
    match completed_rx.await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("{error:?}")),
        Err(error) => Err(error.to_string()),
    }
}

struct StartupRecoveryIds {
    trace_id: String,
    batch_id: String,
}

async fn run_startup_recovery_scan<R: Runtime>(
    app: &tauri::AppHandle<R>,
    executor: &crate::owl::DbExecutor,
    maintenance_status: Option<&super::StartupMaintenanceState>,
    recovery_ids: &StartupRecoveryIds,
    completed_work: &AtomicU64,
) -> Result<usize, String> {
    let properties = executor.read(startup_calculated_properties).await?;
    if properties.is_empty() {
        if let Some(status) = maintenance_status {
            status.publish(app, "complete", "recalculation_not_needed", None);
        }
        return Ok(0);
    }
    if let Some(status) = maintenance_status {
        status.publish(app, "running", "recalculating_formulas", None);
    }

    for property in properties {
        for domain in &property.domains {
            loop {
                let jobs = executor
                    .read({
                        let property = property.clone();
                        let domain = domain.clone();
                        move |conn| startup_missing_jobs_page(conn, &property, &domain)
                    })
                    .await?;
                if jobs.is_empty() {
                    break;
                }
                let count = jobs.len();
                enqueue_startup_page(app, jobs, &recovery_ids.batch_id).await?;
                completed_work.fetch_add(count as u64, Ordering::AcqRel);
            }
        }

        // Markers are ordered by the stable materialized subject. Process one
        // bounded set of stale pairs, then restart at offset zero because the
        // worker updates those markers as each result is committed.
        let mut offset = 0usize;
        loop {
            let (jobs, scanned) = executor
                .read({
                    let property = property.clone();
                    move |conn| startup_stale_jobs_page(conn, &property, offset)
                })
                .await?;
            if scanned == 0 {
                break;
            }
            if jobs.is_empty() {
                offset += scanned;
                continue;
            }
            let count = jobs.len();
            enqueue_startup_page(app, jobs, &recovery_ids.batch_id).await?;
            completed_work.fetch_add(count as u64, Ordering::AcqRel);
            // Temporal checkpoints remain in the scan after their timer is restored.
            offset = if property.temporal { offset + scanned } else { 0 };
        }
    }

    let completed = completed_work.load(Ordering::Acquire) as usize;
    emit_startup_batch_terminal(app, &recovery_ids.batch_id, completed, Ok(()));
    if let Some(status) = maintenance_status {
        status.publish(app, "complete", "recalculation_complete", None);
    }
    Ok(completed)
}

async fn run_startup_recovery_with_retry<R: Runtime>(
    app: &tauri::AppHandle<R>,
    executor: &crate::owl::DbExecutor,
    maintenance_status: Option<&super::StartupMaintenanceState>,
) -> Result<usize, String> {
    // Keep one identity for the entire retry lifecycle. Reusing the batch ID
    // lets the UI update the same activity instead of leaving an abandoned
    // batch visible when a transient database read restarts the scan.
    let recovery_ids = StartupRecoveryIds {
        trace_id: uuid::Uuid::new_v4().to_string(),
        batch_id: uuid::Uuid::new_v4().to_string(),
    };
    let started = std::time::Instant::now();
    let completed_work = AtomicU64::new(0);
    crate::diagnostics::log_backend(
        "info",
        &startup_recalc_log(&recovery_ids.trace_id, "start", None, None),
    );
    if let Some(status) = maintenance_status {
        status.publish(app, "running", "recalculating_formulas", None);
    }
    let completed = retry_transient_database_operation("startup recovery scan", || {
        run_startup_recovery_scan(
            app,
            executor,
            maintenance_status,
            &recovery_ids,
            &completed_work,
        )
    })
    .await?;
    crate::diagnostics::log_backend(
        "info",
        &startup_recalc_log(
            &recovery_ids.trace_id,
            "completed",
            Some(started.elapsed().as_millis()),
            Some(completed),
        ),
    );
    Ok(completed)
}

fn startup_recalc_log(
    trace_id: &str,
    phase: &str,
    duration_ms: Option<u128>,
    jobs: Option<usize>,
) -> String {
    format!(
        "[formula-startup-scan] {}",
        serde_json::json!({"pid": std::process::id(), "trace_id": trace_id, "phase": phase, "duration_ms": duration_ms, "jobs": jobs})
    )
}

pub fn spawn_startup_recovery<R: Runtime + 'static>(
    app: tauri::AppHandle<R>,
    executor: crate::owl::DbExecutor,
) {
    tauri::async_runtime::spawn(async move {
        let maintenance_status = app
            .try_state::<super::StartupMaintenanceState>()
            .map(|state| state.inner().clone());
        match run_startup_recovery_with_retry(&app, &executor, maintenance_status.as_ref()).await {
            Ok(_) => {}
            Err(error) => {
                crate::diagnostics::log_backend(
                    "error",
                    &format!("[FORMULA_WORKER] startup recovery scan failed: {error}"),
                );
                app.emit(
                    "formula-recalc-error",
                    serde_json::json!({"error": error.clone()}),
                )
                .ok();
                if let Some(status) = &maintenance_status {
                    status.publish(&app, "failed", "recalculating_formulas", Some(error));
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn startup_recalc_log_contains_only_aggregate_metadata() {
        let trace_id = uuid::Uuid::new_v4().to_string();
        for (phase, duration, count) in [
            ("start", None, None),
            ("completed", Some(42), Some(3)),
            ("failed", Some(7), None),
        ] {
            let log = super::startup_recalc_log(&trace_id, phase, duration, count);
            let value: serde_json::Value =
                serde_json::from_str(log.strip_prefix("[formula-startup-scan] ").unwrap()).unwrap();
            assert_eq!(value.as_object().unwrap().len(), 5);
            assert_eq!(value["trace_id"], trace_id);
            assert_eq!(value["phase"], phase);
            assert!(!log.contains("foundation:"));
            assert!(!log.contains("/Users/"));
        }
    }

    #[tokio::test]
    async fn transient_database_open_failure_retries_until_recovery() {
        let attempts = std::cell::Cell::new(0usize);
        let result = super::retry_transient_database_operation("test startup scan", || {
            let attempt = attempts.get() + 1;
            attempts.set(attempt);
            async move {
                if attempt == 1 {
                    Err("Database error: unable to open database file".to_string())
                } else {
                    Ok(17usize)
                }
            }
        })
        .await;

        assert_eq!(result, Ok(17));
        assert_eq!(attempts.get(), 2);
    }

    #[tokio::test]
    async fn startup_scan_retry_reuses_trace_and_batch_ids() {
        let recovery_ids = super::StartupRecoveryIds {
            trace_id: "stable-trace".into(),
            batch_id: "stable-batch".into(),
        };
        let attempts = std::cell::Cell::new(0usize);
        let observed_ids = std::cell::RefCell::new(Vec::new());

        let result = super::retry_transient_database_operation("test startup scan", || {
            let attempt = attempts.get() + 1;
            attempts.set(attempt);
            observed_ids
                .borrow_mut()
                .push((recovery_ids.trace_id.clone(), recovery_ids.batch_id.clone()));
            async move {
                if attempt == 1 {
                    Err("Database error: unable to open database file".to_string())
                } else {
                    Ok(())
                }
            }
        })
        .await;

        assert_eq!(result, Ok(()));
        assert_eq!(attempts.get(), 2);
        assert_eq!(
            observed_ids.borrow().as_slice(),
            &[
                ("stable-trace".into(), "stable-batch".into()),
                ("stable-trace".into(), "stable-batch".into()),
            ]
        );
    }

    #[test]
    fn transient_database_classifier_does_not_retry_semantic_formula_errors() {
        assert!(super::transient_database_error(
            "unable to open database file"
        ));
        assert!(super::transient_database_error(
            "SQLite_BUSY: database is locked"
        ));
        assert!(!super::transient_database_error(
            "Missing value for {{foundation:stepFinishedAt}}"
        ));
        assert!(!super::transient_database_error(
            "Property has no formula or aggregation"
        ));
    }

    #[test]
    fn formula_retry_backoff_is_bounded_and_increases() {
        assert!(super::retry_delay(2) > super::retry_delay(1));
        assert_eq!(super::retry_delay(100), super::FORMULA_RETRY_MAX_DELAY);
    }
    use super::*;

    fn setup_test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        setup_test_db_schema(&conn);
        conn
    }

    fn setup_test_db_schema(conn: &Connection) {
        conn.execute_batch("
            CREATE TABLE transactions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                origin TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE origins (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE
            );
            CREATE TABLE triples (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                subject TEXT NOT NULL,
                predicate TEXT NOT NULL,
                object TEXT,
                object_value TEXT,
                object_type TEXT NOT NULL,
                object_datatype TEXT,
                object_language TEXT,
                object_number REAL,
                object_integer INTEGER,
                object_datetime INTEGER,
                object_boolean INTEGER,
                tx INTEGER NOT NULL DEFAULT 0,
                origin_id INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL DEFAULT 0,
                retracted INTEGER NOT NULL DEFAULT 0,
                is_current INTEGER NOT NULL DEFAULT 1
            );
            CREATE VIEW IF NOT EXISTS triples_current AS
            SELECT subject, predicate, object, object_value, object_datatype, object_language,
                   object_number, object_integer, object_boolean, tx, origin_id, object_type, created_at
            FROM triples
            WHERE is_current = 1 AND retracted = 0;
        ").unwrap();
    }

    #[test]
    fn recursively_enqueued_jobs_increase_the_same_barrier_and_missing_barrier_fails() {
        let app = tauri::test::mock_app();
        let (sender, _receiver) = mpsc::channel(1);
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::from([(17, 2)])),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        app.manage(worker);

        register_barrier_jobs(&app.handle(), &[17], 3).unwrap();
        assert_eq!(
            app.state::<FormulaWorker>()
                .remaining_jobs
                .lock()
                .unwrap()
                .get(&17),
            Some(&5)
        );
        assert!(register_barrier_jobs(&app.handle(), &[18], 1).is_err());
    }

    #[tokio::test]
    async fn worker_panic_is_reported_by_supervisor_to_waiting_barrier() {
        let app = tauri::test::mock_app();
        let (sender, _receiver) = mpsc::channel(1);
        let (waiter, receiver) = oneshot::channel();
        let (waiter_two, receiver_two) = oneshot::channel();
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::from([(23, waiter), (24, waiter_two)])),
            remaining_jobs: Mutex::new(HashMap::from([(23, 1), (24, 1)])),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        app.manage(worker);
        let worker_task = tauri::async_runtime::spawn(async {
            panic!("simulated formula worker panic");
        });
        supervise_worker(app.handle().clone(), worker_task).await;

        for terminal in [
            receiver.await.unwrap().unwrap_err(),
            receiver_two.await.unwrap().unwrap_err(),
        ] {
            match terminal {
                MaterializationTerminal::Failed(reason) => {
                    assert!(reason.starts_with("formula worker terminated unexpectedly:"));
                    assert!(reason.contains("simulated formula worker panic"));
                }
                MaterializationTerminal::Cancelled(reason) => {
                    panic!("worker panic was reported as cancellation: {reason}")
                }
            }
        }
        assert!(app
            .state::<FormulaWorker>()
            .remaining_jobs
            .lock()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn duplicate_formula_jobs_coalesce_and_preserve_barrier_subscribers() {
        let (sender, mut receiver) = mpsc::channel(4);
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        let make_job = || NewFormulaRecalcJob {
            id: "formula-1".into(),
            property_iri: "foundation:total".into(),
            property_label: Some("Total".into()),
            class_iri: "foundation:Account".into(),
            class_label: Some("Account".into()),
            instance_iri: Some("foundation:Account_1".into()),
            startup_batch_id: None,
            startup_total_work: None,
        };
        worker.enqueue(make_job(), vec![], vec![1]).unwrap();
        worker.enqueue(make_job(), vec![], vec![2]).unwrap();

        assert!(receiver.try_recv().is_ok());
        assert!(receiver.try_recv().is_err());
        let key = (
            "foundation:total".to_string(),
            Some("foundation:Account_1".to_string()),
            0,
        );
        let scheduled = worker.scheduled_jobs.lock().unwrap();
        let subscribers = scheduled.get(&key).unwrap();
        assert_eq!(subscribers.barrier_ids, HashSet::from([1, 2]));
        assert!(!subscribers.rerun_requested);
        drop(scheduled);

        worker.register_job(key.clone());
        worker.enqueue(make_job(), vec![], vec![3]).unwrap();
        assert!(worker.scheduled_jobs.lock().unwrap()[&key].rerun_requested);
    }

    #[tokio::test]
    async fn startup_enqueue_waits_for_capacity_and_coalesces_duplicates() {
        let (sender, mut receiver) = mpsc::channel(1024);
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        let make_job = |index: usize| NewFormulaRecalcJob {
            id: format!("job-{index}"),
            property_iri: format!("test:property-{index}"),
            property_label: None,
            class_iri: "test:Class".into(),
            class_label: None,
            instance_iri: None,
            startup_batch_id: None,
            startup_total_work: None,
        };
        for index in 0..1024 {
            worker
                .enqueue_waiting_for_capacity(make_job(index), vec![], vec![1])
                .await
                .unwrap();
        }
        let pending = worker.enqueue_waiting_for_capacity(make_job(1024), vec![], vec![1]);
        tokio::pin!(pending);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut pending)
                .await
                .is_err()
        );
        receiver.recv().await.unwrap();
        pending.await.unwrap();
        receiver.recv().await.unwrap();
        worker
            .enqueue_waiting_for_capacity(make_job(1024), vec![], vec![2])
            .await
            .unwrap();
        let key = ("test:property-1024".to_string(), None, 0);
        assert_eq!(
            worker.scheduled_jobs.lock().unwrap()[&key].barrier_ids,
            HashSet::from([1, 2])
        );
        assert_eq!(receiver.len(), 1023);
    }

    #[test]
    fn pending_formula_queue_is_bounded_and_requests_recovery_on_overflow() {
        let (sender, _receiver) = mpsc::channel(1);
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        let make_job = |index: usize| NewFormulaRecalcJob {
            id: format!("overflow-{index}"),
            property_iri: format!("test:property-{index}"),
            property_label: None,
            class_iri: "test:Class".into(),
            class_label: None,
            instance_iri: Some(format!("test:instance-{index}")),
            startup_batch_id: None,
            startup_total_work: None,
        };
        for index in 0..FORMULA_WORKER_PENDING_CAPACITY + 1 {
            worker.enqueue(make_job(index), vec![], vec![]).unwrap();
        }
        let overflow = worker.enqueue(
            make_job(FORMULA_WORKER_PENDING_CAPACITY + 1),
            vec![],
            vec![],
        );

        assert!(overflow.is_err());
        assert_eq!(
            worker.pending_commands.lock().unwrap().len(),
            FORMULA_WORKER_PENDING_CAPACITY
        );
        assert!(worker.recovery_requested.load(Ordering::Acquire));
    }

    #[test]
    fn enqueue_defers_overflow_until_bounded_channel_has_capacity() {
        let (sender, mut receiver) = mpsc::channel(1);
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        let make_job = |id: &str| NewFormulaRecalcJob {
            id: id.into(),
            property_iri: format!("test:{id}"),
            property_label: None,
            class_iri: "test:Class".into(),
            class_label: None,
            instance_iri: Some("test:instance".into()),
            startup_batch_id: None,
            startup_total_work: None,
        };

        worker.enqueue(make_job("first"), vec![], vec![1]).unwrap();
        worker
            .enqueue(make_job("deferred"), vec![], vec![1])
            .unwrap();
        worker
            .enqueue(make_job("deferred"), vec![], vec![2])
            .unwrap();

        assert_eq!(receiver.len(), 1);
        assert_eq!(worker.pending_commands.lock().unwrap().len(), 1);
        assert_eq!(worker.scheduled_jobs.lock().unwrap().len(), 2);
        let deferred_key = (
            "test:deferred".to_string(),
            Some("test:instance".to_string()),
            0,
        );
        assert_eq!(
            worker.scheduled_jobs.lock().unwrap()[&deferred_key].barrier_ids,
            HashSet::from([1, 2])
        );
        assert!(!worker.scheduled_jobs.lock().unwrap()[&deferred_key].rerun_requested);

        receiver.try_recv().unwrap();
        worker.flush_pending_commands();

        assert_eq!(receiver.len(), 1);
        assert!(worker.pending_commands.lock().unwrap().is_empty());
        let Some(WorkerCommand::EnqueueCorrelated { job, .. }) = receiver.try_recv().ok() else {
            panic!("deferred formula job was not moved into the channel");
        };
        assert_eq!(job.id, "deferred");
        assert!(receiver.try_recv().is_err());
        let subscribers = worker.finish_job(&deferred_key, None);
        assert!(!subscribers.rerun_requested);
    }

    #[test]
    fn class_wide_recalculation_coalesces_thousands_of_instance_dependents() {
        let mut generated = Vec::new();
        for instance in 0..10_000 {
            for property in 0..3 {
                generated.push(FormulaJobIntent {
                    id: format!("instance-{instance}-property-{property}"),
                    property_iri: format!("test:dependent-{property}"),
                    property_label: None,
                    class_iri: format!("test:DependentClass{property}"),
                    class_label: None,
                    instance_iri: Some(format!("test:dependent-instance-{instance}")),
                });
            }
        }

        let mut seen = HashSet::new();
        let coalesced = coalesce_class_wide_dependents(generated, &mut seen);

        assert_eq!(coalesced.len(), 3);
        assert!(coalesced.iter().all(|job| job.instance_iri.is_none()));
        assert_eq!(
            coalesced
                .iter()
                .map(|job| job.property_iri.as_str())
                .collect::<HashSet<_>>(),
            HashSet::from(["test:dependent-0", "test:dependent-1", "test:dependent-2"])
        );
    }

    #[test]
    fn cancellation_advances_generation_for_subsequent_formula_jobs() {
        let (sender, mut receiver) = mpsc::channel(2);
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::new()),
            remaining_jobs: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        let make_job = || NewFormulaRecalcJob {
            id: "formula-1".into(),
            property_iri: "foundation:total".into(),
            property_label: None,
            class_iri: "foundation:Account".into(),
            class_label: None,
            instance_iri: None,
            startup_batch_id: None,
            startup_total_work: None,
        };
        worker.enqueue(make_job(), vec![], vec![]).unwrap();
        assert!(worker.is_generation_current("foundation:total", 0));
        worker.cancel_property("foundation:total");
        assert!(!worker.is_generation_current("foundation:total", 0));
        assert!(worker.is_generation_current("foundation:total", 1));
        worker.enqueue(make_job(), vec![], vec![]).unwrap();

        assert!(matches!(
            receiver.try_recv().unwrap(),
            WorkerCommand::Enqueue { generation: 0, .. }
        ));
        assert!(matches!(
            receiver.try_recv().unwrap(),
            WorkerCommand::Enqueue { generation: 1, .. }
        ));
    }

    #[tokio::test]
    async fn startup_rescan_reconstructs_calculated_work_from_ontology() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("formula-startup-rescan.db");
        let conn = Connection::open(&db_path).unwrap();
        setup_test_db_schema(&conn);
        conn.execute("INSERT INTO origins (name) VALUES ('test')", [])
            .unwrap();
        triple(
            &conn,
            "foundation:Account_1",
            "rdf:type",
            Some("foundation:Account"),
            None,
        );
        triple(
            &conn,
            "foundation:balance",
            "rdfs:domain",
            Some("foundation:Account"),
            None,
        );
        triple(
            &conn,
            "foundation:balance",
            "foundation:formula",
            None,
            Some("{{foundation:amount}}"),
        );
        let executor = crate::owl::DbExecutor::new(conn, db_path);

        let jobs = create_startup_recalc_jobs(&executor).await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].property_iri, "foundation:balance");
        assert_eq!(
            jobs[0].instance_iri.as_deref(),
            Some("foundation:Account_1")
        );
    }

    #[test]
    fn formula_startup_only_queues_missing_or_stamped_stale_values() {
        let conn = setup_test_db();
        let instance = "test:instance";
        let property = "test:computed";
        triple(
            &conn,
            property,
            "foundation:formula",
            None,
            Some("{{test:input}} * 2"),
        );
        triple(&conn, property, "rdfs:domain", Some("test:Class"), None);
        triple(&conn, instance, "rdf:type", Some("test:Class"), None);

        assert!(
            formula_needs_startup_recalc(&conn, instance, property),
            "missing outputs are eligible"
        );
        triple(&conn, instance, property, None, Some("10"));
        assert!(
            !formula_needs_startup_recalc(&conn, instance, property),
            "legacy results without provenance stay unchanged"
        );

        let record =
            crate::core_ontology::materialization::formula_materialization_iri(instance, property);
        triple(
            &conn,
            &record,
            "rdf:type",
            Some("foundation:CalculatedValueMaterialization"),
            None,
        );
        triple(
            &conn,
            &record,
            "foundation:materializationSubject",
            Some(instance),
            None,
        );
        triple(
            &conn,
            &record,
            "foundation:materializationProperty",
            Some(property),
            None,
        );
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,tx) VALUES (?1,'foundation:sourceSnapshotTx','0','literal','xsd:integer',0)",
            [&record],
        ).unwrap();
        assert!(
            !formula_needs_startup_recalc(&conn, instance, property),
            "unchanged stamped values are skipped"
        );

        insert_test_fact(&conn, 1, instance, "test:input", "5", false);
        assert!(
            formula_needs_startup_recalc(&conn, instance, property),
            "a dependency addition after the source snapshot invalidates the result"
        );

        insert_test_fact(&conn, 2, instance, "test:input", "5", true);
        assert!(
            formula_needs_startup_recalc(&conn, instance, property),
            "a later retraction invalidates the result"
        );
    }

    #[test]
    fn awaiting_input_marker_suppresses_retry_until_dependency_changes() {
        let conn = setup_test_db();
        let instance = "test:instance";
        let property = "test:computed";
        triple(
            &conn,
            property,
            "foundation:formula",
            None,
            Some("{{test:input}} * 2"),
        );
        triple(&conn, property, "rdfs:domain", Some("test:Class"), None);
        triple(&conn, instance, "rdf:type", Some("test:Class"), None);
        let marker =
            crate::core_ontology::materialization::formula_materialization_iri(instance, property);
        triple(
            &conn,
            &marker,
            "foundation:materializationState",
            None,
            Some("awaiting_input"),
        );
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,tx) VALUES (?1,'foundation:sourceSnapshotTx','0','literal','xsd:integer',0)",
            [&marker],
        ).unwrap();
        assert!(formula_is_waiting_without_new_inputs(
            &conn, instance, property
        ));
        insert_test_fact(&conn, 1, instance, "test:input", "8", false);
        assert!(!formula_is_waiting_without_new_inputs(
            &conn, instance, property
        ));
    }

    #[test]
    fn startup_stale_marker_replay_finds_retracted_dependency_changes() {
        let conn = setup_test_db();
        conn.execute_batch("CREATE INDEX idx_tx ON triples(tx)")
            .unwrap();
        let instance = "test:instance";
        let property = StartupCalculatedProperty {
            temporal: false,
            property_iri: "test:computed".into(),
            domains: vec!["test:Class".into()],
            property_label: "Computed".into(),
        };
        triple(
            &conn,
            &property.property_iri,
            "foundation:formula",
            None,
            Some("{{test:input}} * 2"),
        );
        triple(
            &conn,
            &property.property_iri,
            "rdfs:domain",
            Some("test:Class"),
            None,
        );
        triple(&conn, instance, "rdf:type", Some("test:Class"), None);
        triple(&conn, instance, &property.property_iri, None, Some("10"));

        let marker = crate::core_ontology::materialization::formula_materialization_iri(
            instance,
            &property.property_iri,
        );
        triple(
            &conn,
            &marker,
            "rdf:type",
            Some("foundation:CalculatedValueMaterialization"),
            None,
        );
        triple(
            &conn,
            &marker,
            "foundation:materializationSubject",
            Some(instance),
            None,
        );
        triple(
            &conn,
            &marker,
            "foundation:materializationProperty",
            Some(&property.property_iri),
            None,
        );
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,tx) VALUES (?1,'foundation:sourceSnapshotTx','0','literal','xsd:integer',0)",
            [&marker],
        ).unwrap();
        insert_test_fact(&conn, 1, instance, "test:input", "5", false);
        insert_test_fact(&conn, 2, instance, "test:input", "5", true);

        let (stale, scanned) = startup_stale_jobs_page(&conn, &property, 0).unwrap();
        assert_eq!(scanned, 1);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].instance_iri.as_deref(), Some(instance));
    }

    #[tokio::test]
    async fn startup_scan_groups_instances_by_calculated_property_domain() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("formula-startup-grouped-scan.db");
        let conn = Connection::open(&db_path).unwrap();
        setup_test_db_schema(&conn);
        conn.execute("INSERT INTO origins (name) VALUES ('test')", [])
            .unwrap();

        for (instance, class) in [
            ("foundation:Account_1", "foundation:Account"),
            ("foundation:Account_2", "foundation:Account"),
            ("foundation:Account_2", "foundation:Person"),
            ("foundation:Person_1", "foundation:Person"),
        ] {
            triple(&conn, instance, "rdf:type", Some(class), None);
        }
        for (property, domain, calculated_predicate, expression) in [
            (
                "foundation:balance",
                "foundation:Account",
                "foundation:formula",
                "{{foundation:amount}}",
            ),
            (
                "foundation:score",
                "foundation:Person",
                "foundation:aggregation",
                "CONTAR({{foundation:hasTask}})",
            ),
            (
                "foundation:sharedTotal",
                "foundation:Account",
                "foundation:formula",
                "{{foundation:amount}}",
            ),
            (
                "foundation:sharedTotal",
                "foundation:Person",
                "foundation:formula",
                "{{foundation:amount}}",
            ),
        ] {
            triple(&conn, property, "rdfs:domain", Some(domain), None);
            triple(
                &conn,
                property,
                calculated_predicate,
                None,
                Some(expression),
            );
        }
        for (iri, label) in [
            ("foundation:Account", "Account"),
            ("foundation:Person", "Person"),
            ("foundation:balance", "Balance"),
            ("foundation:score", "Score"),
            ("foundation:sharedTotal", "Shared total"),
        ] {
            triple(&conn, iri, "rdfs:label", None, Some(label));
        }

        let executor = crate::owl::DbExecutor::new(conn, db_path);
        let jobs = create_startup_recalc_jobs(&executor).await.unwrap();
        let pairs = jobs
            .into_iter()
            .map(|job| {
                (
                    job.property_iri,
                    job.instance_iri.unwrap(),
                    job.class_iri,
                    job.property_label.unwrap(),
                )
            })
            .collect::<HashSet<_>>();

        let expected = HashSet::from([
            (
                "foundation:balance".to_string(),
                "foundation:Account_1".to_string(),
                "foundation:Account".to_string(),
                "Balance".to_string(),
            ),
            (
                "foundation:sharedTotal".to_string(),
                "foundation:Account_1".to_string(),
                "foundation:Account".to_string(),
                "Shared total".to_string(),
            ),
            (
                "foundation:balance".to_string(),
                "foundation:Account_2".to_string(),
                "foundation:Account".to_string(),
                "Balance".to_string(),
            ),
            (
                "foundation:sharedTotal".to_string(),
                "foundation:Account_2".to_string(),
                "foundation:Account".to_string(),
                "Shared total".to_string(),
            ),
            (
                "foundation:score".to_string(),
                "foundation:Account_2".to_string(),
                "foundation:Person".to_string(),
                "Score".to_string(),
            ),
            (
                "foundation:score".to_string(),
                "foundation:Person_1".to_string(),
                "foundation:Person".to_string(),
                "Score".to_string(),
            ),
            (
                "foundation:sharedTotal".to_string(),
                "foundation:Person_1".to_string(),
                "foundation:Person".to_string(),
                "Shared total".to_string(),
            ),
        ]);
        assert_eq!(pairs, expected, "startup grouping must preserve class/domain matches and deduplicate each property-instance job");
    }

    #[test]
    fn startup_missing_discovery_requeries_first_page_without_skipping() {
        let conn = setup_test_db();
        let property = StartupCalculatedProperty {
            temporal: false,
            property_iri: "test:computed".into(),
            domains: vec!["test:Class".into()],
            property_label: "Computed".into(),
        };
        triple(
            &conn,
            &property.property_iri,
            "foundation:formula",
            None,
            Some("{{test:value}}"),
        );
        triple(
            &conn,
            &property.property_iri,
            "rdfs:domain",
            Some("test:Class"),
            None,
        );
        for index in 0..(STARTUP_RECALC_PAGE_SIZE + 2) {
            triple(
                &conn,
                &format!("test:instance-{index:03}"),
                "rdf:type",
                Some("test:Class"),
                None,
            );
        }

        let first_page = startup_missing_jobs_page(&conn, &property, "test:Class").unwrap();
        assert_eq!(first_page.len(), STARTUP_RECALC_PAGE_SIZE);
        for job in &first_page {
            triple(
                &conn,
                job.instance_iri.as_deref().unwrap(),
                &property.property_iri,
                None,
                Some("0"),
            );
        }

        let second_page = startup_missing_jobs_page(&conn, &property, "test:Class").unwrap();
        assert_eq!(second_page.len(), 2);
        assert_ne!(
            first_page
                .iter()
                .map(|job| job.instance_iri.as_deref().unwrap())
                .collect::<HashSet<_>>(),
            second_page
                .iter()
                .map(|job| job.instance_iri.as_deref().unwrap())
                .collect::<HashSet<_>>(),
            "requerying the first missing page after persistence must make progress without offset skips"
        );
    }

    #[test]
    fn formula_progress_serializes_source_correlation_in_camel_case() {
        let event = FormulaProgressEvent {
            job_id: "job".to_string(),
            property_iri: "foundation:total".to_string(),
            property_label: "Total".to_string(),
            class_iri: "foundation:Account".to_string(),
            class_label: "Account".to_string(),
            percent: Some(50),
            status: "running".to_string(),
            error: None,
            source_entity_iri: Some("foundation:Conversation_1".to_string()),
            source_update_id: Some("foundation:Conversation_1@42".to_string()),
            source_tx: Some(42),
            startup_batch_id: None,
            startup_total_work: None,
            startup_batch_terminal: None,
        };
        let payload = serde_json::to_value(event).unwrap();

        assert_eq!(payload["sourceEntityIri"], "foundation:Conversation_1");
        assert_eq!(payload["sourceUpdateId"], "foundation:Conversation_1@42");
        assert_eq!(payload["sourceTx"], 42);
        assert_eq!(payload["percent"], 50);
        assert!(payload.get("error").is_none());
    }

    #[test]
    fn formula_progress_can_be_indeterminate_and_report_terminal_failure() {
        let event = FormulaProgressEvent {
            job_id: "job".to_string(),
            property_iri: "foundation:total".to_string(),
            property_label: "Total".to_string(),
            class_iri: "foundation:Account".to_string(),
            class_label: "Account".to_string(),
            percent: None,
            status: "failed".to_string(),
            error: Some("Calculation failed".to_string()),
            source_entity_iri: None,
            source_update_id: None,
            source_tx: None,
            startup_batch_id: None,
            startup_total_work: None,
            startup_batch_terminal: None,
        };
        let payload = serde_json::to_value(event).unwrap();
        assert!(payload.get("percent").is_none());
        assert_eq!(payload["status"], "failed");
        assert_eq!(payload["error"], "Calculation failed");
    }

    #[tokio::test]
    async fn cancelled_empty_class_job_propagates_to_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cancelled-job.sqlite");
        let conn = foundation_core::eavto::initialize_db(&path).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, path);
        let app = tauri::test::mock_app();
        let (sender, _) = mpsc::channel(1);
        let (waiter, receiver) = oneshot::channel();
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::from([(1, waiter)])),
            remaining_jobs: Mutex::new(HashMap::from([(1, 1)])),
            next_barrier_id: AtomicU64::new(2),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        worker.cancel_property("test:total");
        app.manage(worker);
        let job = cancel_and_create_property_job(&executor, "test:total")
            .await
            .unwrap();
        let result = process_job(app.handle(), &executor, &job, 0, &[], &[1]).await;
        let terminal = result.expect_err("cancelled job must not complete");
        fail_barriers(app.handle(), &[1], terminal);
        assert!(matches!(
            receiver.await.unwrap(),
            Err(MaterializationTerminal::Cancelled(_))
        ));
    }

    #[tokio::test]
    async fn formula_barrier_preserves_cancelled_terminal_and_blocks_dependent_step() {
        let app = tauri::test::mock_app();
        let (sender, _receiver) = mpsc::channel(1);
        let (cancelled_tx, cancelled_rx) = oneshot::channel();
        let (failed_tx, failed_rx) = oneshot::channel();
        let worker = FormulaWorker {
            sender,
            pending_commands: Mutex::new(VecDeque::new()),
            recovery_requested: AtomicBool::new(false),
            waiters: Mutex::new(HashMap::from([(31, cancelled_tx), (32, failed_tx)])),
            remaining_jobs: Mutex::new(HashMap::from([(31, 1), (32, 1)])),
            next_barrier_id: AtomicU64::new(1),
            active_jobs: Mutex::new(HashSet::new()),
            property_generations: Mutex::new(HashMap::new()),
            formula_errors: Mutex::new(HashMap::new()),
            scheduled_jobs: Mutex::new(HashMap::new()),
            temporal_wakes: Mutex::new(HashMap::new()),
        };
        app.manage(worker);

        fail_barriers(
            app.handle(),
            &[31],
            MaterializationTerminal::Cancelled("job cancelled".to_string()),
        );
        fail_barriers(
            app.handle(),
            &[32],
            MaterializationTerminal::Failed("job failed".to_string()),
        );

        let cancelled = cancelled_rx.await.unwrap();
        let failed = failed_rx.await.unwrap();
        assert_eq!(
            cancelled,
            Err(MaterializationTerminal::Cancelled(
                "job cancelled".to_string()
            ))
        );
        assert_eq!(
            failed,
            Err(MaterializationTerminal::Failed("job failed".to_string()))
        );

        let mut dependent_started = false;
        if cancelled.is_ok() {
            dependent_started = true;
        }
        assert!(!dependent_started);
    }

    #[test]
    fn test_now_millis_is_positive() {
        assert!(now_millis() > 0);
    }

    #[test]
    fn test_now_millis_increases_over_time() {
        let t1 = now_millis();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let t2 = now_millis();
        assert!(t2 >= t1);
    }

    #[test]
    fn test_create_reverse_aggregation_recalc_jobs_creates_job_for_parent() {
        let conn = setup_test_db();

        conn.execute(
            "INSERT INTO triples (subject, predicate, object_value, object_type, origin_id, tx, created_at, retracted) \
             VALUES ('p:total', 'foundation:aggregation', 'SOMA({{p:hasItem}}.p:subVal)', 'literal', 1, 1, 0, 0)",
            [],
        ).unwrap();

        conn.execute(
            "INSERT INTO triples (subject, predicate, object, object_type, origin_id, tx, created_at, retracted) \
             VALUES ('inst:parent', 'p:hasItem', 'inst:child1', 'iri', 1, 1, 0, 0)",
            [],
        ).unwrap();

        let jobs = collect_reverse_aggregation_recalc_jobs(&conn, "inst:child1", "p:subVal");
        assert!(
            !jobs.is_empty(),
            "expected at least one recalc job for parent"
        );
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].instance_iri.as_deref(), Some("inst:parent"));
        assert_eq!(jobs[0].property_iri, "p:total");
    }

    #[test]
    fn initial_relation_change_enqueues_count_for_related_owner() {
        let conn = setup_test_db();
        let formula = r#"CONTAR({{test:scope}}) FILTER {"filters":[{"propertyIri":"test:kind","operator":"eq","value":"message"},{"propertyIri":"test:status","operator":"neq","value":"test:skipped"}]}"#;
        let insert_iri = |subject: &str, predicate: &str, object: &str| {
            conn.execute(
                "INSERT INTO triples (subject,predicate,object,object_type,origin_id,tx,created_at,retracted,is_current) VALUES (?1,?2,?3,'iri',1,1,0,0,1)",
                rusqlite::params![subject, predicate, object],
            )
            .unwrap();
        };
        let insert_literal = |subject: &str, predicate: &str, value: &str| {
            conn.execute(
                "INSERT INTO triples (subject,predicate,object_value,object_type,origin_id,tx,created_at,retracted,is_current) VALUES (?1,?2,?3,'literal',1,1,0,0,1)",
                rusqlite::params![subject, predicate, value],
            )
            .unwrap();
        };
        insert_iri("test:pendingCount", "rdfs:domain", "test:ImportScope");
        insert_literal("test:pendingCount", "foundation:aggregation", formula);
        insert_iri("test:scope", "rdfs:domain", "test:RawEvent");
        insert_iri("test:scope", "rdfs:range", "test:ImportScope");
        insert_iri("test:import", "rdf:type", "test:ImportScope");
        insert_iri("test:event", "rdf:type", "test:RawEvent");
        insert_iri("test:event", "test:scope", "test:import");
        insert_iri("test:rawCount", "rdfs:domain", "test:RawEvent");
        insert_literal(
            "test:rawCount",
            "foundation:aggregation",
            "CONTAR({{test:scope}})",
        );

        let jobs = collect_instance_recalc_job_intents(&conn, "test:event", "test:scope", None);
        assert!(
            jobs.iter().any(|job| {
                job.property_iri == "test:pendingCount"
                    && job.instance_iri.as_deref() == Some("test:import")
            }),
            "initial relation must enqueue the owner's filtered count: {jobs:?}"
        );

        let class_jobs = collect_instance_recalc_job_intents(&conn, "test:event", "rdf:type", None);
        assert!(
            class_jobs.iter().any(|job| {
                job.property_iri == "test:rawCount"
                    && job.instance_iri.as_deref() == Some("test:event")
            }),
            "new type membership must initialize calculated properties: {class_jobs:?}"
        );
    }

    fn insert_test_fact(
        conn: &Connection,
        tx: i64,
        subject: &str,
        predicate: &str,
        object: &str,
        retracted: bool,
    ) {
        conn.execute(
            "INSERT INTO triples (subject, predicate, object, object_type, tx, retracted, is_current) VALUES (?1, ?2, ?3, 'iri', ?4, ?5, ?6)",
            rusqlite::params![subject, predicate, object, tx, retracted, !retracted],
        )
        .unwrap();
    }

    fn setup_inverse_count_transfer() -> Connection {
        let conn = setup_test_db();
        // Owner entities must exist so the scheduler can enqueue their calculations.
        insert_test_fact(&conn, 0, "test:owner_a", "rdf:type", "test:Owner", false);
        insert_test_fact(&conn, 0, "test:owner_b", "rdf:type", "test:Owner", false);
        insert_test_fact(&conn, 0, "test:item", "rdf:type", "test:Item", false);
        insert_test_fact(&conn, 0, "test:total", "rdfs:domain", "test:Owner", false);
        insert_test_fact(&conn, 0, "test:items", "rdfs:domain", "test:Item", false);
        conn.execute(
            "INSERT INTO triples (subject, predicate, object_value, object_type, tx) VALUES ('test:total', 'foundation:aggregation', 'CONTAR({{test:items}})', 'literal', 0)",
            [],
        )
        .unwrap();

        // Snapshot 1: item belongs to A. Snapshot 2: it was removed from A and added to B.
        insert_test_fact(&conn, 1, "test:item", "test:items", "test:owner_a", false);
        insert_test_fact(&conn, 2, "test:item", "test:items", "test:owner_a", true);
        insert_test_fact(&conn, 2, "test:item", "test:items", "test:owner_b", false);
        conn
    }

    #[test]
    fn inverse_count_relation_change_schedules_old_and_new_owners_once() {
        let conn = setup_inverse_count_transfer();

        let intents =
            collect_instance_recalc_job_intents(&conn, "test:item", "test:items", Some((1, 2)));
        let mut owners = intents
            .iter()
            .filter(|intent| intent.property_iri == "test:total")
            .filter_map(|intent| intent.instance_iri.as_deref())
            .collect::<Vec<_>>();
        owners.sort_unstable();

        assert_eq!(owners, vec!["test:owner_a", "test:owner_b"]);
    }

    #[test]
    fn inverse_count_relation_removal_schedules_old_owner_and_noop_is_deduplicated() {
        let conn = setup_test_db();
        insert_test_fact(&conn, 0, "test:owner_a", "rdf:type", "test:Owner", false);
        insert_test_fact(&conn, 0, "test:item", "rdf:type", "test:Item", false);
        insert_test_fact(&conn, 0, "test:total", "rdfs:domain", "test:Owner", false);
        insert_test_fact(&conn, 0, "test:items", "rdfs:domain", "test:Item", false);
        conn.execute(
            "INSERT INTO triples (subject, predicate, object_value, object_type, tx) VALUES ('test:total', 'foundation:aggregation', 'CONTAR({{test:items}})', 'literal', 0)",
            [],
        )
        .unwrap();
        insert_test_fact(&conn, 1, "test:item", "test:items", "test:owner_a", false);
        insert_test_fact(&conn, 2, "test:item", "test:items", "test:owner_a", true);

        let intents =
            collect_instance_recalc_job_intents(&conn, "test:item", "test:items", Some((1, 2)));
        let owners = intents
            .iter()
            .filter(|intent| intent.property_iri == "test:total")
            .filter_map(|intent| intent.instance_iri.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(owners, vec!["test:owner_a"]);

        // Retrying the same committed write range schedules each surviving owner only once.
        let repeated =
            collect_instance_recalc_job_intents(&conn, "test:item", "test:items", Some((2, 2)));
        let repeated_owners = repeated
            .iter()
            .filter(|intent| intent.property_iri == "test:total")
            .filter_map(|intent| intent.instance_iri.as_deref())
            .collect::<Vec<_>>();
        assert!(repeated_owners.is_empty());
    }

    #[test]
    fn conditional_count_filter_status_change_schedules_related_owner() {
        let conn = setup_test_db();
        insert_test_fact(&conn, 1, "test:source", "rdf:type", "test:DataSource", false);
        insert_test_fact(&conn, 1, "test:raw", "rdf:type", "test:RawDataRecord", false);
        insert_test_fact(&conn, 1, "test:belongsToDataSource", "rdfs:domain", "test:RawDataRecord", false);
        insert_test_fact(&conn, 1, "test:belongsToDataSource", "rdfs:range", "test:DataSource", false);
        insert_test_fact(&conn, 1, "test:pendingCount", "rdfs:domain", "test:DataSource", false);
        insert_test_fact(&conn, 1, "test:raw", "test:belongsToDataSource", "test:source", false);
        insert_test_fact(&conn, 1, "test:raw", "test:hasStatus", "test:Pending", false);
        conn.execute(
            "INSERT INTO triples (subject, predicate, object_value, object_type, tx) VALUES ('test:pendingCount', 'foundation:aggregation', ?1, 'literal', 1)",
            [r#"CONTAR({{test:belongsToDataSource}}) FILTER {"filters":[{"propertyIri":"test:hasStatus","operator":"eq","value":"test:Pending"}]}"#],
        ).unwrap();

        let jobs = collect_instance_recalc_job_intents(
            &conn,
            "test:raw",
            "test:hasStatus",
            Some((1, 2)),
        );
        assert!(jobs.iter().any(|job| {
            job.property_iri == "test:pendingCount"
                && job.instance_iri.as_deref() == Some("test:source")
        }), "a changed filter predicate must schedule the owning DataSource count: {jobs:?}");

        let noop = collect_instance_recalc_job_intents(
            &conn,
            "test:raw",
            "test:hasStatus",
            Some((2, 2)),
        );
        assert!(noop.is_empty(), "a no-op transaction range must not enqueue work: {noop:?}");
    }

    fn triple(
        conn: &Connection,
        subject: &str,
        predicate: &str,
        object: Option<&str>,
        value: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO triples (subject, predicate, object, object_value, object_type) \
             VALUES (?, ?, ?, ?, ?)",
            rusqlite::params![
                subject,
                predicate,
                object,
                value,
                if object.is_some() { "iri" } else { "literal" },
            ],
        )
        .unwrap();
    }

    #[test]
    fn class_discovery_queues_every_calculated_property_of_the_instance_class() {
        let conn = setup_test_db();
        triple(
            &conn,
            "foundation:Run_1",
            "rdf:type",
            Some("foundation:Run"),
            None,
        );
        triple(
            &conn,
            "foundation:total",
            "rdfs:domain",
            Some("foundation:Run"),
            None,
        );
        triple(
            &conn,
            "foundation:total",
            "foundation:formula",
            None,
            Some("{{foundation:a}} + {{foundation:b}}"),
        );
        triple(
            &conn,
            "foundation:seen",
            "rdfs:domain",
            Some("foundation:Run"),
            None,
        );
        triple(
            &conn,
            "foundation:seen",
            "foundation:aggregation",
            None,
            Some("CONTAR({{foundation:items}})"),
        );

        let jobs = collect_class_calculated_recalc_jobs(&conn, "foundation:Run_1");

        assert_eq!(
            jobs.len(),
            2,
            "both the formula and the aggregation must be queued"
        );
        assert_eq!(
            jobs.iter()
                .filter(|job| job.instance_iri.as_deref() == Some("foundation:Run_1"))
                .count(),
            2,
            "jobs must target the instance that was passed in"
        );
    }

    #[test]
    fn class_discovery_ignores_calculated_properties_of_other_classes() {
        let conn = setup_test_db();
        triple(
            &conn,
            "foundation:Run_1",
            "rdf:type",
            Some("foundation:Run"),
            None,
        );
        triple(
            &conn,
            "foundation:otherTotal",
            "rdfs:domain",
            Some("foundation:SomethingElse"),
            None,
        );
        triple(
            &conn,
            "foundation:otherTotal",
            "foundation:formula",
            None,
            Some("{{foundation:x}} * 2"),
        );

        assert!(collect_class_calculated_recalc_jobs(&conn, "foundation:Run_1").is_empty());
    }

    #[test]
    fn class_discovery_is_empty_for_an_untyped_instance() {
        let conn = setup_test_db();
        triple(
            &conn,
            "foundation:total",
            "rdfs:domain",
            Some("foundation:Run"),
            None,
        );
        triple(
            &conn,
            "foundation:total",
            "foundation:formula",
            None,
            Some("{{foundation:a}}"),
        );

        assert!(collect_class_calculated_recalc_jobs(&conn, "foundation:Nothing").is_empty());
    }

    #[test]
    fn class_discovery_ignores_plain_properties() {
        let conn = setup_test_db();
        triple(
            &conn,
            "foundation:Run_1",
            "rdf:type",
            Some("foundation:Run"),
            None,
        );
        triple(
            &conn,
            "foundation:label",
            "rdfs:domain",
            Some("foundation:Run"),
            None,
        );
        triple(
            &conn,
            "foundation:label",
            "rdfs:range",
            Some("xsd:string"),
            None,
        );

        assert!(
            collect_class_calculated_recalc_jobs(&conn, "foundation:Run_1").is_empty(),
            "a property with no formula or aggregation is not calculated"
        );
    }

    #[test]
    fn clock_dependent_formulas_get_a_whole_class_refresh_job() {
        let conn = setup_test_db();
        triple(
            &conn,
            "foundation:daysOverdue",
            "rdfs:domain",
            Some("foundation:Task"),
            None,
        );
        triple(
            &conn,
            "foundation:daysOverdue",
            "foundation:formula",
            None,
            Some("DAYS_SINCE({{foundation:dueDate}})"),
        );

        let jobs = collect_clock_dependent_recalc_jobs(&conn);

        assert_eq!(jobs.len(), 1);
        assert!(
            jobs[0].instance_iri.is_none(),
            "a clock refresh covers the whole class, not one instance"
        );
    }

    #[test]
    fn a_formula_that_does_not_read_the_clock_is_left_alone() {
        let conn = setup_test_db();
        triple(
            &conn,
            "foundation:total",
            "rdfs:domain",
            Some("foundation:Task"),
            None,
        );
        triple(
            &conn,
            "foundation:total",
            "foundation:formula",
            None,
            Some("{{foundation:a}} + {{foundation:b}}"),
        );

        assert!(
            collect_clock_dependent_recalc_jobs(&conn).is_empty(),
            "refreshing a value nothing changed is wasted work on every instance of the class"
        );
    }

    #[test]
    fn a_clock_formula_with_no_declared_domain_is_skipped_rather_than_guessed() {
        let conn = setup_test_db();
        triple(
            &conn,
            "foundation:orphan",
            "foundation:formula",
            None,
            Some("TODAY()"),
        );

        assert!(collect_clock_dependent_recalc_jobs(&conn).is_empty());
    }
}

#[cfg(test)]
pub(crate) async fn exercise_barrier_during_cancel(
    app: &tauri::AppHandle<tauri::test::MockRuntime>,
    executor: &crate::owl::DbExecutor,
    barrier: impl Future<Output = Result<(), MaterializationTerminal>>,
    cancel: bool,
) -> Result<(), MaterializationTerminal> {
    let (sender, mut commands) = mpsc::channel(1);
    let worker = FormulaWorker {
        sender,
        pending_commands: Mutex::new(VecDeque::new()),
        recovery_requested: AtomicBool::new(false),
        waiters: Mutex::new(HashMap::new()),
        remaining_jobs: Mutex::new(HashMap::new()),
        next_barrier_id: AtomicU64::new(1),
        active_jobs: Mutex::new(HashSet::new()),
        property_generations: Mutex::new(HashMap::new()),
        formula_errors: Mutex::new(HashMap::new()),
        scheduled_jobs: Mutex::new(HashMap::new()),
        temporal_wakes: Mutex::new(HashMap::new()),
    };
    tauri::Manager::manage(app, worker);
    let (result, ()) = tokio::join!(barrier, async {
        let command = commands
            .recv()
            .await
            .expect("barrier must enqueue a formula job");
        let WorkerCommand::EnqueueCorrelated {
            job,
            generation,
            correlations,
            barrier_ids,
        } = command
        else {
            panic!("expected correlated job")
        };
        let worker = app.state::<FormulaWorker>();
        if cancel {
            crate::commands::entity::update_property_with_formula_hook(
                job.property_iri.clone(),
                "foundation:formula".into(),
                "2".into(),
                Some("xsd:string".into()),
                app,
                executor,
            )
            .await
            .expect("definition update must succeed while the barrier waits");
        }
        let result =
            process_job(app, executor, &job, generation, &correlations, &barrier_ids).await;
        match result {
            Ok(()) => complete_barrier_jobs(app, &barrier_ids),
            Err(error) => fail_barriers(app, &barrier_ids, error),
        }
    });
    result
}
