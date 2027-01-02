use crate::owl::materialization::{emit_progress, MaterializationCorrelation};
use crate::owl::{query_property, DbExecutor};
use crate::owl::{Object, Triple};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tauri::{AppHandle, Listener, Manager, Runtime};
use tokio::sync::{mpsc::unbounded_channel, mpsc::UnboundedSender, oneshot};

/// Predicates that always belong in the allowlist, independent of queryConfig contents.
/// - `rdf:type`: collect_affected_jobs uses get_types for scenario A (entity is targetClass)
///   and B (entity is owner). Without it, typing a target entity never triggers recompute.
/// - `foundation:queryConfig`: a newly written queryConfig must force cache reload so the
///   new query-property begins reacting immediately. Excluding it would silently skip the
///   very first write that activates a query-property.
/// - `rdfs:domain`: domain changes alter which owners are in scope; must also force reload.
const ALWAYS_RELEVANT: &[&str] = &["rdf:type", "foundation:queryConfig", "rdfs:domain"];

#[derive(Debug)]
pub enum WorkerCommand {
    Verify { owner: String, property: String },
    Enqueue {
        entity_iri: String,
        /// Predicates written in this batch for this entity. Empty when enqueued
        /// via `await_drained` (those are synchronous callers that always process).
        written_predicates: Vec<String>,
        /// Values written or retracted for this subject, when available.
        written_facts: Option<Vec<(String, String)>>,
        /// True when the listener detected `foundation:queryConfig` or `rdfs:domain`
        /// in the written predicates, signalling that the cache must be reloaded
        /// unconditionally before processing — without requiring a `has_query_config`
        /// DB check inside the read.
        force_reload: bool,
        barrier_id: Option<u64>,
        correlations: Vec<MaterializationCorrelation>,
    },
}

pub struct QueryWorker {
    sender: UnboundedSender<WorkerCommand>,
    waiters: Mutex<HashMap<u64, oneshot::Sender<Result<(), String>>>>,
    next_barrier_id: AtomicU64,
    pending_commands: Arc<AtomicUsize>,
    active_entity: Arc<Mutex<Option<String>>>,
    startup_error: Arc<Mutex<Option<String>>>,
    direct_filter_predicates: Arc<RwLock<HashSet<String>>>,
    confirmations: Arc<Mutex<HashMap<(String, String), Confirmation>>>,
    #[cfg(test)]
    abort_handle: Option<tokio::task::AbortHandle>,
}

#[derive(Clone, Copy)]
struct Confirmation { requested: i64, running: bool, failed: bool, done: bool }

#[cfg(test)]
struct QueryWorkerStartHook(Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>);

/// Parsed query property with its domain classes, loaded once and cached between writes.
struct CachedQueryProperty {
    property_iri: String,
    config: query_property::QueryConfig,
    domains: Vec<String>,
}

/// Derives the set of predicates that matter for query-property recompute from
/// a loaded cache snapshot, adding the always-relevant fixed predicates on top.
///
/// The allowlist is rebuilt atomically every time the cache reloads — the two
/// are always in sync. Any predicate NOT in this set means the written entity
/// cannot possibly affect any query result, so we skip the read entirely.
fn build_relevant_predicates(entries: &[CachedQueryProperty]) -> HashSet<String> {
    let mut set: HashSet<String> = ALWAYS_RELEVANT.iter().map(|s| s.to_string()).collect();
    for entry in entries {
        add_query_inputs(&mut set, &entry.config);
    }
    set
}

pub(super) fn add_query_inputs(set: &mut HashSet<String>, config: &query_property::QueryConfig) {
    for f in &config.filters {
        set.insert(f.property_iri.clone());
        for value in [&f.value, &f.value_from, &f.value_to].into_iter().flatten() {
            if let Some(property) = value
                .trim()
                .strip_prefix("{{self.")
                .and_then(|reference| reference.strip_suffix("}}"))
            {
                if property != "iri" {
                    set.insert(property.to_string());
                }
            }
        }
    }
    for o in &config.order_by {
        set.insert(o.property_iri.clone());
    }
}

fn direct_owner_predicates(entries: &[CachedQueryProperty]) -> HashSet<String> {
    entries.iter().flat_map(|entry| entry.config.filters.iter())
        .filter(|filter| filter.operator == "eq" && filter.value.as_deref() == Some("{{self.iri}}"))
        .map(|filter| filter.property_iri.clone()).collect()
}

impl QueryWorker {
    /// Keep only type and configured direct-owner filter values in the internal event.
    pub fn capture_write_facts(
        &self,
        entity_iri: &str,
        predicates: &[String],
        triples: &[crate::eavto::WrittenTriple],
    ) -> Option<Vec<(String, String)>> {
        let direct = self.direct_filter_predicates.read().ok()?;
        let relevant = |predicate: &str| predicate == "rdf:type" || direct.contains(predicate);
        if predicates.is_empty() { return None; }
        for predicate in predicates.iter().filter(|predicate| relevant(predicate)) {
            if !triples.iter().any(|triple| triple.subject == entity_iri && &triple.predicate == predicate) {
                return None;
            }
        }
        triples.iter().filter(|triple| triple.subject == entity_iri && relevant(&triple.predicate))
            .map(|triple| Some((triple.predicate.clone(), triple.object_iri.as_ref().or(triple.object_value.as_ref())?.clone())))
            .collect()
    }

    pub fn spawn<R: Runtime + 'static>(app: AppHandle<R>, executor: DbExecutor) -> Self {
        let (tx, mut rx) = unbounded_channel::<WorkerCommand>();
        let pending_commands = Arc::new(AtomicUsize::new(0));
        let active_entity = Arc::new(Mutex::new(None));
        let startup_error = Arc::new(Mutex::new(None));
        let direct_filter_predicates = Arc::new(RwLock::new(HashSet::new()));
        let confirmations = Arc::new(Mutex::new(HashMap::new()));

        #[allow(unused_mut)]
        let mut worker = QueryWorker {
            sender: tx,
            waiters: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            pending_commands: pending_commands.clone(),
            active_entity: active_entity.clone(),
            startup_error: startup_error.clone(),
            direct_filter_predicates: direct_filter_predicates.clone(),
            confirmations: confirmations.clone(),
            #[cfg(test)]
            abort_handle: None,
        };

        let worker_app = app.clone();
        let confirmations_on_exit = confirmations.clone();
        let pending_on_exit = pending_commands.clone();
        let active_on_exit = active_entity.clone();
        let worker_task = tauri::async_runtime::spawn(async move {
            #[cfg(test)]
            {
                let hook = app.try_state::<QueryWorkerStartHook>().and_then(|hook| hook.0.lock().unwrap().take());
                if let Some((ready, resume)) = hook {
                    let _ = ready.send(());
                    let _ = resume.await;
                }
            }
            // Eager cache init: populate before the loop so the in-memory guard
            // (relevant_predicates) is available from the very first event, at the cost
            // of one read on boot — far cheaper than 307 reads per batch without a guard.
            let cache_started = Instant::now();
            let initial_cache_result = executor
                .read_unmetered(|conn| load_cache_and_predicates(conn))
                .await;
            let (initial_cache, initial_predicates) = match initial_cache_result {
                Ok(cache) => cache,
                Err(error) => {
                    if let Ok(mut startup_error) = startup_error.lock() {
                        *startup_error =
                            Some(format!("query worker initial cache load failed: {}", error));
                    }
                    crate::diagnostics::log_backend(
                        "error",
                        &format!(
                            "[QUERY_WORKER] initial cache load failed duration_ms={} error={}",
                            cache_started.elapsed().as_millis(),
                            error
                        ),
                    );
                    (Arc::new(vec![]), Arc::new(HashSet::new()))
                }
            };
            crate::diagnostics::log_backend(
                "debug",
                &format!(
                    "[QUERY_WORKER] initial cache load completed duration_ms={} query_properties={} relevant_predicates={}",
                    cache_started.elapsed().as_millis(),
                    initial_cache.len(),
                    initial_predicates.len()
                ),
            );

            let mut cache: Arc<Vec<CachedQueryProperty>> = initial_cache;
            let mut relevant_predicates: Arc<HashSet<String>> = initial_predicates;
            if let Ok(mut predicates) = direct_filter_predicates.write() {
                *predicates = direct_owner_predicates(&cache);
            }

            while let Some(cmd) = rx.recv().await {
                if let WorkerCommand::Verify { owner, property } = cmd {
                    complete_pending_commands(&pending_commands, 1);
                    set_active_entity(&active_entity, Some(&owner));
                    run_confirmation(&app, &executor, &confirmations, &startup_error, &owner, &property).await;
                    set_active_entity(&active_entity, None);
                    continue;
                }
                // Batch-drain: consume all pending commands before processing, deduplicating
                // by entity_iri. This cuts re-saturation during boot recovery — a burst of
                // automation writes produces dozens of enqueues for the same entity; we
                // collapse them into one evaluation per entity. force_reload is OR-merged
                // so a single invalidating event in the batch still triggers the reload.
                let mut batch: HashMap<
                    String,
                    (Vec<String>, bool, Vec<u64>, Vec<MaterializationCorrelation>, Option<Vec<(String, String)>>),
                > = HashMap::new();
                let mut confirmations_in_batch = Vec::new();
                let mut received_commands = 1usize;
                let first = cmd;
                let WorkerCommand::Enqueue {
                    entity_iri,
                    written_predicates,
                    written_facts,
                    force_reload,
                    barrier_id,
                    correlations,
                } = first else { unreachable!() };
                let entry = batch
                    .entry(entity_iri)
                    .or_insert((vec![], false, vec![], vec![], Some(vec![])));
                merge_into_batch_entry(
                    entry,
                    written_predicates,
                    force_reload,
                    barrier_id,
                    correlations,
                    written_facts,
                );

                loop {
                    match rx.try_recv() {
                        Ok(WorkerCommand::Enqueue {
                            entity_iri,
                            written_predicates,
                            written_facts,
                            force_reload,
                            barrier_id,
                            correlations,
                        }) => {
                            received_commands += 1;
                            let entry =
                                batch
                                    .entry(entity_iri)
                                    .or_insert((vec![], false, vec![], vec![], Some(vec![])));
                            merge_into_batch_entry(
                                entry,
                                written_predicates,
                                force_reload,
                                barrier_id,
                                correlations,
                                written_facts,
                            );
                        }
                        Ok(WorkerCommand::Verify { owner, property }) => {
                            // An earlier normal event can already cover this
                            // field. Let the event run before checking whether
                            // this accepted confirmation is still necessary.
                            confirmations_in_batch.push((owner, property));
                        }
                        Err(_) => break,
                    }
                }

                let deduplicated_entities = batch.len();
                let remaining_commands =
                    complete_pending_commands(&pending_commands, received_commands);
                crate::diagnostics::log_backend(
                    "debug",
                    &format!(
                        "[QUERY_WORKER] batch drained commands={} deduplicated_entities={} queued_remaining={} counter_underflow={}",
                        received_commands,
                        deduplicated_entities,
                        remaining_commands.0,
                        remaining_commands.1
                    ),
                );

                for (entity_iri, (written_predicates, force_reload, barrier_ids, correlations, written_facts)) in
                    batch
                {
                    let startup_failure = startup_error.lock().ok().and_then(|error| error.clone());
                    if let Some(error) = startup_failure {
                        resolve_waiters(&app, barrier_ids, Err(error));
                        continue;
                    }
                    set_active_entity(&active_entity, Some(&entity_iri));
                    crate::diagnostics::log_backend(
                        "debug",
                        &format!(
                            "[QUERY_WORKER] entity started iri={} written_predicates={} force_reload={}",
                            entity_iri,
                            written_predicates.len(),
                            force_reload
                        ),
                    );
                    // Pre-read guard: if no written predicate intersects the allowlist and
                    // this is not a cache-invalidating write, skip the read entirely.
                    // await_drained callers send empty written_predicates — they always proceed.
                    if !written_predicates.is_empty()
                        && !force_reload
                        && barrier_ids.is_empty()
                        && correlations.is_empty()
                        && !written_predicates
                            .iter()
                            .any(|p| relevant_predicates.contains(p))
                    {
                        crate::diagnostics::log_backend(
                            "debug",
                            &format!(
                                "[QUERY_WORKER] entity skipped by predicate guard iri={} written_predicates={}",
                                entity_iri,
                                written_predicates.len()
                            ),
                        );
                        set_active_entity(&active_entity, None);
                        resolve_waiters(&app, barrier_ids, Ok(()));
                        continue;
                    }

                    let entity_started = Instant::now();
                    if let Err(error) = process_entity_update(
                        &app,
                        &executor,
                        &entity_iri,
                        &mut cache,
                        &mut relevant_predicates,
                        force_reload,
                        &correlations,
                        &written_predicates,
                        written_facts.as_deref(),
                    )
                    .await
                    {
                        set_active_entity(&active_entity, None);
                        resolve_waiters(&app, barrier_ids, Err(error.clone()));
                        crate::diagnostics::log_backend(
                            "error",
                            &format!(
                                "[QUERY_WORKER] entity materialization failed iri={} error={}",
                                entity_iri, error
                            ),
                        );
                        continue;
                    }

                    crate::diagnostics::log_backend(
                        "debug",
                        &format!(
                            "[QUERY_WORKER] entity completed iri={} duration_ms={}",
                            entity_iri,
                            entity_started.elapsed().as_millis()
                        ),
                    );
                    set_active_entity(&active_entity, None);
                    resolve_waiters(&app, barrier_ids, Ok(()));
                }
                for (owner, property) in confirmations_in_batch {
                    complete_pending_commands(&pending_commands, 1);
                    set_active_entity(&active_entity, Some(&owner));
                    run_confirmation(&app, &executor, &confirmations, &startup_error, &owner, &property).await;
                    set_active_entity(&active_entity, None);
                }
            }
        });
        #[cfg(test)]
        { worker.abort_handle = Some(worker_task.inner().abort_handle()); }
        tauri::async_runtime::spawn(async move {
            if let Err(error) = worker_task.await {
                fail_all_waiters(
                    &worker_app,
                    format!("query worker terminated unexpectedly: {}", error),
                );
            } else {
                fail_all_waiters(
                    &worker_app,
                    "query worker command channel closed".to_string(),
                );
            }
            let keys = {
                let mut entries = confirmations_on_exit.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let keys = entries.keys().cloned().collect::<Vec<_>>();
                entries.retain(|_, entry| entry.failed);
                keys
            };
            pending_on_exit.store(0, Ordering::Release);
            set_active_entity(&active_on_exit, None);
            if let Some(worker) = worker_app.try_state::<crate::commands::formula_worker::FormulaWorker>() {
                for (owner, property) in keys { worker.notify_field_changed(&owner, &property); }
            }
        });

        worker
    }

    /// Enqueue `entity_iri` for recompute and wait until the worker has processed
    /// all outstanding jobs for it. Returns `Ok(())` on success.
    pub async fn await_drained(
        &self,
        executor: &DbExecutor,
        entity_iri: &str,
        execution_iri: &str,
        step_iri: &str,
        node_iri: &str,
        source_entity_iri: Option<&str>,
        source_update_id: Option<&str>,
    ) -> Result<(), String> {
        let wait_started = Instant::now();
        if let Some(error) = self
            .startup_error
            .lock()
            .map_err(|error| error.to_string())?
            .clone()
        {
            return Err(error);
        }
        crate::diagnostics::log_backend(
            "debug",
            &format!(
                "[QUERY_WORKER] await_drained started entity={} execution={} step={} queued={}",
                entity_iri,
                execution_iri,
                step_iri,
                self.pending_commands.load(Ordering::Acquire)
            ),
        );
        let snapshot_tx = executor.current_snapshot_tx().await?;
        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        let barrier_id = self.next_barrier_id.fetch_add(1, Ordering::AcqRel);
        {
            let mut map = self.waiters.lock().map_err(|e| e.to_string())?;
            map.insert(barrier_id, tx);
        }
        if let Err(error) = self.enqueue(WorkerCommand::Enqueue {
            entity_iri: entity_iri.to_string(),
            // Synchronous callers always need the full evaluation — empty written_predicates
            // bypasses the guard (the worker treats empty as "unconditional").
            written_predicates: vec![],
            written_facts: None,
            force_reload: false,
            barrier_id: Some(barrier_id),
            correlations: vec![MaterializationCorrelation {
                execution_iri: execution_iri.to_string(),
                step_iri: step_iri.to_string(),
                node_iri: node_iri.to_string(),
                source_entity_iri: source_entity_iri.map(str::to_string),
                source_update_id: source_update_id.map(str::to_string),
                source_tx: Some(snapshot_tx),
            }],
        }) {
            if let Ok(mut waiters) = self.waiters.lock() {
                waiters.remove(&barrier_id);
            }
            return Err(error);
        }

        match rx.await {
            Ok(Ok(())) => {
                crate::diagnostics::log_backend(
                    "debug",
                    &format!(
                        "[QUERY_WORKER] await_drained completed entity={} execution={} step={} duration_ms={} queued={}",
                        entity_iri,
                        execution_iri,
                        step_iri,
                        wait_started.elapsed().as_millis(),
                        self.pending_commands.load(Ordering::Acquire)
                    ),
                );
                Ok(())
            }
            Ok(Err(error)) => {
                log_drain_failure(
                    &self.active_entity,
                    &self.pending_commands,
                    entity_iri,
                    execution_iri,
                    step_iri,
                    wait_started.elapsed().as_millis(),
                    &error,
                );
                Err(error)
            }
            Err(_) => {
                let error = format!("query worker stopped before materializing {}", entity_iri);
                log_drain_failure(
                    &self.active_entity,
                    &self.pending_commands,
                    entity_iri,
                    execution_iri,
                    step_iri,
                    wait_started.elapsed().as_millis(),
                    &error,
                );
                Err(error)
            }
        }
    }

    fn enqueue(&self, command: WorkerCommand) -> Result<(), String> {
        self.pending_commands.fetch_add(1, Ordering::AcqRel);
        match self.sender.send(command) {
            Ok(()) => Ok(()),
            Err(_) => {
                complete_pending_commands(&self.pending_commands, 1);
                let error = "query_worker channel closed".to_string();
                crate::diagnostics::log_backend(
                    "error",
                    &format!("[QUERY_WORKER] enqueue failed error={}", error),
                );
                Err(error)
            }
        }
    }

    // Future global admission must reject here before reserving or sending.
    // This boundary only represents acceptance by the current worker channel.
    pub(crate) fn request_confirmation(&self, owner: &str, property: &str, revision: i64) -> bool {
        if self.sender.is_closed() { self.clear_closed_confirmations(); return false; }
        if self.startup_error.lock().map_or(true, |e| e.is_some()) { return false; }
        let key = (owner.to_owned(), property.to_owned());
        let mut entries = self.confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.sender.is_closed() {
            drop(entries);
            self.clear_closed_confirmations();
            return false;
        }
        let mut previous = None;
        if let Some(entry) = entries.get_mut(&key) {
            if entry.failed { return false; }
            if !entry.done {
                entry.requested = entry.requested.max(revision);
                return true;
            }
            if revision <= entry.requested { return false; }
            previous = Some(*entry);
        } else if entries.len() >= 4096 {
            let old = entries.iter().find(|(_, entry)| entry.done).map(|(key, _)| key.clone());
            if let Some(old) = old { entries.remove(&old); } else { return false; }
        }
        entries.insert(key.clone(), Confirmation { requested: revision, running: false, failed: false, done: false });
        if self.enqueue(WorkerCommand::Verify { owner: key.0.clone(), property: key.1.clone() }).is_err() {
            if let Some(previous) = previous { entries.insert(key, previous); } else { entries.remove(&key); }
            return false;
        }
        true
    }

    pub(crate) fn confirmation_phase(&self, owner: &str, property: &str) -> Option<&'static str> {
        if self.sender.is_closed() { self.clear_closed_confirmations(); }
        let entries = self.confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.get(&(owner.into(), property.into())).filter(|e| !e.done).map(|e| {
            if e.failed { "failed" } else if e.running { "running" } else { "pending" }
        })
    }

    fn clear_closed_confirmations(&self) {
        let mut entries = self.confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|_, entry| entry.failed);
        self.pending_commands.store(0, Ordering::Release);
        set_active_entity(&self.active_entity, None);
    }

    pub(crate) fn note_confirmation_revision(&self, owner: &str, property: &str, revision: i64) {
        if let Some(entry) = self.confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&(owner.into(), property.into())) {
            if !entry.failed && !entry.done { entry.requested = entry.requested.max(revision); }
        }
    }

    fn clear_failed_confirmation(&self, owner: &str, property: &str) {
        let mut entries = self.confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (owner.into(), property.into());
        if entries.get(&key).is_some_and(|entry| entry.failed) { entries.remove(&key); }
    }

    pub(crate) fn confirm_visible_query(&self, conn: &crate::owl::Connection, owner: &str, property: &str, snapshot: i64) -> bool {
        if crate::owl::current_snapshot_tx(conn).ok() != Some(snapshot) { return false; }
        let Ok(Some(definition)) = crate::owl::get_literal_property(conn, property, "foundation:queryConfig") else { return false };
        let Ok(config) = query_property::parse_query_config(&definition) else { return false };
        let Ok(types) = try_get_types(conn, owner) else { return false };
        let Ok(domains) = try_get_property_domains(conn, property) else { return false };
        if !types.iter().any(|t| domains.contains(t)) { return false; }
        let state = match query_view_state(conn, owner, property, &config) {
            Ok(state) => state,
            Err(_) => return false,
        };
        if state == "pending" {
            // A previously observed result can be reconfirmed after a relevant
            // change. Do not make an absent first observation into work merely
            // because a view was rendered.
            let marker = crate::core_ontology::materialization::formula_materialization_iri(owner, property);
            let proof = crate::owl::query_by_entity_predicate(conn, &marker, "foundation:sourceSnapshotTx")
                .is_ok_and(|facts| !facts.triples.is_empty());
            let links = crate::owl::query_by_entity_predicate(conn, owner, property)
                .is_ok_and(|facts| !facts.triples.is_empty());
            if !proof && !links { return false; }
        } else if state != "unknown" {
            return false;
        }
        self.request_confirmation(owner, property, snapshot)
    }
}

fn complete_pending_commands(
    pending_commands: &AtomicUsize,
    completed_commands: usize,
) -> (usize, bool) {
    let mut pending = pending_commands.load(Ordering::Acquire);
    loop {
        let counter_underflow = pending < completed_commands;
        let remaining = pending.saturating_sub(completed_commands);
        match pending_commands.compare_exchange_weak(
            pending,
            remaining,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return (remaining, counter_underflow),
            Err(observed) => pending = observed,
        }
    }
}

async fn run_confirmation<R: Runtime>(
    app: &AppHandle<R>, executor: &DbExecutor,
    confirmations: &Mutex<HashMap<(String, String), Confirmation>>,
    startup_error: &Mutex<Option<String>>,
    owner: &str, property: &str,
) {
    let key = (owner.to_owned(), property.to_owned());
    if startup_error.lock().map_or(true, |error| error.is_some()) {
        confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&key);
        if let Some(worker) = app.try_state::<crate::commands::formula_worker::FormulaWorker>() {
            worker.notify_field_changed(owner, property);
        }
        return;
    }
    loop {
        let requested = {
            let mut entries = confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = entries.get_mut(&key) else { return };
            entry.running = true;
            entry.requested
        };
        let formula_worker = app.try_state::<crate::commands::formula_worker::FormulaWorker>();
        let activity = formula_worker.as_ref().map(|w| w.observe_job(owner, property, true));
        let (instance, field) = (owner.to_owned(), property.to_owned());
        let needs_confirmation = executor.read_unmetered(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, _| {
                let Some(definition) = crate::owl::get_literal_property(conn, &field, "foundation:queryConfig").map_err(|e| e.to_string())? else { return Ok(false) };
                let config = query_property::parse_query_config(&definition)?;
                Ok(!matches!(query_view_state(conn, &instance, &field, &config)?, "current" | "empty"))
            })
        }).await;
        let mut result = match needs_confirmation {
            Ok(true) => refresh_query_result(executor, owner, property).await,
            Ok(false) => Ok(false),
            Err(error) => Err(error),
        };
        if let Ok(true) = result {
            if let Some(worker) = formula_worker.as_ref() {
                match crate::commands::formula_worker::create_instance_recalc_jobs(executor, owner, property).await {
                    Ok(jobs) => for job in jobs {
                        if let Err(error) = worker.enqueue(job, vec![], vec![]) { result = Err(error); break; }
                    },
                    Err(error) => result = Err(error),
                }
            }
            crate::realtime::emit_entity_updated(app, owner);
        }
        drop(activity);
        let mut entries = confirmations.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = entries.get_mut(&key) else { return };
        if result.is_err() {
            entry.failed = true;
            entry.running = false;
            drop(entries);
            if let Some(worker) = formula_worker.as_ref() { worker.notify_field_changed(owner, property); }
            return;
        }
        if entry.requested <= requested {
            entry.done = true;
            entry.running = false;
            drop(entries);
            if let Some(worker) = formula_worker.as_ref() { worker.notify_field_changed(owner, property); }
            return;
        }
    }
}

fn set_active_entity(active_entity: &Mutex<Option<String>>, entity_iri: Option<&str>) {
    match active_entity.lock() {
        Ok(mut active) => *active = entity_iri.map(String::from),
        Err(error) => crate::diagnostics::log_backend(
            "error",
            &format!("[QUERY_WORKER] active entity lock failed error={}", error),
        ),
    }
}

fn active_entity_snapshot(active_entity: &Mutex<Option<String>>) -> String {
    match active_entity.lock() {
        Ok(active) => active.as_deref().unwrap_or("none").to_string(),
        Err(_) => "unavailable".to_string(),
    }
}

fn log_drain_failure(
    active_entity: &Mutex<Option<String>>,
    pending_commands: &AtomicUsize,
    entity_iri: &str,
    execution_iri: &str,
    step_iri: &str,
    duration_ms: u128,
    error: &str,
) {
    crate::diagnostics::log_backend(
        "error",
        &format!(
            "[QUERY_WORKER] await_drained failed entity={} execution={} step={} active_entity={} queued={} duration_ms={} error={}",
            entity_iri,
            execution_iri,
            step_iri,
            active_entity_snapshot(active_entity),
            pending_commands.load(Ordering::Acquire),
            duration_ms,
            error
        ),
    );
}

/// Merges a single Enqueue payload into a batch-accumulation entry.
fn merge_into_batch_entry(
    entry: &mut (Vec<String>, bool, Vec<u64>, Vec<MaterializationCorrelation>, Option<Vec<(String, String)>>),
    predicates: Vec<String>,
    force: bool,
    barrier_id: Option<u64>,
    correlations: Vec<MaterializationCorrelation>,
    written_facts: Option<Vec<(String, String)>>,
) {
    entry.1 |= force;
    for p in predicates {
        if !entry.0.contains(&p) {
            entry.0.push(p);
        }
    }
    if let Some(id) = barrier_id {
        if !entry.2.contains(&id) {
            entry.2.push(id);
        }
    }
    for correlation in correlations {
        if !entry.3.contains(&correlation) {
            entry.3.push(correlation);
        }
    }
    match (&mut entry.4, written_facts) {
        (Some(current), Some(facts)) => {
            for fact in facts { if !current.contains(&fact) { current.push(fact); } }
        }
        (current, None) => *current = None,
        (None, Some(_)) => {}
    }
}

fn resolve_waiters<R: Runtime>(
    app: &AppHandle<R>,
    barrier_ids: Vec<u64>,
    result: Result<(), String>,
) {
    if let Some(w) = app.try_state::<QueryWorker>() {
        let mut map = w
            .waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let senders: Vec<oneshot::Sender<Result<(), String>>> =
            barrier_ids.iter().filter_map(|id| map.remove(id)).collect();
        for s in senders {
            let _ = s.send(result.clone());
        }
    }
}

fn fail_all_waiters<R: Runtime>(app: &AppHandle<R>, error: String) {
    if let Some(worker) = app.try_state::<QueryWorker>() {
        let mut waiters = worker
            .waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let senders = waiters
            .drain()
            .map(|(_, sender)| sender)
            .collect::<Vec<_>>();
        for sender in senders {
            let _ = sender.send(Err(error.clone()));
        }
    }
}

pub fn register_listener<R: Runtime + 'static>(app: AppHandle<R>) {
    register_query_listener(app.clone(), "entity-changed-internal");
    register_query_listener(app, "query-entity-changed-internal");
}

fn register_query_listener<R: Runtime + 'static>(app: AppHandle<R>, event_name: &'static str) {
    let app_clone = app.clone();
    app.listen(event_name, move |event| {
        let Some((entity_iri, written_predicates, written_facts)) = parse_payload(event.payload()) else {
            return;
        };

        // Cache-invalidating predicates: force reload regardless of the current allowlist.
        // These writes change the structure of what queries exist and which owners are in scope.
        let force_reload = written_predicates
            .iter()
            .any(|p| p == "foundation:queryConfig" || p == "rdfs:domain");

        let worker = match app_clone.try_state::<QueryWorker>() {
            Some(w) => w,
            None => return,
        };
        if let Err(error) = worker.enqueue(WorkerCommand::Enqueue {
            entity_iri,
            written_predicates,
            written_facts,
            force_reload,
            barrier_id: None,
            correlations: vec![],
        }) {
            crate::diagnostics::log_backend(
                "error",
                &format!("[QUERY_WORKER] listener enqueue failed error={}", error),
            );
        }
    });
}

fn parse_payload(payload: &str) -> Option<(String, Vec<String>, Option<Vec<(String, String)>>)> {
    let v: serde_json::Value = match serde_json::from_str(payload) {
        Ok(value) => value,
        Err(error) => {
            crate::diagnostics::log_backend(
                "error",
                &format!(
                    "[QUERY_WORKER] change event payload parse failed error={}",
                    error
                ),
            );
            return None;
        }
    };
    let entity_id = v["entityId"].as_str().map(String::from)?;
    let written_predicates = v["writtenPredicates"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let written_facts = v.get("writtenFacts").and_then(|v| v.as_array()).and_then(|items| {
        items.iter().map(|item| {
            let pair = item.as_array()?;
            if pair.len() != 2 { return None; }
            Some((pair[0].as_str()?.to_string(), pair[1].as_str()?.to_string()))
        }).collect::<Option<Vec<_>>>()
    }).or_else(|| {
        // A new entity has no prior owners. This marker is set only after the
        // creation transaction commits; other incomplete events still fall back.
        (v.get("eventKey").and_then(|value| value.as_str()) == Some("entity-created")
            && v.get("queryCreationCommitted").and_then(|value| value.as_bool()) == Some(true))
            .then(Vec::new)
    });
    Some((entity_id, written_predicates, written_facts))
}

/// Loads the cache and derives the relevant-predicate allowlist in a single pass.
fn load_cache_and_predicates(
    conn: &rusqlite::Connection,
) -> Result<(Arc<Vec<CachedQueryProperty>>, Arc<HashSet<String>>), String> {
    let entries = try_load_query_property_cache(conn)?;
    let predicates = build_relevant_predicates(&entries);
    Ok((Arc::new(entries), Arc::new(predicates)))
}

// @story foundation:UserStory_1776703369882
// @ac foundation:AcceptanceCriterion_1780780685385
async fn process_entity_update(
    app: &AppHandle<impl Runtime>,
    executor: &DbExecutor,
    entity_iri: &str,
    cache: &mut Arc<Vec<CachedQueryProperty>>,
    relevant_predicates: &mut Arc<HashSet<String>>,
    force_reload: bool,
    correlations: &[MaterializationCorrelation],
    written_predicates: &[String],
    written_facts: Option<&[(String, String)]>,
) -> Result<(), String> {
    let entity = entity_iri.to_string();
    let cache_snapshot = cache.clone();
    let written_predicates = written_predicates.to_vec();
    let written_facts = written_facts.map(<[(String, String)]>::to_vec);
    let required_tx = correlations
        .iter()
        .filter_map(|c| c.source_tx)
        .max()
        .unwrap_or(0);

    type ReadResult = (
        Vec<(String, String, query_property::QueryConfig)>,
        Option<(Arc<Vec<CachedQueryProperty>>, Arc<HashSet<String>>)>,
    );

    let read_started = Instant::now();
    let observed_tx = executor.current_snapshot_tx().await?;
    let result: ReadResult = match executor
        .read_unmetered(move |conn| {
            let phase_started = Instant::now();
            ensure_revision_observed(observed_tx, required_tx)?;
            // needs_reload conditions (checked without a DB call when possible):
            // 1. No cache yet (first run, though eager init handles this in practice).
            // 2. The entity IS a query-property (its IRI is in the cache): editing the
            //    property's own attributes (e.g. domain change) must re-derive the cache.
            // 3. force_reload: the listener already saw queryConfig/rdfs:domain in the batch;
            //    skip the has_query_config DB check — the flag carries the information.
            // has_query_config is retained as fallback for entities that somehow arrive here
            // without the flag set (e.g. future callers that bypass the listener).
            let needs_reload = cache_snapshot.is_empty()
                || cache_snapshot.iter().any(|e| e.property_iri == entity)
                || force_reload
                || try_has_query_config(conn, &entity)?;

            let entries: Arc<Vec<CachedQueryProperty>> = if needs_reload {
                Arc::new(try_load_query_property_cache(conn)?)
            } else {
                cache_snapshot
            };

            let refreshed = if needs_reload {
                let predicates = build_relevant_predicates(&entries);
                Some((entries.clone(), Arc::new(predicates)))
            } else {
                None
            };

            let jobs = try_collect_affected_jobs_with_facts(conn, &entity, &entries, &written_predicates, written_facts.as_deref())?;
            crate::diagnostics::log_backend(
                "debug",
                &format!(
                    "[QUERY_WORKER] materialization phase=collect_jobs entity={} duration_ms={} jobs={} cache_reload={}",
                    entity,
                    phase_started.elapsed().as_millis(),
                    jobs.len(),
                    needs_reload
                ),
            );
            Ok((jobs, refreshed))
        })
        .await {
            Ok(result) => result,
            Err(error) => {
                crate::diagnostics::log_backend(
                    "error",
                    &format!(
                        "[QUERY_WORKER] materialization phase=collect_jobs failed entity={} duration_ms={} error={}",
                        entity_iri,
                        read_started.elapsed().as_millis(),
                        error
                    ),
                );
                return Err(format!("query worker failed to collect affected jobs for {}: {}", entity_iri, error));
            }
        };

    let (jobs, refreshed) = result;

    if let Some((new_cache, new_predicates)) = refreshed {
        if let Some(worker) = app.try_state::<QueryWorker>() {
            if let Ok(mut predicates) = worker.direct_filter_predicates.write() {
                *predicates = direct_owner_predicates(&new_cache);
            }
        }
        *cache = new_cache;
        *relevant_predicates = new_predicates;
    }

    if jobs.is_empty() {
        for correlation in correlations {
            emit_progress(
                app,
                correlation,
                "query-properties",
                "completed",
                entity_iri,
                None,
                Some(0),
                Some(0),
                None,
            );
        }
        return Ok(());
    }

    let total_jobs = jobs.len();
    let mut completed_jobs = 0usize;
    for correlation in correlations {
        emit_progress(
            app,
            correlation,
            "query-properties",
            "running",
            entity_iri,
            None,
            Some(0),
            Some(total_jobs),
            None,
        );
    }

    let formula_worker = app.try_state::<crate::commands::formula_worker::FormulaWorker>();

    // The update's source may not be the query's owner. Track only
    // resolved pairs. Dropping the iterator also releases skipped jobs.
    let jobs = jobs.into_iter().map(|(owner, property, config)| {
        let activity = formula_worker.as_ref().map(|w| w.observe_job(&owner, &property, false));
        (owner, property, config, activity)
    }).collect::<Vec<_>>();
    for (owner_iri, property_iri, _, activity) in jobs {
        if let Some(ref field) = activity {
            field.running();
        }
        for correlation in correlations {
            emit_progress(
                app,
                correlation,
                "query-properties",
                "running",
                &owner_iri,
                Some(&property_iri),
                Some(completed_jobs),
                Some(total_jobs),
                None,
            );
        }
        let changed = match refresh_query_result(executor, &owner_iri, &property_iri).await {
            Ok(changed) => changed,
            Err(error) => {
                crate::diagnostics::log_backend(
                    "error",
                    &format!(
                        "[QUERY_WORKER] materialization failed entity={} owner={} property={} error={}",
                        entity_iri, owner_iri, property_iri, error
                    ),
                );
                if let Some(field) = activity {
                    field.failed();
                }
                return Err(error);
            }
        };

        if let Some(worker) = app.try_state::<QueryWorker>() {
            worker.clear_failed_confirmation(&owner_iri, &property_iri);
        }

        drop(activity);
        if changed {
            if let Some(ref worker) = formula_worker {
                let formula_queue_started = Instant::now();
                let jobs = match crate::commands::formula_worker::create_instance_recalc_jobs(
                    executor,
                    &owner_iri,
                    &property_iri,
                )
                .await
                {
                    Ok(ids) => ids,
                    Err(error) => {
                        crate::diagnostics::log_backend(
                            "error",
                            &format!(
                                "[QUERY_WORKER] formula job creation failed entity={} owner={} property={} duration_ms={} error={}",
                                entity_iri,
                                owner_iri,
                                property_iri,
                                formula_queue_started.elapsed().as_millis(),
                                error
                            ),
                        );
                        return Err(format!(
                            "formula job creation failed for {} / {}: {}",
                            owner_iri, property_iri, error
                        ));
                    }
                };

                crate::diagnostics::log_backend(
                    "debug",
                    &format!(
                        "[QUERY_WORKER] materialization phase=create_formula_jobs entity={} owner={} property={} duration_ms={} jobs={}",
                        entity_iri,
                        owner_iri,
                        property_iri,
                        formula_queue_started.elapsed().as_millis(),
                        jobs.len()
                    ),
                );

                for job in jobs {
                    let job_id = job.id.clone();
                    if let Err(error) = worker.enqueue(job, correlations.to_vec(), vec![]) {
                        crate::diagnostics::log_backend(
                            "error",
                            &format!(
                                "[QUERY_WORKER] formula job enqueue failed entity={} job={} error={}",
                                entity_iri, job_id, error
                            ),
                        );
                        return Err(format!(
                            "formula worker enqueue failed for job {}: {}",
                            job_id, error
                        ));
                    }
                }
            }

            crate::realtime::emit_entity_updated(&app, &owner_iri);
        }
        completed_jobs += 1;
        for correlation in correlations {
            emit_progress(
                app,
                correlation,
                "query-properties",
                "running",
                &owner_iri,
                Some(&property_iri),
                Some(completed_jobs),
                Some(total_jobs),
                None,
            );
        }
    }
    for correlation in correlations {
        emit_progress(
            app,
            correlation,
            "query-properties",
            "completed",
            entity_iri,
            None,
            Some(total_jobs),
            Some(total_jobs),
            None,
        );
    }
    Ok(())
}

fn ensure_revision_observed(observed_tx: i64, required_tx: i64) -> Result<(), String> {
    if observed_tx < required_tx {
        return Err(format!(
            "query worker observed tx {} before required tx {}",
            observed_tx, required_tx
        ));
    }
    Ok(())
}

/// Returns true if `entity_iri` is the subject of any current `foundation:queryConfig` triple.
/// Used as a fallback inside the read when force_reload is false but the entity might have
/// acquired a queryConfig via a code path that doesn't set the flag.
fn try_has_query_config(conn: &rusqlite::Connection, entity_iri: &str) -> Result<bool, String> {
    crate::owl::query_by_entity_predicate(conn, entity_iri, "foundation:queryConfig")
        .map(|result| !result.triples.is_empty())
        .map_err(|error| format!("query config lookup failed for {}: {}", entity_iri, error))
}

/// Loads all query properties with their domain classes into a flat cache.
/// Called only on cache miss or invalidation — not on every entity write.
fn try_load_query_property_cache(
    conn: &rusqlite::Connection,
) -> Result<Vec<CachedQueryProperty>, String> {
    crate::owl::query_by_predicate(conn, "foundation:queryConfig")
        .map_err(|error| format!("query property cache read failed: {}", error))?
        .triples
        .into_iter()
        .filter_map(|triple| {
            triple
                .object
                .as_literal()
                .map(|json| (triple.subject, json.to_string()))
        })
        .into_iter()
        .map(|(iri, json)| {
            let config = query_property::parse_query_config(&json).map_err(|error| {
                format!("query property config parse failed for {}: {}", iri, error)
            })?;
            let domains = try_get_property_domains(conn, &iri)?;
            Ok(CachedQueryProperty {
                property_iri: iri,
                config,
                domains,
            })
        })
        .collect()
}

fn try_collect_affected_jobs_with_facts(
    conn: &rusqlite::Connection,
    entity_iri: &str,
    entries: &[CachedQueryProperty],
    written_predicates: &[String],
    written_facts: Option<&[(String, String)]>,
) -> Result<Vec<(String, String, query_property::QueryConfig)>, String> {
    let mut entity_types = try_get_types(conn, entity_iri)?;
    if let Some(facts) = written_facts {
        for (_, class) in facts.iter().filter(|(predicate, _)| predicate == "rdf:type") {
            if !entity_types.contains(class) { entity_types.push(class.clone()); }
        }
    }
    let mut jobs: Vec<(String, String, query_property::QueryConfig)> = Vec::new();

    for entry in entries {
        // A type can be retracted or replaced before this worker reads it. Existing
        // materialized backlinks identify owners that still contain the target.
        let check_old_result = entity_types.is_empty() || written_predicates.is_empty()
            || written_predicates.iter().any(|predicate| predicate == "rdf:type");
        let mut old_owners = if check_old_result || entity_types.contains(&entry.config.target_class) {
            crate::owl::query_by_predicate_object(conn, &entry.property_iri, entity_iri)
                .map_err(|error| error.to_string())?.triples.into_iter()
                .map(|triple| triple.subject).collect::<Vec<_>>()
        } else { Vec::new() };
        let unknown_type = written_facts.is_none() && entity_types.is_empty()
            && !entries.iter().any(|other| other.property_iri == entity_iri);
        let entity_is_target = entity_types.contains(&entry.config.target_class)
            || !old_owners.is_empty() || unknown_type;

        if entity_is_target || entry.property_iri == entity_iri {
            let direct_filter = entry.config.filters.iter().find(|filter| {
                filter.operator == "eq" && filter.value.as_deref() == Some("{{self.iri}}")
            });
            let missing_relation_facts = direct_filter.is_some_and(|filter| {
                written_predicates.contains(&filter.property_iri)
                    && written_facts.is_none_or(|facts| !facts.iter().any(|(predicate, _)| predicate == &filter.property_iri))
            });
            let owners = if entry.property_iri != entity_iri && !unknown_type
                && !missing_relation_facts && written_facts.is_some() && direct_filter.is_some() {
                let predicate = &direct_filter.expect("checked").property_iri;
                let current = crate::owl::query_by_entity_predicate(conn, entity_iri, predicate)
                    .map_err(|error| error.to_string())?;
                old_owners.extend(current.triples.into_iter().filter_map(|triple| {
                    triple.object.as_iri().map(str::to_string).or_else(|| triple.object.as_literal())
                }));
                old_owners.extend(written_facts.unwrap().iter()
                    .filter(|(p, _)| p == predicate).map(|(_, value)| value.clone()));
                old_owners.sort();
                old_owners.dedup();
                let mut eligible = Vec::new();
                for owner in old_owners {
                    if try_get_types(conn, &owner)?.iter().any(|class| entry.domains.contains(class)) {
                        eligible.push(owner);
                    }
                }
                eligible
            } else {
                // Unknown or non-optimizable events must preserve the full scan.
                try_find_owners_for_domains(conn, &entry.domains)?
            };
            for owner_iri in owners {
                if !jobs
                    .iter()
                    .any(|(o, p, _)| o == &owner_iri && p == &entry.property_iri)
                {
                    jobs.push((owner_iri, entry.property_iri.clone(), entry.config.clone()));
                }
            }
        }

        // Scenario B: entity itself is an owner of this property
        if entity_types.iter().any(|t| entry.domains.contains(t))
            && !jobs
                .iter()
                .any(|(o, p, _)| o == entity_iri && p == &entry.property_iri)
        {
            jobs.push((
                entity_iri.to_string(),
                entry.property_iri.clone(),
                entry.config.clone(),
            ));
        }
    }

    Ok(jobs)
}

#[cfg(test)]
fn try_collect_affected_jobs(
    conn: &rusqlite::Connection,
    entity_iri: &str,
    entries: &[CachedQueryProperty],
) -> Result<Vec<(String, String, query_property::QueryConfig)>, String> {
    try_collect_affected_jobs_with_facts(conn, entity_iri, entries, &[], None)
}

fn try_get_types(conn: &rusqlite::Connection, iri: &str) -> Result<Vec<String>, String> {
    crate::owl::query_by_entity_predicate(conn, iri, "rdf:type")
        .map(|result| {
            result
                .triples
                .into_iter()
                .filter_map(|triple| triple.object.as_iri().map(str::to_string))
                .collect()
        })
        .map_err(|error| format!("entity type read failed for {}: {}", iri, error))
}

fn try_get_property_domains(
    conn: &rusqlite::Connection,
    property_iri: &str,
) -> Result<Vec<String>, String> {
    crate::owl::query_by_entity_predicate(conn, property_iri, "rdfs:domain")
        .map(|result| {
            result
                .triples
                .into_iter()
                .filter_map(|triple| triple.object.as_iri().map(str::to_string))
                .collect()
        })
        .map_err(|error| {
            format!(
                "property domains read failed for {}: {}",
                property_iri, error
            )
        })
}

fn try_find_owners_for_domains(
    conn: &rusqlite::Connection,
    domains: &[String],
) -> Result<Vec<String>, String> {
    let mut owners = Vec::new();
    for class_iri in domains {
        let result = crate::owl::query_by_predicate_object(conn, "rdf:type", class_iri)
            .map_err(|error| format!("owners read failed for {}: {}", class_iri, error))?;
        owners.extend(result.triples.into_iter().map(|triple| triple.subject));
    }
    Ok(owners)
}

#[cfg(test)]
fn load_query_property_cache(conn: &rusqlite::Connection) -> Vec<CachedQueryProperty> {
    try_load_query_property_cache(conn).unwrap()
}

#[cfg(test)]
fn has_query_config(conn: &rusqlite::Connection, entity_iri: &str) -> bool {
    try_has_query_config(conn, entity_iri).unwrap()
}

#[cfg(test)]
fn collect_affected_jobs(
    conn: &rusqlite::Connection,
    entity_iri: &str,
    entries: &[CachedQueryProperty],
) -> Vec<(String, String, query_property::QueryConfig)> {
    try_collect_affected_jobs(conn, entity_iri, entries).unwrap()
}

// Empty references can mean that the query has never run. Only its own
// guarded observation, for this owner and definition, can prove an empty set.
// @ac foundation:AcceptanceCriterion_1798653908981
pub(super) fn confirmed_empty(
    conn: &crate::owl::Connection,
    owner: &str,
    property: &str,
    marker: &str,
) -> Result<bool, String> {
    let record = crate::owl::query_by_entity(conn, marker).map_err(|e| e.to_string())?;
    let fact = |p: &str| record.triples.iter().filter(|t| t.predicate == p).max_by_key(|t| t.tx);
    if fact("foundation:materializationState").and_then(|t| t.object.as_literal()).as_deref() != Some("query_empty")
        || fact("foundation:materializationSubject").and_then(|t| t.object.as_iri()) != Some(owner)
        || fact("foundation:materializationProperty").and_then(|t| t.object.as_iri()) != Some(property)
    {
        return Ok(false);
    }
    let Some(stamp) = fact("foundation:sourceSnapshotTx") else { return Ok(false) };
    let Some(source) = stamp.object.as_literal().and_then(|s| s.parse::<i64>().ok()) else {
        return Ok(false);
    };
    Ok(source >= 0 && source <= stamp.tx
        && !foundation_core::owl::materialization::dependencies_changed_since(conn, source, &[
            (Some(property.into()), "foundation:queryConfig".into()),
            (Some(property.into()), "rdfs:domain".into()),
            (Some(owner.into()), "rdf:type".into()),
        ])?)
}

// @bug foundation:Bug_1798651806892
// Only inspect change keys and membership metadata. Never run the projection
// during a view read. Unknown coverage cannot certify a current result.
pub(super) fn query_view_state(
    conn: &crate::owl::Connection,
    owner: &str,
    property: &str,
    config: &query_property::QueryConfig,
) -> Result<&'static str, String> {
    use crate::core_ontology::materialization::formula_materialization_iri;
    let marker = formula_materialization_iri(owner, property);
    let links = crate::owl::query_by_entity_predicate(conn, owner, property).map_err(|e| e.to_string())?;
    let empty = links.triples.is_empty();
    if empty && !confirmed_empty(conn, owner, property, &marker)? {
        return Ok("pending");
    }
    let proof = crate::owl::query_by_entity_predicate(conn, &marker, "foundation:sourceSnapshotTx")
        .map_err(|e| e.to_string())?.triples.into_iter().map(|t| t.tx).max().unwrap_or(0);
    let through = links.triples.iter().map(|t| t.tx).max().unwrap_or(0).max(proof);
    if foundation_core::owl::materialization::dependencies_changed_since(conn, through, &[
        (Some(property.to_owned()), "foundation:queryConfig".into()),
        (Some(property.to_owned()), "rdfs:domain".into()),
        (Some(owner.to_owned()), "rdf:type".into()),
    ])? {
        return Ok("pending");
    }
    use foundation_core::owl::materialization::dependencies_changed_since;
    let result = if empty { "empty" } else { "current" };
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    if through == snapshot {
        return Ok(result);
    }
    let direct = config.filters.iter().find(|f| {
        f.operator == "eq" && f.value.as_deref() == Some("{{self.iri}}")
    });
    let mut keys = HashSet::new();
    add_query_inputs(&mut keys, config);
    let members: HashSet<_> = links.triples.iter().filter_map(|link| link.object.as_iri()).collect();
    // Check the owner's dynamic filter values and the previously linked
    // targets, including removed types and reassigned relationships.
    let mut dirty = Vec::new();
    keys.insert("rdf:type".into());
    for key in keys {
        if dependencies_changed_since(conn, through, &[(None, key.clone())])? {
            dirty.push(key);
        }
    }
    if dirty.is_empty() { return Ok(result); }
    let changed = |id: &str| {
        let deps = dirty.iter().map(|k| (Some(id.to_owned()), k.clone())).collect::<Vec<_>>();
        dependencies_changed_since(conn, through, &deps)
    };
    if changed(owner)? { return Ok("pending"); }
    for id in &members {
        if changed(id)? { return Ok("pending"); }
    }
    if let Some(filter) = direct {
        // The dispatcher uses the same exact owner filter. Other owners'
        // changes cannot leave this owner waiting for a job it will never get.
        let mut scoped = crate::owl::query_by_predicate_object(conn, &filter.property_iri, owner)
            .map_err(|e| e.to_string())?.triples;
        scoped.extend(crate::owl::query_by_predicate_literal_value(conn, &filter.property_iri, owner)
            .map_err(|e| e.to_string())?.triples);
        for link in scoped {
            if !members.contains(link.subject.as_str()) && changed(&link.subject)?
                && try_get_types(conn, &link.subject)?.contains(&config.target_class) {
                return Ok("pending");
            }
        }
        return Ok(result);
    }
    // Without an owner key, type assertions for other classes (including
    // receipts) cannot invalidate this result. Inspect a bounded metadata
    // page. If coverage is incomplete only the worker can renew the proof.
    if dirty.iter().any(|p| p == "rdf:type") {
        let page = crate::owl::get_all_backlinks_page(conn, &config.target_class, snapshot, None, 64)?;
        if page.iter().any(|e| e.last_tx > through && e.predicate == "rdf:type") {
            return Ok("pending");
        }
        if page.len() == 64 && page.last().is_some_and(|e| e.last_tx > through) {
            return Ok("unknown");
        }
    }
    dirty.retain(|p| p != "rdf:type");
    if !dirty.is_empty() {
        let page = crate::owl::replay_predicate_value_deltas(conn, &dirty, through, Some(snapshot), 64, 128)
            .map_err(|e| e.to_string())?;
        let subjects = page.transactions.iter().flat_map(|t| &t.changes)
            .map(|change| change.subject.clone()).collect::<HashSet<_>>();
        for chunk in subjects.into_iter().collect::<Vec<_>>().chunks(128) {
            if crate::owl::get_predicates_for_subjects(conn, chunk, &["rdf:type"])
                .map_err(|e| e.to_string())?.iter().any(|(_, _, value)|
                    value.as_iri() == Some(config.target_class.as_str())) {
                return Ok("pending");
            }
        }
        if page.has_more { return Ok("unknown"); }
    }
    Ok(result)
}

pub(super) enum QueryInput {
    Pending,
    Direct(query_property::QuerySnapshot),
    Inverse,
}

pub(super) fn query_input(
    conn: &crate::owl::Connection,
    owner: &str,
    property: &str,
    marker: &str,
    definition: &str,
    verified_at: Option<i64>,
    allow_evaluation: bool,
) -> Result<QueryInput, String> {
    // The source in an inverse aggregation is not a query on this owner.
    let types = try_get_types(conn, owner)?;
    let domains = try_get_property_domains(conn, property)?;
    if domains.is_empty() || types.is_empty() {
        return Ok(QueryInput::Pending);
    }
    if !domains.iter().any(|d| types.contains(d)) {
        // A prior forward result cannot become evidence for an inverse
        // result when the definition moves to a different domain.
        let has_links = !crate::owl::query_by_entity_predicate(conn, owner, property)
            .map_err(|e| e.to_string())?.triples.is_empty();
        let previous_state = crate::owl::get_literal_property(conn, marker, "foundation:materializationState")
            .map_err(|e| e.to_string())?;
        if has_links || matches!(previous_state.as_deref(), Some("query_empty" | "query_nonempty")) {
            return Ok(QueryInput::Pending);
        }
        // An inherited source is not necessarily an inverse edge. Core
        // navigates by exact type. Do not certify a possibly reversed set.
        for kind in &types {
            let ancestors = crate::owl::Class::get_ancestor_iris(conn, kind).map_err(|e| e.to_string())?;
            if domains.iter().any(|d| ancestors.contains(d)) {
                return Ok(QueryInput::Pending);
            }
        }
        return Ok(QueryInput::Inverse);
    }
    if types.iter().any(|kind| domains.iter().any(|domain| domain != kind)) {
        return Ok(QueryInput::Pending);
    }
    let links = crate::owl::query_by_entity_predicate(conn, owner, property).map_err(|e| e.to_string())?;
    if links.triples.is_empty() && !confirmed_empty(conn, owner, property, marker)? {
        return Ok(QueryInput::Pending);
    }
    // Check the set, not the cardinality. A prior observation may have been
    // superseded while the query worker is still processing a source change.
    let Ok(config) = query_property::parse_query_config(definition) else {
        // A bad definition cannot supply evidence or abort unrelated jobs.
        return Ok(QueryInput::Pending);
    };
    let proof = query_property::QuerySnapshot {
        owner: owner.into(),
        members: links.triples.iter().filter_map(|t| t.object.as_iri().map(str::to_owned)).collect(),
        config,
        member_predicates: HashSet::new(),
    };
    if let Some(tx) = verified_at {
        if !proof.changed_since(conn, tx)? {
            return Ok(QueryInput::Direct(proof));
        }
    }
    if !allow_evaluation {
        return Ok(match query_view_state(conn, owner, property, &proof.config)? {
            "current" | "empty" => QueryInput::Direct(proof),
            _ => QueryInput::Pending,
        });
    }
    #[cfg(test)]
    if let Some(count) = CONFIRMATION_EVALUATIONS.lock().unwrap().get_mut(owner) { *count += 1; }
    let expected = query_property::evaluate_query(conn, owner, &proof.config).map_err(|e| e.to_string())?;
    Ok(if expected.len() == proof.members.len() && expected.iter().all(|id| proof.members.contains(id)) {
        QueryInput::Direct(proof)
    } else {
        QueryInput::Pending
    })
}

const QUERY_SNAPSHOT_CONFLICT: &str = "query snapshot conflict";

#[cfg(test)]
static CONFIRMATION_TEST_HOOK: std::sync::LazyLock<Mutex<HashMap<String, (oneshot::Sender<()>, oneshot::Receiver<()>)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
static CONFIRMATION_EVALUATIONS: std::sync::LazyLock<Mutex<HashMap<String, usize>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

struct QueryEvaluation {
    snapshot: i64,
    config: query_property::QueryConfig,
    results: Vec<String>,
    refresh_proof: bool,
}

fn evaluate_owner_query(
    conn: &crate::owl::Connection,
    owner: &str,
    property: &str,
    snapshot: i64,
) -> Result<Option<QueryEvaluation>, String> {
    #[cfg(test)]
    if let Some(count) = CONFIRMATION_EVALUATIONS.lock().unwrap().get_mut(owner) { *count += 1; }
    let types = try_get_types(conn, owner)?;
    if !try_get_property_domains(conn, property)?.iter().any(|d| types.contains(d)) {
        return Ok(None);
    }
    let Some(text) = crate::owl::get_literal_property(conn, property, "foundation:queryConfig")
        .map_err(|e| e.to_string())? else { return Ok(None) };
    let config = query_property::parse_query_config(&text)?;
    let results = query_property::evaluate_query(conn, owner, &config)
        .map_err(|e| e.to_string())?;
    let refresh_proof = matches!(
        query_view_state(conn, owner, property, &config)?,
        "pending" | "unknown"
    );
    Ok(Some(QueryEvaluation { snapshot, config, results, refresh_proof }))
}

// @bug foundation:Bug_1798766931507
// @ac foundation:AcceptanceCriterion_1798766970482
async fn refresh_query_result(
    executor: &DbExecutor,
    owner: &str,
    property: &str,
) -> Result<bool, String> {
    for _ in 0..8 {
        let (instance, field) = (owner.to_owned(), property.to_owned());
        let evaluation_started = Instant::now();
        let evaluated = executor.read_unmetered(move |conn| {
            crate::owl::with_read_snapshot(conn, |conn, tx| {
                evaluate_owner_query(conn, &instance, &field, tx)
            })
        }).await?;
        let Some(evaluation) = evaluated else { return Ok(false) };
        #[cfg(test)]
        {
            let hook = {
                let mut hook = CONFIRMATION_TEST_HOOK.lock().unwrap();
                hook.remove(owner)
            };
            if let Some((ready, resume)) = hook {
                let _ = ready.send(());
                let _ = resume.await;
            }
        }
        crate::diagnostics::log_backend(
            "debug",
            &format!(
                "[QUERY_WORKER] materialization phase=evaluate_query owner={owner} property={property} duration_ms={} results={}",
                evaluation_started.elapsed().as_millis(), evaluation.results.len()
            ),
        );
        let (instance, field) = (owner.to_owned(), property.to_owned());
        let write_started = Instant::now();
        let written = executor.write(move |conn| {
            commit_query_result(conn, &instance, &field, Some(evaluation))
                .map(|changed| changed.to_string())
        }).await;
        match written {
            Ok(result) => {
                let changed = result == "true";
                crate::diagnostics::log_backend("debug", &format!(
                    "[QUERY_WORKER] materialization phase=write_property owner={owner} property={property} duration_ms={} changed={changed}",
                    write_started.elapsed().as_millis()
                ));
                return Ok(changed);
            }
            Err(error) if error.starts_with(QUERY_SNAPSHOT_CONFLICT) => tokio::task::yield_now().await,
            Err(error) => return Err(error),
        }
    }
    // A conservative conflict can come from a write that will never wake
    // this owner. Re-read once under the writer lock before releasing the job.
    let (instance, field) = (owner.to_owned(), property.to_owned());
    executor.write(move |conn| {
        commit_query_result(conn, &instance, &field, None).map(|changed| changed.to_string())
    }).await.map(|result| result == "true")
}

fn commit_query_result(
    conn: &mut crate::owl::Connection,
    owner: &str,
    property: &str,
    candidate: Option<QueryEvaluation>,
) -> Result<bool, String> {
    use crate::core_ontology::materialization::{formula_materialization_iri, record_observation};
    crate::owl::with_transaction(conn, |conn| {
        let current = crate::owl::current_snapshot_tx(conn)?;
        let evaluation = match candidate {
            Some(evaluation) => evaluation,
            None => {
                let Some(latest) = evaluate_owner_query(conn, owner, property, current)? else {
                    return Ok(false);
                };
                latest
            }
        };
        let QueryEvaluation { snapshot, config, results, refresh_proof } = evaluation;
        if current != snapshot {
            use foundation_core::owl::materialization::dependencies_changed_since;
            let keys = [
                (Some(property.to_owned()), "foundation:queryConfig".into()),
                (Some(property.to_owned()), "rdfs:domain".into()),
                (Some(owner.to_owned()), "rdf:type".into()),
            ];
            let proof = query_property::QuerySnapshot {
                owner: owner.into(),
                config: config.clone(),
                members: results.iter().cloned().collect(),
                member_predicates: HashSet::new(),
            };
            if dependencies_changed_since(conn, snapshot, &keys)? || proof.changed_since(conn, snapshot)? {
                return Err(format!("{QUERY_SNAPSHOT_CONFLICT}: source dependencies changed"));
            }
        }
        let types = try_get_types(conn, owner)?;
        if !try_get_property_domains(conn, property)?.iter().any(|d| types.contains(d)) {
            return Err("query owner no longer applies".into());
        }
        let marker = formula_materialization_iri(owner, property);
        let was_empty = crate::owl::get_literal_property(conn, &marker, "foundation:materializationState")
            .map_err(|e| e.to_string())?.as_deref() == Some("query_empty");
        let definition = crate::owl::query_by_entity_predicate(conn, property, "foundation:queryConfig")
            .map_err(|e| e.to_string())?.triples.into_iter().max_by_key(|t| t.tx)
            .ok_or("missing query definition")?;
        let text = definition.object.as_literal().ok_or("invalid query definition")?;
        if query_property::parse_query_config(&text)? != config {
            return Err("query definition changed during evaluation".into());
        }
        let changed = update_query_property_triples(conn, owner, property, &results)
            .map_err(|e| e.to_string())?;
        // A first empty set has no changed edge. Wake the same dependents as
        // an edge update, once, after committing the evidence. No self-wake.
        let first_empty = results.is_empty() &&
            (changed || !was_empty || !confirmed_empty(conn, owner, property, &marker)?);
        // A changed definition may select exactly the same members. A single
        // confirmation also releases consumers waiting for that definition.
        let proof_tx = if changed || first_empty {
            0
        } else {
            let mut proof_tx = 0;
            for (s, p) in [(owner, property), (marker.as_str(), "foundation:sourceSnapshotTx")] {
                let latest = crate::owl::query_by_entity_predicate(conn, s, p)
                    .map_err(|e| e.to_string())?.triples.into_iter().map(|t| t.tx).max().unwrap_or(0);
                proof_tx = proof_tx.max(latest);
            }
            proof_tx
        };
        let redefined = !changed && !results.is_empty() && !was_empty && definition.tx > proof_tx;
        // A second confirmation may have renewed the proof while this
        // candidate was queued for the writer.
        let refresh_proof = refresh_proof && !changed && !first_empty && !redefined
            && proof_tx <= snapshot;
        if first_empty || redefined || (was_empty && !results.is_empty()) || refresh_proof {
            let state = if results.is_empty() { "query_empty" } else { "query_nonempty" };
            record_observation(conn, owner, property, snapshot, state)?;
        }
        Ok(changed || first_empty || redefined || refresh_proof)
    })
}

fn update_query_property_triples(
    conn: &mut rusqlite::Connection,
    owner_iri: &str,
    property_iri: &str,
    new_results: &[String],
) -> Result<bool, crate::owl::OwlError> {
    // is_current marks the single latest TX per (subject, predicate). Combined with
    // retracted=0, this is precisely the set of current values — no correlated
    // MAX(tx) subquery needed. The invariant is maintained eagerly by assert_triples
    // and retract_triples on every write.
    let current: Vec<String> = crate::owl::query_by_entity_predicate(conn, owner_iri, property_iri)
        .map_err(|error| crate::owl::OwlError::DatabaseError(error.to_string()))?
        .triples
        .into_iter()
        .filter_map(|triple| triple.object.as_iri().map(str::to_string))
        .collect();

    let current_set: std::collections::HashSet<&str> = current.iter().map(|s| s.as_str()).collect();
    let new_set: std::collections::HashSet<&str> = new_results.iter().map(|s| s.as_str()).collect();

    if current_set == new_set {
        return Ok(false);
    }

    if new_results.is_empty() {
        // Clearing the property: retract is the documented "fact no longer true"
        // operation. Without a non-empty new TX, MAX(tx) would still point to old data.
        let old_triples: Vec<Triple> = current
            .iter()
            .map(|obj| Triple::new(owner_iri, property_iri, Object::Iri(obj.clone())))
            .collect();
        if !old_triples.is_empty() {
            crate::owl::retract_raw_triples(conn, &old_triples, "query_worker")?;
        }
    } else {
        // Just assert a new TX with the new values. The latest TX defines the truth —
        // retracting old values is unnecessary and contradicts the immutability model.
        let new_triples: Vec<Triple> = new_results
            .iter()
            .map(|obj| Triple::new(owner_iri, property_iri, Object::Iri(obj.clone())))
            .collect();
        crate::owl::assert_raw_triples_with_tx(conn, &new_triples, "query_worker")?;
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::store;
    use futures_util::stream::{FuturesUnordered, StreamExt};
    use rusqlite::Connection;

    fn commit_fixture_query_result(
        conn: &mut Connection, owner: &str, property: &str,
        config: &query_property::QueryConfig, snapshot: i64, results: &[String],
    ) -> Result<bool, String> {
        let refresh = matches!(query_view_state(conn, owner, property, config), Ok("pending" | "unknown"));
        commit_query_result(conn, owner, property, Some(QueryEvaluation {
            snapshot, config: config.clone(), results: results.to_vec(), refresh_proof: refresh,
        }))
    }

    // @ac foundation:AcceptanceCriterion_1798766970482
    #[test]
    fn contended_limited_query_confirms_only_the_latest_member_under_the_writer_lock() {
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:owner";
        let property = "test:selection";
        let definition = r#"{"targetClass":"test:Entry","filters":[],"limit":1}"#;
        let kind = |id: &str, class: &str| Triple::new(id, "rdf:type", Object::Iri(class.into()));
        crate::owl::assert_raw_triples(&mut conn, &[
            kind(owner, "test:Owner"),
            kind("test:first", "test:Entry"),
            Triple::new(property, "rdfs:domain", Object::Iri("test:Owner".into())),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "fixture").unwrap();
        let snapshot = crate::owl::current_snapshot_tx(&conn).unwrap();
        let old = evaluate_owner_query(&conn, owner, property, snapshot).unwrap().unwrap();
        assert_eq!(old.results, ["test:first"]);
        crate::owl::assert_raw_triples(&mut conn, &[
            kind("test:first", "test:Other"), kind("test:replacement", "test:Entry"),
        ], "race").unwrap();
        let stale = commit_query_result(&mut conn, owner, property, Some(old));
        assert!(stale.is_err_and(|error| error.starts_with(QUERY_SNAPSHOT_CONFLICT)));
        assert!(commit_query_result(&mut conn, owner, property, None).unwrap());
        assert_eq!(crate::owl::get_all_iri_properties(&conn, owner, property).unwrap(), ["test:replacement"]);
        let confirmed = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(!commit_query_result(&mut conn, owner, property, None).unwrap());
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), confirmed);
    }

    // Writer occupancy spans the transaction, excluding submission and queue wait.
    #[tokio::test]
    #[ignore = "paired synthetic writer benchmark"]
    async fn qa_v22_scoped_query_writer_benchmark() {
        const OWNER: &str = "bench:a";
        const PROPERTY: &str = "bench:selection";
        let definition = r#"{"targetClass":"bench:Entry","filters":[{"propertyIri":"bench:owner","operator":"eq","value":"{{self.iri}}"},{"propertyIri":"bench:status","operator":"eq","value":"bench:Open"}]}"#;
        let config = query_property::parse_query_config(definition).unwrap();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        for pair in 1..=5 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("writer-bench.sqlite");
            let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
            let mut facts = vec![
                iri(OWNER, "rdf:type", "bench:Owner"),
                iri(PROPERTY, "rdfs:domain", "bench:Owner"),
                Triple::new(PROPERTY, "foundation:queryConfig", Object::Literal {
                    value: definition.into(), datatype: Some("xsd:string".into()), language: None,
                }),
            ];
            for i in 0..1200 {
                let id = format!("bench:item{i}");
                let owner = if i % 3 == 0 { OWNER } else { "bench:b" };
                let status = if i % 5 == 0 { "bench:Open" } else { "bench:Closed" };
                facts.extend([
                    iri(&id, "rdf:type", "bench:Entry"),
                    iri(&id, "bench:owner", owner),
                    iri(&id, "bench:status", status),
                ]);
            }
            crate::owl::assert_raw_triples(&mut conn, &facts, "bench").unwrap();
            let evaluated = query_property::evaluate_query(&conn, OWNER, &config).unwrap();
            assert_eq!(evaluated.len(), 80);
            let snapshot = crate::owl::current_snapshot_tx(&conn).unwrap();
            commit_fixture_query_result(&mut conn, OWNER, PROPERTY, &config, snapshot, &evaluated).unwrap();
            conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
            let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
            let mut writer_ns = 0u128;
            for iteration in 0..25 {
                let cfg = config.clone();
                let (snapshot, results, refresh) = db.read(move |conn| {
                    crate::owl::with_read_snapshot(conn, |conn, snapshot| {
                        let results = query_property::evaluate_query(conn, OWNER, &cfg)
                            .map_err(|e| e.to_string())?;
                        let refresh = matches!(query_view_state(conn, OWNER, PROPERTY, &cfg), Ok("pending" | "unknown"));
                        Ok((snapshot, results, refresh))
                    })
                }).await.unwrap();
                assert_eq!(results.len(), 80);
                db.write(move |conn| {
                    let fact = Triple::new(&format!("bench:receipt{iteration}"), "rdf:type", Object::Iri("bench:Receipt".into()));
                    crate::owl::assert_raw_triples(conn, &[fact], "bench").map(|_| String::new())
                }).await.unwrap();
                let cfg = config.clone();
                let sample = db.write(move |conn| {
                    let started = Instant::now();
                    let result = commit_query_result(conn, OWNER, PROPERTY, Some(QueryEvaluation {
                        snapshot, config: cfg, results, refresh_proof: refresh,
                    }));
                    let ns = started.elapsed().as_nanos();
                    assert_eq!(result, Ok(false));
                    Ok(ns.to_string())
                }).await.unwrap().parse::<u128>().unwrap();
                if iteration >= 5 {
                    writer_ns += sample;
                }
            }
            println!("writer_benchmark pair={pair} measured=20 entities=1200 writer_ns={writer_ns}");
        }
    }

    #[tokio::test]
    async fn empty_query_receipt_survives_restart_and_rejects_an_overtaken_empty_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty-query.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:owner";
        let property = "test:q";
        let definition = r#"{"targetClass":"test:Target","filters":[]}"#;
        crate::owl::assert_raw_triples(&mut conn, &[
            Triple::new(owner, "rdf:type", Object::Iri("test:Owner".into())),
            Triple::new(property, "rdfs:domain", Object::Iri("test:Owner".into())),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        // @bug foundation:Bug_1798651806892
        // @ac foundation:AcceptanceCriterion_1798651817669
        let view = |conn: &Connection| crate::commands::formula_worker::calculation_state(conn, owner, property);
        assert_eq!(view(&conn), "unknown");
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        let app = tauri::test::mock_app();
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let (mut cache, mut predicates) = load_cache_and_predicates(&conn).unwrap();
        process_entity_update(app.handle(), &db, owner, &mut cache, &mut predicates,
            false, &[], &["rdf:type".to_owned()], None).await.unwrap();
        let mut reopened = Connection::open(&path).unwrap();
        let marker = crate::core_ontology::materialization::formula_materialization_iri(owner, property);
        let state = |conn: &Connection| crate::owl::get_literal_property(
            conn, &marker, "foundation:materializationState",
        ).unwrap();
        assert_eq!(state(&reopened).as_deref(), Some("query_empty"));
        let before_read = crate::owl::current_snapshot_tx(&reopened).unwrap();
        assert_eq!(view(&reopened), "empty");
        assert_eq!(view(&reopened), "empty");
        assert_eq!(crate::owl::current_snapshot_tx(&reopened).unwrap(), before_read);
        crate::owl::assert_raw_triples(&mut reopened, &[
            Triple::new("test:unrelated", "rdf:type", Object::Iri("test:Other".into())),
        ], "test").unwrap();
        assert_eq!(view(&reopened), "empty");
        let old = crate::owl::current_snapshot_tx(&reopened).unwrap();
        crate::owl::assert_raw_triples(&mut reopened, &[
            Triple::new("test:target", "rdf:type", Object::Iri("test:Target".into())),
        ], "test").unwrap();
        let config = query_property::parse_query_config(definition).unwrap();
        // The old receipt does not prove an empty result after a new target appeared.
        let overtaken = crate::owl::current_snapshot_tx(&reopened).unwrap();
        assert_eq!(view(&reopened), "unknown");
        assert_eq!(crate::owl::current_snapshot_tx(&reopened).unwrap(), overtaken);
        assert!(commit_fixture_query_result(&mut reopened, owner, property, &config, old, &[]).is_err());
        assert_eq!(state(&reopened).as_deref(), Some("query_empty"));
        assert!(refresh_query_result(&db, owner, property).await.unwrap());
        assert_eq!(state(&reopened).as_deref(), Some("query_nonempty"));
        assert_eq!(view(&reopened), "current");
        let members = crate::owl::get_all_iri_properties(&reopened, owner, property).unwrap();
        assert_eq!(members.len(), 1);
        assert!(members.iter().any(|id| id == "test:target"));
        let after_refresh = crate::owl::current_snapshot_tx(&reopened).unwrap();
        assert!(!refresh_query_result(&db, owner, property).await.unwrap());
        assert_eq!(crate::owl::current_snapshot_tx(&reopened).unwrap(), after_refresh);
        process_entity_update(app.handle(), &db, owner, &mut cache, &mut predicates,
            false, &[], &["rdf:type".to_owned()], None).await.unwrap();
        assert_eq!(state(&reopened).as_deref(), Some("query_nonempty"));
    }

    // @ac foundation:AcceptanceCriterion_1798651817669
    #[test]
    fn query_view_ignores_unrelated_owners_and_large_unrelated_batches() {
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:a";
        let prop = "test:targets";
        let text = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:owner","operator":"eq","value":"{{self.iri}}"}]}"#;
        let config = query_property::parse_query_config(text).unwrap();
        let link = |s: &str,p: &str,o: &str| Triple::new(s,p,Object::Iri(o.into()));
        let write = |conn: &mut Connection, facts: &[Triple]| crate::owl::assert_raw_triples(conn, facts,"isolated").unwrap();
        write(&mut conn, &[
            link(owner, "rdf:type", "test:Owner"),
            link(prop, "rdfs:domain", "test:Owner"),
            Triple::new(prop, "foundation:queryConfig", Object::Literal {
                value: text.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ]);
        let before = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(commit_fixture_query_result(&mut conn, owner, prop, &config, before, &[]).unwrap());
        let view = |conn: &Connection| query_view_state(conn, owner, prop, &config).unwrap();
        assert_eq!(view(&conn), "empty");
        write(&mut conn, &[
            link("test:new", "rdf:type", "test:Target"),
            link("test:new", "test:owner", "test:b"),
        ]);
        assert_eq!(view(&conn), "empty");
        for n in 0..33 {
            write(&mut conn, &[link(&format!("test:u{n}"), "rdf:type", "test:Other")]);
        }
        write(&mut conn, &(0..65).map(|n| link(&format!("test:b{n}"),"rdf:type","test:Other")).collect::<Vec<_>>());
        assert_eq!(view(&conn), "empty");
        let after = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(!commit_fixture_query_result(&mut conn, owner, prop, &config, after, &[]).unwrap());
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), after);
        write(&mut conn, &[link("test:new", "test:owner", owner)]);
        assert_eq!(view(&conn), "pending");
        let revision = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(commit_fixture_query_result(&mut conn, owner, prop, &config, revision, &["test:new".into()]).unwrap());
        assert_eq!(view(&conn), "current");
        write(&mut conn, &[link("test:new", "test:owner", "test:b")]);
        assert_eq!(view(&conn), "pending");
    }

    // @bug foundation:Bug_1798849148113
    #[tokio::test]
    async fn bug_1798849148113_query_recovers_after_reopen_and_unrelated_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("query.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:owner";
        let prop = "test:query";
        let text = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}]}"#;
        let config = query_property::parse_query_config(text).unwrap();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples(&mut conn, &[
            iri(owner, "rdf:type", "test:Owner"),
            iri(prop, "rdfs:domain", "test:Owner"),
            Triple::new(prop, "foundation:queryConfig", Object::Literal {
                value: text.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let snapshot = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(commit_fixture_query_result(&mut conn, owner, prop, &config, snapshot, &[]).unwrap());
        for n in 0..65 {
            crate::owl::assert_raw_triples(&mut conn, &[
                iri(&format!("test:other{n}"), "test:eligible", "test:yes"),
            ], "test").unwrap();
        }
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let conn = Connection::open(&path).unwrap();
        assert_eq!(query_view_state(&conn, owner, prop, &config).unwrap(), "unknown");
        let executor = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        assert!(refresh_query_result(&executor, owner, prop).await.unwrap());
        assert_eq!(query_view_state(&conn, owner, prop, &config).unwrap(), "empty");
    }

    #[test]
    fn query_refresh_renews_unchanged_empty_proof_and_wakes_consumers_once() {
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:owner";
        let prop = "test:empty";
        let text = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:ready","operator":"exists"}]}"#;
        let config = query_property::parse_query_config(text).unwrap();
        let link = |s: &str,p: &str,o: &str| Triple::new(s,p,Object::Iri(o.into()));
        crate::owl::assert_raw_triples(&mut conn, &[
            link(owner, "rdf:type", "test:Owner"),
            link(prop, "rdfs:domain", "test:Owner"),
            Triple::new(prop, "foundation:queryConfig", Object::Literal {
                value: text.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "isolated").unwrap();
        let commit = |db: &mut Connection| {
            let tx = crate::owl::current_snapshot_tx(db).unwrap();
            commit_fixture_query_result(db, owner, prop, &config, tx, &[]).unwrap()
        };
        assert!(commit(&mut conn));
        crate::owl::assert_raw_triples(&mut conn, &[link("test:new", "rdf:type", "test:Target")], "isolated").unwrap();
        assert_eq!(query_view_state(&conn, owner, prop, &config).unwrap(), "pending");
        assert!(commit(&mut conn));
        assert_eq!(query_view_state(&conn, owner, prop, &config).unwrap(), "empty");
        let done = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(!commit(&mut conn));
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), done);
    }

    #[test]
    fn revision_fence_rejects_stale_snapshot_and_accepts_target_or_newer() {
        assert!(ensure_revision_observed(41, 42).is_err());
        assert!(ensure_revision_observed(42, 42).is_ok());
        assert!(ensure_revision_observed(43, 42).is_ok());
    }

    #[test]
    fn enqueue_failure_is_reported_and_does_not_leave_pending_count() {
        let (sender, receiver) = unbounded_channel();
        drop(receiver);
        let worker = QueryWorker {
            sender,
            waiters: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            pending_commands: Arc::new(AtomicUsize::new(0)),
            active_entity: Arc::new(Mutex::new(None)),
            startup_error: Arc::new(Mutex::new(None)),
            direct_filter_predicates: Arc::new(RwLock::new(HashSet::new())),
            confirmations: Arc::new(Mutex::new(HashMap::new())),
            abort_handle: None,
        };
        let result = worker.enqueue(WorkerCommand::Enqueue {
            entity_iri: "foundation:test".into(),
            written_predicates: vec![],
            written_facts: None,
            force_reload: false,
            barrier_id: Some(7),
            correlations: vec![],
        });
        assert!(result.is_err());
        assert_eq!(worker.pending_commands.load(Ordering::Acquire), 0);
        assert!(!worker.request_confirmation("test:owner", "test:query", 3));
        assert_eq!(worker.confirmation_phase("test:owner", "test:query"), None);
        assert_eq!(worker.pending_commands.load(Ordering::Acquire), 0);
    }

    #[test]
    fn confirmation_coalesces_requests_and_does_not_reactivate_failure() {
        let (sender, mut receiver) = unbounded_channel();
        let worker = QueryWorker {
            sender,
            waiters: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            pending_commands: Arc::new(AtomicUsize::new(0)),
            active_entity: Arc::new(Mutex::new(None)),
            startup_error: Arc::new(Mutex::new(None)),
            direct_filter_predicates: Arc::new(RwLock::new(HashSet::new())),
            confirmations: Arc::new(Mutex::new(HashMap::new())),
            abort_handle: None,
        };
        std::thread::scope(|scope| {
            for n in 0..24 {
                let worker = &worker;
                scope.spawn(move || assert!(worker.request_confirmation("o", "p", 5 + (n % 2))));
            }
        });
        assert_eq!(worker.pending_commands.load(Ordering::Acquire), 1);
        assert!(matches!(receiver.try_recv(), Ok(WorkerCommand::Verify { .. })));
        assert!(receiver.try_recv().is_err());
        let mut entries = worker.confirmations.lock().unwrap();
        let entry = entries.get_mut(&("o".into(), "p".into())).unwrap();
        assert_eq!(entry.requested, 6);
        entry.failed = true;
        drop(entries);
        assert!(!worker.request_confirmation("o", "p", 7));
        assert_eq!(worker.confirmation_phase("o", "p"), Some("failed"));
        *worker.startup_error.lock().unwrap() = Some("worker unavailable".into());
        assert!(!worker.request_confirmation("other", "p", 8));
        assert_eq!(worker.confirmation_phase("other", "p"), None);
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn accepted_confirmation_is_not_reported_after_receiver_closes() {
        let (sender, receiver) = unbounded_channel();
        let worker = QueryWorker {
            sender, waiters: Mutex::new(HashMap::new()), next_barrier_id: AtomicU64::new(1),
            pending_commands: Arc::new(AtomicUsize::new(0)), active_entity: Arc::new(Mutex::new(None)),
            startup_error: Arc::new(Mutex::new(None)), direct_filter_predicates: Arc::new(RwLock::new(HashSet::new())),
            confirmations: Arc::new(Mutex::new(HashMap::new())),
            abort_handle: None,
        };
        assert!(worker.request_confirmation("owner", "property", 5));
        assert_eq!(worker.confirmation_phase("owner", "property"), Some("pending"));
        drop(receiver);
        assert!(!worker.request_confirmation("owner", "property", 6));
        assert_eq!(worker.confirmation_phase("owner", "property"), None);
        assert_eq!(worker.pending_commands.load(Ordering::Acquire), 0);
        assert!(worker.confirmations.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn accepted_work_is_cleared_after_worker_abort_and_new_worker_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aborted-confirmation.sqlite");
        let mut initial = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:abort-owner";
        let property = "test:abort-query";
        let definition = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}]}"#;
        let config = query_property::parse_query_config(definition).unwrap();
        let link = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples(&mut initial, &[
            link(owner, "rdf:type", "test:Owner"), link(property, "rdfs:domain", "test:Owner"),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let tx = crate::owl::current_snapshot_tx(&initial).unwrap();
        assert!(commit_fixture_query_result(&mut initial, owner, property, &config, tx, &[]).unwrap());
        for n in 0..65 {
            crate::owl::assert_raw_triples(&mut initial, &[link(&format!("test:abort-other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        let tx = crate::owl::current_snapshot_tx(&initial).unwrap();
        initial.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(initial);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let app = tauri::test::mock_app();
        app.manage(crate::commands::formula_worker::FormulaWorker::spawn(app.handle().clone(), db.clone()));
        app.manage(QueryWorker::spawn(app.handle().clone(), db.clone()));
        let worker = app.state::<QueryWorker>();
        let (ready, ready_rx) = oneshot::channel();
        let (resume, resume_rx) = oneshot::channel();
        CONFIRMATION_TEST_HOOK.lock().unwrap().insert(owner.into(), (ready, resume_rx));
        assert!(worker.request_confirmation(owner, property, tx));
        tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx).await.unwrap().unwrap();
        assert_eq!(worker.confirmation_phase(owner, property), Some("running"));
        assert!(worker.request_confirmation(owner, "test:queued", tx));
        assert_eq!(worker.confirmation_phase(owner, "test:queued"), Some("pending"));
        worker.confirmations.lock().unwrap().insert((owner.into(), "test:suspended".into()),
            Confirmation { requested: tx, running: false, failed: true, done: false });
        worker.abort_handle.as_ref().unwrap().abort();
        drop(resume);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if worker.sender.is_closed() && worker.confirmation_phase(owner, property).is_none()
                    && worker.confirmation_phase(owner, "test:queued").is_none()
                    && worker.pending_commands.load(Ordering::Acquire) == 0
                    && worker.active_entity.lock().unwrap().is_none() { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("worker shutdown must release accepted and queued work");
        assert_eq!(worker.confirmation_phase(owner, "test:suspended"), Some("failed"));
        for _ in 0..5 {
            assert!(!worker.request_confirmation(owner, "test:suspended", tx + 1));
            assert!(!worker.request_confirmation(owner, property, tx + 1));
        }
        assert!(app.state::<crate::commands::formula_worker::FormulaWorker>().field_phase(owner, property).is_none());
        let fresh = tauri::test::mock_app();
        fresh.manage(QueryWorker::spawn(fresh.handle().clone(), db));
        let new_worker = fresh.state::<QueryWorker>();
        let conn = Connection::open(&path).unwrap();
        assert!(new_worker.confirm_visible_query(&conn, owner, property, crate::owl::current_snapshot_tx(&conn).unwrap()));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if query_view_state(&conn, owner, property, &config).unwrap() == "empty"
                    && new_worker.confirmation_phase(owner, property).is_none() { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("new worker must recover the unconfirmed query");
    }

    #[tokio::test]
    async fn failed_confirmation_stays_suspended_when_worker_closes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("failed-confirmation.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let (owner, property) = ("test:failure-owner", "test:failure-query");
        let definition = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}]}"#;
        let config = query_property::parse_query_config(definition).unwrap();
        let link = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let literal = |value: &str| Triple::new(property, "foundation:queryConfig", Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        });
        crate::owl::assert_raw_triples(&mut conn, &[link(owner, "rdf:type", "test:Owner"),
            link(property, "rdfs:domain", "test:Owner"), literal(definition)], "test").unwrap();
        let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(commit_fixture_query_result(&mut conn, owner, property, &config, tx, &[]).unwrap());
        for n in 0..65 {
            crate::owl::assert_raw_triples(&mut conn, &[link(&format!("test:failure-other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let app = tauri::test::mock_app();
        app.manage(QueryWorker::spawn(app.handle().clone(), db.clone()));
        let worker = app.state::<QueryWorker>();
        let mut conn = Connection::open(&path).unwrap();
        let (ready, ready_rx) = oneshot::channel();
        let (resume, resume_rx) = oneshot::channel();
        CONFIRMATION_TEST_HOOK.lock().unwrap().insert(owner.into(), (ready, resume_rx));
        assert!(worker.confirm_visible_query(&conn, owner, property, crate::owl::current_snapshot_tx(&conn).unwrap()));
        tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx).await.unwrap().unwrap();
        crate::owl::assert_raw_triples(&mut conn, &[literal("invalid query")], "test").unwrap();
        resume.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while worker.confirmation_phase(owner, property) != Some("failed") {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("the failed evaluation must suspend confirmation");
        for _ in 0..5 {
            assert!(!worker.request_confirmation(owner, property, crate::owl::current_snapshot_tx(&conn).unwrap()));
            assert_eq!(worker.confirmation_phase(owner, property), Some("failed"));
        }
        worker.abort_handle.as_ref().unwrap().abort();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !worker.sender.is_closed() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
        }).await.unwrap();
        assert_eq!(worker.confirmation_phase(owner, property), Some("failed"));
        assert!(!worker.request_confirmation(owner, property, crate::owl::current_snapshot_tx(&conn).unwrap()));
        crate::owl::assert_raw_triples(&mut conn, &[literal(definition)], "test").unwrap();
        let fresh = tauri::test::mock_app();
        fresh.manage(QueryWorker::spawn(fresh.handle().clone(), db));
        let new_worker = fresh.state::<QueryWorker>();
        assert!(new_worker.confirm_visible_query(&conn, owner, property, crate::owl::current_snapshot_tx(&conn).unwrap()));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if query_view_state(&conn, owner, property, &config).unwrap() == "empty"
                    && new_worker.confirmation_phase(owner, property).is_none() { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("a new worker should recover after the definition is fixed");
    }

    #[tokio::test]
    async fn confirmation_covers_relevant_change_during_evaluation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("confirmation-race.sqlite");
        let mut initial = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:confirmation-race-owner";
        let property = "test:confirmation-race-query";
        let definition = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}]}"#;
        let config = query_property::parse_query_config(definition).unwrap();
        let link = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples(&mut initial, &[
            link(owner, "rdf:type", "test:Owner"),
            link(property, "rdfs:domain", "test:Owner"),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let tx = crate::owl::current_snapshot_tx(&initial).unwrap();
        assert!(commit_fixture_query_result(&mut initial, owner, property, &config, tx, &[]).unwrap());
        for n in 0..65 {
            crate::owl::assert_raw_triples(&mut initial, &[link(&format!("test:race-other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        let tx = crate::owl::current_snapshot_tx(&initial).unwrap();
        initial.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(initial);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let app = tauri::test::mock_app();
        app.manage(QueryWorker::spawn(app.handle().clone(), db));
        let worker = app.state::<QueryWorker>();
        let (ready_tx, ready_rx) = oneshot::channel();
        let (resume_tx, resume_rx) = oneshot::channel();
        CONFIRMATION_TEST_HOOK.lock().unwrap().insert(owner.into(), (ready_tx, resume_rx));
        assert!(worker.request_confirmation(owner, property, tx));
        tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx).await.unwrap().unwrap();
        assert_eq!(worker.confirmation_phase(owner, property), Some("running"));
        let mut conn = Connection::open(&path).unwrap();
        crate::owl::assert_raw_triples(&mut conn, &[
            link("test:confirmation-race-target", "rdf:type", "test:Target"),
            link("test:confirmation-race-target", "test:eligible", "test:yes"),
        ], "test").unwrap();
        let newer = crate::owl::current_snapshot_tx(&conn).unwrap();
        worker.note_confirmation_revision(owner, property, newer);
        assert!(worker.request_confirmation(owner, property, newer));
        resume_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while worker.confirmation_phase(owner, property).is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(query_view_state(&conn, owner, property, &config).unwrap(), "current");
        assert_eq!(crate::owl::get_all_iri_properties(&conn, owner, property).unwrap(), vec!["test:confirmation-race-target"]);
    }

    #[test]
    fn widget_race_uses_normal_event_once_and_covers_new_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("widget-event-race.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let (owner, property) = ("test:ipc-race-owner", "test:ipc-race-query");
        let definition = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}]}"#;
        let link = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples(&mut conn, &[
            link("test:Owner", "rdf:type", "owl:Class"), link(owner, "rdf:type", "test:Owner"),
            link(property, "rdf:type", "owl:ObjectProperty"), link(property, "rdfs:domain", "test:Owner"),
            link(property, "rdfs:range", "test:Target"),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, property, tx, "query_empty").unwrap();
        for n in 0..65 {
            crate::owl::assert_raw_triples(&mut conn, &[link(&format!("test:ipc-race-other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let (started, started_rx) = oneshot::channel();
        let (start, start_rx) = oneshot::channel();
        let app = tauri::test::mock_builder().manage(db.clone())
            .manage(QueryWorkerStartHook(Mutex::new(Some((started, start_rx)))))
            .invoke_handler(tauri::generate_handler![crate::commands::entity::widget_inspector__get_entity_property_snapshot])
            .build(tauri::test::mock_context(tauri::test::noop_assets())).unwrap();
        app.manage(crate::commands::formula_worker::FormulaWorker::spawn(app.handle().clone(), db.clone()));
        app.manage(QueryWorker::spawn(app.handle().clone(), db));
        tauri::async_runtime::block_on(async { tokio::time::timeout(std::time::Duration::from_secs(5), started_rx).await.unwrap().unwrap() });
        let worker = app.state::<QueryWorker>();
        worker.enqueue(WorkerCommand::Enqueue { entity_iri: owner.into(), written_predicates: vec![], written_facts: None,
            force_reload: false, barrier_id: None, correlations: vec![] }).unwrap();
        let window = tauri::WebviewWindowBuilder::new(&app, "event-race", Default::default()).build().unwrap();
        let read = || {
            let req = tauri::webview::InvokeRequest {
                cmd: "widget_inspector__get_entity_property_snapshot".into(), callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1), url: "tauri://localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(serde_json::json!({"entityIri":owner,"propertyIris":[property]})),
                headers: Default::default(), invoke_key: tauri::test::INVOKE_KEY.into(),
            };
            let body = tauri::test::get_ipc_response(&window, req).unwrap().deserialize::<String>().unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            value["properties"][0]["calculationState"].as_str().unwrap().to_owned()
        };
        let queued_state = read();
        assert_eq!(queued_state, "pending");
        assert_eq!(worker.pending_commands.load(Ordering::Acquire), 2);
        CONFIRMATION_EVALUATIONS.lock().unwrap().insert(owner.into(), 0);
        let (ready, ready_rx) = oneshot::channel();
        let (resume, resume_rx) = oneshot::channel();
        CONFIRMATION_TEST_HOOK.lock().unwrap().insert(owner.into(), (ready, resume_rx));
        start.send(()).unwrap();
        tauri::async_runtime::block_on(async { tokio::time::timeout(std::time::Duration::from_secs(5), ready_rx).await.unwrap().unwrap() });
        let mut conn = Connection::open(&path).unwrap();
        crate::owl::assert_raw_triples(&mut conn, &[
            link("test:ipc-race-target", "rdf:type", "test:Target"),
            link("test:ipc-race-target", "test:eligible", "test:yes"),
        ], "test").unwrap();
        let running_state = read();
        assert_eq!(running_state, "running", "active normal work must take precedence over a queued confirmation");
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut node = Command::new("node").current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["--input-type=module", "-e", "import { calculationLabel } from '../src/lib/calculationDisplay.js'; import { readFileSync } from 'node:fs'; console.log(JSON.stringify(JSON.parse(readFileSync(0,'utf8')).map(s=>calculationLabel(s,false))));"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        node.stdin.take().unwrap().write_all(serde_json::json!([queued_state, running_state]).to_string().as_bytes()).unwrap();
        let labels = node.wait_with_output().unwrap();
        assert!(labels.status.success());
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&labels.stdout).unwrap(), serde_json::json!(["Aguardando cálculo", "Calculando…"]));
        resume.send(()).unwrap();
        let started = std::time::Instant::now();
        while read() != "current" {
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(crate::owl::get_all_iri_properties(&conn, owner, property).unwrap(), vec!["test:ipc-race-target"]);
        let count = CONFIRMATION_EVALUATIONS.lock().unwrap().remove(owner).unwrap();
        assert_eq!(count, 2, "the normal event should evaluate N and retry N+1, without another query evaluation");
    }

    #[test]
    fn widget_read_after_accepted_worker_shutdown_is_unconfirmed_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("widget-closed.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let (owner, property) = ("test:ipc-close-owner", "test:ipc-close-query");
        let definition = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}]}"#;
        let link = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples(&mut conn, &[
            link("test:Owner", "rdf:type", "owl:Class"), link(owner, "rdf:type", "test:Owner"),
            link(property, "rdf:type", "owl:ObjectProperty"), link(property, "rdfs:domain", "test:Owner"),
            link(property, "rdfs:range", "test:Target"),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, property, tx, "query_empty").unwrap();
        for n in 0..65 {
            crate::owl::assert_raw_triples(&mut conn, &[link(&format!("test:ipc-close-other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let (started, started_rx) = oneshot::channel();
        let (_start, start_rx) = oneshot::channel();
        let app = tauri::test::mock_builder().manage(db.clone())
            .manage(QueryWorkerStartHook(Mutex::new(Some((started, start_rx)))))
            .invoke_handler(tauri::generate_handler![crate::commands::entity::widget_inspector__get_entity_property_snapshot])
            .build(tauri::test::mock_context(tauri::test::noop_assets())).unwrap();
        app.manage(crate::commands::formula_worker::FormulaWorker::spawn(app.handle().clone(), db.clone()));
        app.manage(QueryWorker::spawn(app.handle().clone(), db.clone()));
        tauri::async_runtime::block_on(async { tokio::time::timeout(std::time::Duration::from_secs(5), started_rx).await.unwrap().unwrap() });
        let window = tauri::WebviewWindowBuilder::new(&app, "close-widget", Default::default()).build().unwrap();
        let read = |window: &tauri::WebviewWindow<tauri::test::MockRuntime>| {
            let req = tauri::webview::InvokeRequest {
                cmd: "widget_inspector__get_entity_property_snapshot".into(), callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1), url: "tauri://localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(serde_json::json!({"entityIri":owner,"propertyIris":[property]})),
                headers: Default::default(), invoke_key: tauri::test::INVOKE_KEY.into(),
            };
            let body = tauri::test::get_ipc_response(window, req).unwrap().deserialize::<String>().unwrap();
            let value: serde_json::Value = serde_json::from_str(&body).unwrap();
            value["properties"][0]["calculationState"].as_str().unwrap().to_owned()
        };
        assert_eq!(read(&window), "pending");
        let worker = app.state::<QueryWorker>();
        assert_eq!(worker.pending_commands.load(Ordering::Acquire), 1);
        worker.abort_handle.as_ref().unwrap().abort();
        let started = std::time::Instant::now();
        while !worker.sender.is_closed() {
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for _ in 0..5 { assert_eq!(read(&window), "unknown"); }
        assert_eq!(worker.confirmation_phase(owner, property), None);
        assert_eq!(worker.pending_commands.load(Ordering::Acquire), 0);
        assert!(worker.active_entity.lock().unwrap().is_none());
        let fresh = tauri::test::mock_builder().manage(db.clone())
            .invoke_handler(tauri::generate_handler![crate::commands::entity::widget_inspector__get_entity_property_snapshot])
            .build(tauri::test::mock_context(tauri::test::noop_assets())).unwrap();
        fresh.manage(crate::commands::formula_worker::FormulaWorker::spawn(fresh.handle().clone(), db.clone()));
        fresh.manage(QueryWorker::spawn(fresh.handle().clone(), db));
        let fresh_window = tauri::WebviewWindowBuilder::new(&fresh, "recovered-widget", Default::default()).build().unwrap();
        let started = std::time::Instant::now();
        while read(&fresh_window) != "empty" {
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[tokio::test]
    async fn failed_cache_bootstrap_is_returned_to_waiting_barrier() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("query-worker-bootstrap-failure.db");
        let connection = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let executor = DbExecutor::new(connection, db_path);
        let (sender, _receiver) = unbounded_channel();
        let worker = QueryWorker {
            sender,
            waiters: Mutex::new(HashMap::new()),
            next_barrier_id: AtomicU64::new(1),
            pending_commands: Arc::new(AtomicUsize::new(0)),
            active_entity: Arc::new(Mutex::new(None)),
            startup_error: Arc::new(Mutex::new(Some(
                "query worker initial cache load failed: fixture".into(),
            ))),
            direct_filter_predicates: Arc::new(RwLock::new(HashSet::new())),
            confirmations: Arc::new(Mutex::new(HashMap::new())),
            abort_handle: None,
        };
        let result = worker
            .await_drained(
                &executor,
                "foundation:test",
                "execution",
                "step",
                "node",
                None,
                None,
            )
            .await;
        assert_eq!(
            result,
            Err("query worker initial cache load failed: fixture".into())
        );
    }

    #[tokio::test]
    async fn worker_termination_failure_resolves_query_barrier() {
        let app = tauri::test::mock_app();
        let (sender, _receiver) = unbounded_channel();
        let (waiter, receiver) = oneshot::channel();
        let worker = QueryWorker {
            sender,
            waiters: Mutex::new(HashMap::from([(9, waiter)])),
            next_barrier_id: AtomicU64::new(1),
            pending_commands: Arc::new(AtomicUsize::new(0)),
            active_entity: Arc::new(Mutex::new(None)),
            startup_error: Arc::new(Mutex::new(None)),
            direct_filter_predicates: Arc::new(RwLock::new(HashSet::new())),
            confirmations: Arc::new(Mutex::new(HashMap::new())),
            abort_handle: None,
        };
        app.manage(worker);

        fail_all_waiters(
            app.handle(),
            "query worker terminated unexpectedly: panic".into(),
        );
        assert_eq!(
            receiver.await.unwrap(),
            Err("query worker terminated unexpectedly: panic".into())
        );
    }

    async fn measured_read(
        executor: DbExecutor,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    ) -> Result<(), String> {
        executor
            .read(move |_conn| {
                let current = active.fetch_add(1, Ordering::AcqRel) + 1;
                update_atomic_max(&peak, current);
                std::thread::sleep(std::time::Duration::from_millis(20));
                active.fetch_sub(1, Ordering::AcqRel);
                Ok(String::new())
            })
            .await
            .map(|_| ())
    }

    fn update_atomic_max(target: &AtomicUsize, candidate: usize) {
        let mut current = target.load(Ordering::Acquire);
        while candidate > current {
            match target.compare_exchange_weak(
                current,
                candidate,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
    }

    #[tokio::test]
    async fn test_query_worker_executor_notify_to_drain_with_170_entities() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("query-worker-harness.db");
        let mut connection = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let query_property = "foundation:harnessPaymentsQuery";
        let account = "foundation:harnessAccount";
        let mut setup_triples = vec![
            Triple::new(
                query_property,
                "foundation:queryConfig",
                Object::Literal {
                    value: r#"{"targetClass":"foundation:HarnessPayment","filters":[]}"#.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            Triple::new(
                query_property,
                "rdfs:domain",
                Object::Iri("foundation:HarnessAccount".into()),
            ),
            Triple::new(
                account,
                "rdf:type",
                Object::Iri("foundation:HarnessAccount".into()),
            ),
        ];
        store::assert_triples(&mut connection, &setup_triples, "query_worker_test").unwrap();
        setup_triples.clear();

        let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
        let executor = DbExecutor::new_with_notify(connection, db_path, Some(notify_tx));
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();
        let worker = QueryWorker::spawn(app_handle.clone(), executor.clone());
        app.manage(worker);
        register_listener(app_handle.clone());

        let notifications_seen = Arc::new(AtomicUsize::new(0));
        let seen_by_forwarder = notifications_seen.clone();
        let app_for_forwarder = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            while let Some((subjects, _, written_triples)) = notify_rx.recv().await {
                let batch_tx = written_triples
                    .iter()
                    .map(|triple| triple.tx)
                    .max()
                    .unwrap_or(0);
                for (entity, predicates) in subjects {
                    crate::realtime::emit_entity_changed_internal(
                        &app_for_forwarder,
                        &entity,
                        &predicates,
                        batch_tx,
                    );
                    seen_by_forwarder.fetch_add(1, Ordering::Release);
                }
            }
        });

        let test_started = Instant::now();
        for index in 0..170usize {
            let entity_iri = format!("foundation:harnessPayment-{index}");
            let entity_for_write = entity_iri.clone();
            executor
                .write(move |conn| {
                    let triple = Triple::new(
                        entity_for_write,
                        "rdf:type",
                        Object::Iri("foundation:HarnessPayment".into()),
                    );
                    store::assert_triples(conn, &[triple], "query_worker_test")
                        .map(|tx| tx.to_string())
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap();
        }

        while notifications_seen.load(Ordering::Acquire) < 170 {
            tokio::task::yield_now().await;
        }
        let worker = app.state::<QueryWorker>();
        for index in 0..170usize {
            let entity_iri = format!("foundation:harnessPayment-{index}");
            worker
                .await_drained(
                    &executor,
                    &entity_iri,
                    "synthetic-execution",
                    "synthetic-step",
                    "synthetic-node",
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        let query_property_for_read = query_property.to_string();
        let account_for_read = account.to_string();
        let materialized_count: i64 = executor
            .read(move |conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM triples WHERE subject = ?1 AND predicate = ?2 AND is_current = 1 AND retracted = 0",
                    rusqlite::params![account_for_read, query_property_for_read],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(materialized_count, 170);

        let query_tx_before_burst: i64 = executor
            .read(move |conn| {
                conn.query_row(
                    "SELECT COALESCE(MAX(tx), 0) FROM triples WHERE subject = ?1 AND predicate = ?2",
                    rusqlite::params![account, query_property],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        for _ in 0..170 {
            crate::realtime::emit_entity_changed_internal(
                &app_handle,
                "foundation:harnessPayment-0",
                &["rdf:type".to_string()],
                0,
            );
        }
        worker
            .await_drained(
                &executor,
                "foundation:harnessPayment-0",
                "synthetic-burst",
                "synthetic-step",
                "synthetic-node",
                None,
                None,
            )
            .await
            .unwrap();
        let query_tx_after_burst: i64 = executor
            .read(move |conn| {
                conn.query_row(
                    "SELECT COALESCE(MAX(tx), 0) FROM triples WHERE subject = ?1 AND predicate = ?2",
                    rusqlite::params!["foundation:harnessAccount", "foundation:harnessPaymentsQuery"],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(query_tx_before_burst, query_tx_after_burst);

        let active_reads = Arc::new(AtomicUsize::new(0));
        let peak_reads = Arc::new(AtomicUsize::new(0));
        let read_started = Instant::now();
        let mut reads = FuturesUnordered::new();
        for _ in 0..48 {
            reads.push(measured_read(
                executor.clone(),
                active_reads.clone(),
                peak_reads.clone(),
            ));
        }
        while let Some(result) = reads.next().await {
            result.unwrap();
        }
        let read_batch_ms = read_started.elapsed().as_millis();
        eprintln!(
            "[QUERY_WORKER_INTEGRATION_TEST] writes=170 notifications={} materialized={} duplicate_burst=170 output_tx_unchanged=true concurrent_reads=48 peak_reads={} read_batch_ms={} total_ms={}",
            notifications_seen.load(Ordering::Acquire),
            materialized_count,
            peak_reads.load(Ordering::Acquire),
            read_batch_ms,
            test_started.elapsed().as_millis()
        );
    }

    fn setup_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE transactions (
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
             WHERE is_current = 1 AND retracted = 0;",
        )
        .unwrap();
        conn
    }

    fn insert_triple_iri(conn: &Connection, subject: &str, predicate: &str, object: &str, tx: i64) {
        conn.execute(
            "UPDATE triples SET is_current = 0 WHERE subject = ?1 AND predicate = ?2",
            rusqlite::params![subject, predicate],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO triples (subject, predicate, object, object_type, tx, origin_id, created_at, retracted, is_current)
             VALUES (?1, ?2, ?3, 'iri', ?4, 1, 0, 0, 1)",
            rusqlite::params![subject, predicate, object, tx],
        ).unwrap();
    }

    fn insert_triple_literal(
        conn: &Connection,
        subject: &str,
        predicate: &str,
        value: &str,
        tx: i64,
    ) {
        conn.execute(
            "UPDATE triples SET is_current = 0 WHERE subject = ?1 AND predicate = ?2",
            rusqlite::params![subject, predicate],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO triples (subject, predicate, object_value, object_type, tx, origin_id, created_at, retracted, is_current)
             VALUES (?1, ?2, ?3, 'literal', ?4, 1, 0, 0, 1)",
            rusqlite::params![subject, predicate, value, tx],
        ).unwrap();
    }

    fn count_triples(conn: &Connection, subject: &str, predicate: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM triples_current WHERE subject = ? AND predicate = ?",
            rusqlite::params![subject, predicate],
            |row| row.get(0),
        )
        .unwrap_or(0)
    }

    fn max_tx(conn: &Connection, subject: &str, predicate: &str) -> i64 {
        conn.query_row(
            "SELECT COALESCE(MAX(tx), 0) FROM triples WHERE subject = ? AND predicate = ?",
            rusqlite::params![subject, predicate],
            |row| row.get(0),
        )
        .unwrap_or(0)
    }

    fn seed_query_materialization_db(conn: &Connection, target_count: usize) -> String {
        let property = "foundation:paymentsQuery";
        insert_triple_literal(
            conn,
            property,
            "foundation:queryConfig",
            r#"{"targetClass":"foundation:Payment","filters":[]}"#,
            1,
        );
        insert_triple_iri(conn, property, "rdfs:domain", "foundation:Account", 1);
        insert_triple_iri(
            conn,
            "foundation:account-1",
            "rdf:type",
            "foundation:Account",
            1,
        );
        for index in 0..target_count {
            insert_triple_iri(
                conn,
                &format!("foundation:payment-{index}"),
                "rdf:type",
                "foundation:Payment",
                index as i64 + 2,
            );
        }
        property.to_string()
    }

    fn materialize_for_event(
        conn: &mut Connection,
        entity_iri: &str,
        cache: &[CachedQueryProperty],
    ) -> (u128, u128, u128) {
        let collect_started = Instant::now();
        let jobs = collect_affected_jobs(conn, entity_iri, cache);
        let collect_ms = collect_started.elapsed().as_micros();
        let mut evaluation_ms = 0;
        let mut write_ms = 0;
        for (owner, property, config) in jobs {
            let evaluation_started = Instant::now();
            let results = query_property::evaluate_query(conn, &owner, &config).unwrap();
            evaluation_ms += evaluation_started.elapsed().as_micros();
            let write_started = Instant::now();
            update_query_property_triples(conn, &owner, &property, &results).unwrap();
            write_ms += write_started.elapsed().as_micros();
        }
        (collect_ms, evaluation_ms, write_ms)
    }

    async fn signal_drain_after_delay(sender: tokio::sync::oneshot::Sender<()>) {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let _ = sender.send(());
    }

    /// Exercita coleta, avaliação e escrita de query-property com carga isolada.
    /// Não sobe automação nem chama o banco vivo; a etapa de barrier é representada
    /// por oneshot após todo o lote ser materializado.
    #[test]
    fn test_query_materialization_load_harness_170_writes() {
        use tokio::sync::oneshot;

        for target_count in [1usize, 170usize] {
            let mut conn = setup_db();
            let property = seed_query_materialization_db(&conn, target_count);
            let cache = load_query_property_cache(&conn);
            let queue_started = Instant::now();
            let mut batch: HashMap<
                String,
                (Vec<String>, bool, Vec<u64>, Vec<MaterializationCorrelation>, Option<Vec<(String, String)>>),
            > = HashMap::new();
            let mut queued_at_by_entity = HashMap::new();
            for index in 0..target_count {
                let entity = format!("foundation:payment-{index}");
                queued_at_by_entity.insert(entity.clone(), Instant::now());
                let entry = batch
                    .entry(entity)
                    .or_insert((vec![], false, vec![], vec![], Some(vec![])));
                merge_into_batch_entry(entry, vec!["rdf:type".to_string()], false, None, vec![], None);
            }
            let enqueue_duration_us = queue_started.elapsed().as_micros();
            let queue_depth = batch.len();
            let mut collect_ms = 0;
            let mut evaluation_ms = 0;
            let mut write_ms = 0;
            let mut queue_wait_us = 0;
            let materialization_started = Instant::now();
            let mut active_entity = None;
            for entity in batch.keys() {
                active_entity = Some(entity.clone());
                assert_eq!(active_entity.as_deref().unwrap_or_default(), entity);
                queue_wait_us += queued_at_by_entity[entity].elapsed().as_micros();
                let durations = materialize_for_event(&mut conn, entity, &cache);
                collect_ms += durations.0;
                evaluation_ms += durations.1;
                write_ms += durations.2;
                active_entity = None;
            }
            let materialization_ms = materialization_started.elapsed().as_micros();
            let (barrier_tx, barrier_rx) = oneshot::channel::<()>();
            let barrier_started = Instant::now();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            runtime.spawn(signal_drain_after_delay(barrier_tx));
            runtime.block_on(barrier_rx).unwrap();
            let barrier_ms = barrier_started.elapsed().as_micros();
            assert!(active_entity.is_none());
            assert_eq!(
                count_triples(&conn, "foundation:account-1", &property),
                target_count as i64
            );
            eprintln!(
                "[QUERY_WORKER_TEST] targets={} enqueue_us={} queue_wait_us={} queue_depth={} active_entity={} collect_us={} evaluation_us={} write_us={} materialization_us={} await_drained_us={}",
                target_count, enqueue_duration_us, queue_wait_us, queue_depth, active_entity.as_deref().unwrap_or("none"),
                collect_ms, evaluation_ms, write_ms, materialization_ms, barrier_ms
            );
        }

        let mut conn = setup_db();
        let property = seed_query_materialization_db(&conn, 1);
        let cache = load_query_property_cache(&conn);
        let entity = "foundation:payment-0";
        let mut entry = (vec![], false, vec![], vec![], Some(vec![]));
        let mut duplicate_count = 0;
        for _ in 0..170 {
            duplicate_count += 1;
            merge_into_batch_entry(
                &mut entry,
                vec!["rdf:type".to_string()],
                false,
                None,
                vec![],
                None,
            );
        }
        assert_eq!(duplicate_count, 170);
        assert_eq!(entry.0.len(), 1);
        let (collect_ms, evaluation_ms, write_ms) =
            materialize_for_event(&mut conn, entity, &cache);
        assert_eq!(count_triples(&conn, "foundation:account-1", &property), 1);
        eprintln!(
            "[QUERY_WORKER_TEST] duplicate_burst=170 deduplicated_entities=1 collect_us={} evaluation_us={} write_us={}",
            collect_ms, evaluation_ms, write_ms
        );
    }

    /// Calling `update_query_property_triples` twice with the same set must not
    /// write a new TX on the second call (idempotent — prevents oscillation loops).
    #[test]
    fn test_no_write_when_set_unchanged() {
        let mut conn = setup_db();
        let owner = "foundation:Owner1";
        let prop = "foundation:queryProp";
        let values = vec!["foundation:A".to_string(), "foundation:B".to_string()];

        let changed_first = update_query_property_triples(&mut conn, owner, prop, &values).unwrap();
        assert!(changed_first, "first write must report changed=true");

        let tx_after_first = max_tx(&conn, owner, prop);
        let changed_second =
            update_query_property_triples(&mut conn, owner, prop, &values).unwrap();
        assert!(
            !changed_second,
            "second write with identical set must not write (changed=false)"
        );

        let tx_after_second = max_tx(&conn, owner, prop);
        assert_eq!(
            tx_after_first, tx_after_second,
            "TX must not advance when the set is already current"
        );
    }

    /// When the result set changes (A,B → A,B,C), a new TX is written and `changed=true`.
    #[test]
    fn test_write_when_set_grows() {
        let mut conn = setup_db();
        let owner = "foundation:Owner2";
        let prop = "foundation:queryProp";

        let first = vec!["foundation:A".to_string(), "foundation:B".to_string()];
        let _ = update_query_property_triples(&mut conn, owner, prop, &first).unwrap();
        let tx_v1 = max_tx(&conn, owner, prop);

        let second = vec![
            "foundation:A".to_string(),
            "foundation:B".to_string(),
            "foundation:C".to_string(),
        ];
        let changed = update_query_property_triples(&mut conn, owner, prop, &second).unwrap();
        assert!(changed);
        assert!(
            max_tx(&conn, owner, prop) > tx_v1,
            "TX must advance when the result set grows"
        );
    }

    /// Clearing the set (new_results = []) must retract and report changed=true,
    /// without generating a new IRI triple.
    #[test]
    fn test_clear_retracts_and_reports_changed() {
        let mut conn = setup_db();
        let owner = "foundation:Owner3";
        let prop = "foundation:queryProp";

        let initial = vec!["foundation:A".to_string()];
        let _ = update_query_property_triples(&mut conn, owner, prop, &initial).unwrap();

        let changed = update_query_property_triples(&mut conn, owner, prop, &[]).unwrap();
        assert!(changed, "clearing must report changed=true");
        assert_eq!(
            count_triples(&conn, owner, prop),
            0,
            "all triples must be retracted after clearing"
        );
    }

    /// Calling update once with A then again with A must converge: second call
    /// is a no-op, ensuring the query→formula→query chain terminates in ≤ 2 cycles.
    #[test]
    fn test_convergence_idempotent_in_two_cycles() {
        let mut conn = setup_db();
        let owner = "foundation:Owner4";
        let prop = "foundation:queryPropCycle";
        let values = vec!["foundation:X".to_string()];

        let c1 = update_query_property_triples(&mut conn, owner, prop, &values).unwrap();
        assert!(c1);
        let c2 = update_query_property_triples(&mut conn, owner, prop, &values).unwrap();
        assert!(
            !c2,
            "second cycle with same result must not trigger further writes"
        );
    }

    /// `load_query_property_cache` retorna config + domains a partir de triples inseridas.
    #[test]
    fn test_load_query_property_cache_returns_config_and_domains() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        let config_json = r#"{"targetClass":"foundation:Task","filters":[]}"#;

        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);
        insert_triple_iri(&conn, prop, "rdfs:domain", "foundation:Project", 1);

        let cache = load_query_property_cache(&conn);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].property_iri, prop);
        assert_eq!(cache[0].config.target_class, "foundation:Task");
        assert_eq!(cache[0].domains, vec!["foundation:Project".to_string()]);
    }

    /// `collect_affected_jobs` cenário A: entity é do targetClass → owner recebe job.
    #[test]
    fn test_collect_affected_jobs_scenario_a_entity_is_target() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        let config_json = r#"{"targetClass":"foundation:Task","filters":[]}"#;
        let owner = "foundation:proj1";
        let task = "foundation:task1";

        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);
        insert_triple_iri(&conn, prop, "rdfs:domain", "foundation:Project", 1);
        insert_triple_iri(&conn, owner, "rdf:type", "foundation:Project", 1);
        insert_triple_iri(&conn, task, "rdf:type", "foundation:Task", 1);

        let cache = load_query_property_cache(&conn);
        let jobs = collect_affected_jobs(&conn, task, &cache);

        assert_eq!(jobs.len(), 1, "one job expected for owner");
        assert_eq!(jobs[0].0, owner);
        assert_eq!(jobs[0].1, prop);
    }

    #[test]
    fn retracted_target_schedules_owner_and_clears_materialized_result() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = crate::eavto::connection::initialize_db(
            &directory.path().join("query-worker-retracted-target.db"),
        ).unwrap();
        let property = "test:retractionQuery";
        let owner = "test:retractionOwner";
        let target = "test:retractionTarget";
        let target_triples = vec![
            Triple::new(target, "rdf:type", Object::Iri("test:Target".into())),
            Triple::new(target, "test:owner", Object::Iri(owner.into())),
        ];
        let mut initial = vec![
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:owner","operator":"eq","value":"{{self.iri}}"}]}"#.into(),
                datatype: Some("xsd:string".into()),
                language: None,
            }),
            Triple::new(property, "rdfs:domain", Object::Iri("test:Owner".into())),
            Triple::new(owner, "rdf:type", Object::Iri("test:Owner".into())),
        ];
        initial.extend(target_triples.clone());
        store::assert_triples(&mut conn, &initial, "query_worker_test").unwrap();
        let cache = load_query_property_cache(&conn);
        let jobs = collect_affected_jobs(&conn, target, &cache);
        assert_eq!(jobs.len(), 1, "initial target must schedule the owner");
        let results = query_property::evaluate_query(&conn, owner, &jobs[0].2).unwrap();
        assert_eq!(results, vec![target.to_string()]);
        update_query_property_triples(&mut conn, owner, property, &results).unwrap();

        store::retract_triples(&mut conn, &target_triples, "query_worker_test").unwrap();
        assert!(query_property::evaluate_query(&conn, owner, &jobs[0].2).unwrap().is_empty());
        let stale = crate::owl::query_by_entity_predicate(&conn, owner, property).unwrap().triples;
        assert_eq!(stale.len(), 1, "the materialized target remains after retraction");
        assert_eq!(stale[0].object.as_iri(), Some(target));
        let after_retraction = collect_affected_jobs(&conn, target, &cache);
        assert_eq!(after_retraction.len(), 1, "retracting the target must schedule its owner");
        for (affected_owner, affected_property, config) in after_retraction {
            let remaining = query_property::evaluate_query(&conn, &affected_owner, &config).unwrap();
            update_query_property_triples(&mut conn, &affected_owner, &affected_property, &remaining).unwrap();
        }
        assert!(crate::owl::query_by_entity_predicate(&conn, owner, property).unwrap().triples.is_empty());
    }

    #[test]
    fn direct_owner_filter_tracks_moves_sort_changes_and_safe_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn = crate::eavto::connection::initialize_db(
            &directory.path().join("query-owner-moves.db"),
        ).unwrap();
        let property = "test:directQuery";
        let target = "test:directTarget";
        let owners = ["test:ownerA", "test:ownerB", "test:ownerC"];
        let mut triples = vec![
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: r#"{"targetClass":"test:DirectTarget","filters":[{"propertyIri":"test:owner","operator":"eq","value":"{{self.iri}}"}],"orderBy":[{"propertyIri":"test:time","direction":"desc"}],"limit":1}"#.into(),
                datatype: Some("xsd:string".into()), language: None,
            }),
            Triple::new(property, "rdfs:domain", Object::Iri("test:DirectOwner".into())),
            Triple::new(target, "rdf:type", Object::Iri("test:DirectTarget".into())),
            Triple::new(target, "test:owner", Object::Iri(owners[0].into())),
        ];
        triples.extend(owners.iter().map(|owner| Triple::new(*owner, "rdf:type", Object::Iri("test:DirectOwner".into()))));
        store::assert_triples(&mut conn, &triples, "query_worker_test").unwrap();
        let cache = load_query_property_cache(&conn);
        let collect = |conn: &Connection, predicates: &[&str], facts: Option<Vec<(&str, &str)>>| {
            let predicates = predicates.iter().map(|v| v.to_string()).collect::<Vec<_>>();
            let facts = facts.map(|values| values.into_iter().map(|(p, v)| (p.to_string(), v.to_string())).collect::<Vec<_>>());
            let mut result = try_collect_affected_jobs_with_facts(conn, target, &cache, &predicates, facts.as_deref()).unwrap()
                .into_iter().filter(|(_, p, _)| p == property).map(|(owner, _, _)| owner).collect::<Vec<_>>();
            result.sort();
            result
        };
        assert_eq!(collect(&conn, &["rdf:type", "test:owner"], Some(vec![("rdf:type", "test:DirectTarget"), ("test:owner", owners[0])])), vec![owners[0]]);
        let config = &cache.iter().find(|entry| entry.property_iri == property).unwrap().config;
        let result = query_property::evaluate_query(&conn, owners[0], config).unwrap();
        update_query_property_triples(&mut conn, owners[0], property, &result).unwrap();
        assert_eq!(collect(&conn, &["test:time"], Some(vec![("test:time", "2026-01-01")])), vec![owners[0]]);

        // assert_triples can replace a value without reporting the old object.
        // The previously materialized backlink must still schedule owner A.
        store::assert_triples(&mut conn, &[Triple::new(target, "test:owner", Object::Iri(owners[1].into()))], "query_worker_test").unwrap();
        assert_eq!(collect(&conn, &["test:owner"], Some(vec![("test:owner", owners[1])])), vec![owners[0], owners[1]]);
        store::assert_triples(&mut conn, &[Triple::new(target, "test:owner", Object::Iri(owners[2].into()))], "query_worker_test").unwrap();
        assert_eq!(collect(&conn, &["test:owner"], Some(vec![("test:owner", owners[1]), ("test:owner", owners[2])])), owners);
        assert_eq!(collect(&conn, &["test:owner"], None), owners, "unknown facts must scan all owners");
        assert_eq!(collect(&conn, &["test:owner"], Some(vec![])), owners, "missing relation values must scan all owners");

        store::retract_triples(&mut conn, &[
            Triple::new(target, "rdf:type", Object::Iri("test:DirectTarget".into())),
            Triple::new(target, "test:owner", Object::Iri(owners[2].into())),
        ], "query_worker_test").unwrap();
        assert_eq!(collect(&conn, &["rdf:type", "test:owner"], Some(vec![("rdf:type", "test:DirectTarget"), ("test:owner", owners[2])])), vec![owners[0], owners[2]]);
    }

    #[test]
    fn coalesced_write_facts_preserve_all_values_and_unknown_falls_back() {
        let mut entry = (vec![], false, vec![], vec![], Some(vec![]));
        merge_into_batch_entry(&mut entry, vec!["test:owner".into()], false, None, vec![],
            Some(vec![("test:owner".into(), "test:A".into()), ("test:owner".into(), "test:B".into())]));
        merge_into_batch_entry(&mut entry, vec!["test:owner".into()], false, None, vec![],
            Some(vec![("test:owner".into(), "test:B".into()), ("test:owner".into(), "test:C".into())]));
        assert_eq!(entry.4.as_ref().unwrap().len(), 3);
        merge_into_batch_entry(&mut entry, vec!["test:time".into()], false, None, vec![], None);
        assert!(entry.4.is_none(), "an incomplete event must force the safe fallback");
    }

    #[test]
    fn creation_without_committed_marker_keeps_safe_fallback() {
        let (_, _, facts) = parse_payload(r#"{"entityId":"test:target","eventKey":"entity-created","writtenPredicates":["rdf:type"],"tx":1}"#).unwrap();
        assert!(facts.is_none());
        let (_, _, facts) = parse_payload(r#"{"entityId":"test:target","eventKey":"entity-created","queryCreationCommitted":true,"writtenPredicates":["rdf:type"],"tx":1}"#).unwrap();
        assert_eq!(facts, Some(vec![]));
        let (_, _, facts) = parse_payload(r#"{"entityId":"test:target","eventKey":"entity-updated","queryCreationCommitted":true,"writtenPredicates":["rdf:type"],"tx":1}"#).unwrap();
        assert!(facts.is_none());
    }

    #[test]
    fn write_facts_exclude_unrelated_literal_content() {
        let (sender, _receiver) = unbounded_channel();
        let worker = QueryWorker {
            sender, waiters: Mutex::new(HashMap::new()), next_barrier_id: AtomicU64::new(1),
            pending_commands: Arc::new(AtomicUsize::new(0)), active_entity: Arc::new(Mutex::new(None)),
            startup_error: Arc::new(Mutex::new(None)),
            direct_filter_predicates: Arc::new(RwLock::new(HashSet::from(["test:owner".into()]))),
            confirmations: Arc::new(Mutex::new(HashMap::new())),
            abort_handle: None,
        };
        let triples = vec![
            crate::eavto::WrittenTriple { subject: "test:message".into(), predicate: "test:owner".into(), object_iri: Some("test:ownerA".into()), object_value: None, tx: 1 },
            crate::eavto::WrittenTriple { subject: "test:message".into(), predicate: "test:content".into(), object_iri: None, object_value: Some("private message body".into()), tx: 1 },
        ];
        let facts = worker.capture_write_facts("test:message", &["test:owner".into(), "test:content".into()], &triples).unwrap();
        assert_eq!(facts, vec![("test:owner".into(), "test:ownerA".into())]);
        assert!(worker.capture_write_facts("test:message", &["test:owner".into()], &[]).is_none());
    }

    #[tokio::test]
    async fn notified_retraction_clears_query_result_without_manual_barrier() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("query-worker-retract-notify.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        let owner = "test:notifyOwner";
        let target = "test:notifyTarget";
        let property = "test:notifyQuery";
        let target_triples = vec![
            Triple::new(target, "rdf:type", Object::Iri("test:NotifyTarget".into())),
            Triple::new(target, "test:owner", Object::Iri(owner.into())),
        ];
        let mut initial = vec![
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: r#"{"targetClass":"test:NotifyTarget","filters":[{"propertyIri":"test:owner","operator":"eq","value":"{{self.iri}}"}]}"#.into(),
                datatype: Some("xsd:string".into()), language: None,
            }),
            Triple::new(property, "rdfs:domain", Object::Iri("test:NotifyOwner".into())),
            Triple::new(owner, "rdf:type", Object::Iri("test:NotifyOwner".into())),
        ];
        initial.extend(target_triples.clone());
        store::assert_triples(&mut conn, &initial, "query_worker_test").unwrap();
        let cache = load_query_property_cache(&conn);
        let config = &cache.iter().find(|entry| entry.property_iri == property).unwrap().config;
        let result = query_property::evaluate_query(&conn, owner, config).unwrap();
        update_query_property_triples(&mut conn, owner, property, &result).unwrap();
        assert_eq!(result, vec![target.to_string()]);

        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let executor = DbExecutor::new_with_notify(conn, path, Some(sender));
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        app.manage(QueryWorker::spawn(handle.clone(), executor.clone()));
        register_listener(handle.clone());
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if app.state::<QueryWorker>().direct_filter_predicates.read().unwrap().contains("test:owner") { break; }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }).await.expect("query cache ready");
        let forward_handle = handle.clone();
        let forward = tauri::async_runtime::spawn(async move {
            while let Some((subjects, _, written)) = receiver.recv().await {
                let tx = written.iter().map(|triple| triple.tx).max().unwrap_or(0);
                for (entity, predicates) in subjects {
                    let facts = forward_handle.state::<QueryWorker>().capture_write_facts(&entity, &predicates, &written);
                    crate::realtime::emit_internal_write_update_with_facts(&forward_handle, &entity, &predicates, tx, facts.as_deref());
                }
            }
        });
        executor.write(move |conn| store::retract_triples(conn, &target_triples, "query_worker_test")
            .map(|tx| tx.to_string()).map_err(|error| error.to_string())).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let empty = executor.read(|conn| Ok(crate::owl::query_by_entity_predicate(conn, owner, property)
                    .map_err(|error| error.to_string())?.triples.is_empty())).await.unwrap();
                if empty { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("retraction notification must clear materialized result");
        forward.abort();
    }

    #[tokio::test]
    async fn committed_assert_individual_creation_schedules_only_related_owner() {
        use crate::ai::functions::{execute_tool, ToolCall};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("query-worker-assert-individual.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        let owner_a = "test:createOwnerA";
        let owner_b = "test:createOwnerB";
        let property = "test:createQuery";
        let initial = vec![
            Triple::new("test:CreateTarget", "rdf:type", Object::Iri("owl:Class".into())),
            Triple::new("test:CreateOwner", "rdf:type", Object::Iri("owl:Class".into())),
            Triple::new("test:createRelation", "rdf:type", Object::Iri("owl:ObjectProperty".into())),
            Triple::new("test:createRelation", "rdfs:domain", Object::Iri("test:CreateTarget".into())),
            Triple::new("test:createRelation", "rdfs:range", Object::Iri("test:CreateOwner".into())),
            Triple::new(owner_a, "rdf:type", Object::Iri("test:CreateOwner".into())),
            Triple::new(owner_b, "rdf:type", Object::Iri("test:CreateOwner".into())),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: r#"{"targetClass":"test:CreateTarget","filters":[{"propertyIri":"test:createRelation","operator":"eq","value":"{{self.iri}}"}]}"#.into(),
                datatype: Some("xsd:string".into()), language: None,
            }),
            Triple::new(property, "rdfs:domain", Object::Iri("test:CreateOwner".into())),
        ];
        store::assert_triples(&mut conn, &initial, "query_worker_test").unwrap();
        let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel();
        let executor = DbExecutor::new_with_notify(conn, path, Some(notify_tx));
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        app.manage(crate::realtime::SubscriptionRegistry::default());
        app.manage(executor.clone());
        app.manage(QueryWorker::spawn(handle.clone(), executor.clone()));
        register_listener(handle.clone());
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if app.state::<QueryWorker>().direct_filter_predicates.read().unwrap().contains("test:createRelation") { break; }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }).await.expect("query cache ready");
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let _listener = app.listen("entity-changed-internal", move |event| {
            let _ = event_tx.send(event.payload().to_string());
        });
        let call = ToolCall { name: "assert_individual".into(), arguments: serde_json::json!({
            "operations":[{"class_iri":"test:CreateTarget", "label":"fixture", "icon":"https://example.com/icon.svg",
                "properties":[{"property_iri":"test:createRelation", "values":[owner_a]}]}]
        })};
        let iri = executor.write(move |conn| {
            let result = execute_tool(conn, &call, None, None);
            if !result.success { return Err(result.error.unwrap_or_default()); }
            result.result.and_then(|value| value["results"][0]["iri"].as_str().map(str::to_string))
                .ok_or_else(|| "assert_individual did not return an IRI".to_string())
        }).await.expect("create individual");
        let first_iri = iri.clone();
        let first_tx = executor.read(move |conn| crate::owl::entity_last_tx(conn, &first_iri)
            .map_err(|error| error.to_string())?.ok_or_else(|| "created IRI has no tx".to_string())).await.unwrap();
        crate::realtime::emit_queued_from_committed_write(&handle, "entity-created", serde_json::json!({"entityId": iri, "tx": first_tx}));
        let payload = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let payload = event_rx.recv().await.expect("creation event");
                let event: serde_json::Value = serde_json::from_str(&payload).unwrap();
                if event["entityId"] == iri && event["eventKey"] == "entity-created" { break payload; }
            }
        }).await.expect("creation event arrived");
        let (entity, predicates, facts) = parse_payload(&payload).unwrap();
        let owners = executor.read(move |conn| {
            let cache = load_query_property_cache(conn);
            let mut owners = try_collect_affected_jobs_with_facts(conn, &entity, &cache, &predicates, facts.as_deref())?
                .into_iter().filter(|(_, p, _)| p == property).map(|(owner, _, _)| owner).collect::<Vec<_>>();
            owners.sort();
            Ok(owners)
        }).await.unwrap();
        assert_eq!(owners, vec![owner_a], "committed creation must not schedule unrelated owners");
        let (subjects, _, written) = tokio::time::timeout(std::time::Duration::from_secs(10), notify_rx.recv())
            .await.expect("write notification arrived").expect("notification channel");
        assert!(subjects.contains_key(&iri));
        assert!(written.iter().any(|triple| triple.subject == iri && triple.predicate == "test:createRelation"));

        // Create another target without a relation. Its committed creation must
        // schedule no owner; a later relation write must schedule its owner.
        let second_call = ToolCall { name: "assert_individual".into(), arguments: serde_json::json!({
            "operations":[{"class_iri":"test:CreateTarget", "label":"two-step", "icon":"https://example.com/icon.svg"}]
        })};
        let second = executor.write(move |conn| {
            let result = execute_tool(conn, &second_call, None, None);
            if !result.success { return Err(result.error.unwrap_or_default()); }
            result.result.and_then(|value| value["results"][0]["iri"].as_str().map(str::to_string))
                .ok_or_else(|| "assert_individual did not return an IRI".to_string())
        }).await.unwrap();
        let second_iri = second.clone();
        let second_tx = executor.read(move |conn| crate::owl::entity_last_tx(conn, &second_iri)
            .map_err(|error| error.to_string())?.ok_or_else(|| "created IRI has no tx".to_string())).await.unwrap();
        crate::realtime::emit_queued_from_committed_write(&handle, "entity-created", serde_json::json!({"entityId": second, "tx": second_tx}));
        let second_payload = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let payload = event_rx.recv().await.expect("creation event");
                let event: serde_json::Value = serde_json::from_str(&payload).unwrap();
                if event["entityId"] == second && event["eventKey"] == "entity-created" { break payload; }
            }
        }).await.unwrap();
        let (entity, predicates, facts) = parse_payload(&second_payload).unwrap();
        let owners = executor.read(move |conn| {
            let cache = load_query_property_cache(conn);
            Ok(try_collect_affected_jobs_with_facts(conn, &entity, &cache, &predicates, facts.as_deref())?
                .into_iter().filter(|(_, p, _)| p == property).map(|(owner, _, _)| owner).collect::<Vec<_>>())
        }).await.unwrap();
        assert!(owners.is_empty(), "creation without a relation must not schedule unrelated owners");

        for (operation, value, expected) in [
            ("add_property_values", owner_a, vec![owner_a]),
            ("replace_property_values", owner_b, vec![owner_a, owner_b]),
        ] {
            let call = ToolCall { name: operation.into(), arguments: serde_json::json!({"operations":[{
                "iri": second, "property_iri":"test:createRelation", "values":[value]
            }]})};
            executor.write(move |conn| {
                let result = execute_tool(conn, &call, None, None);
                if result.success { Ok(String::new()) } else { Err(result.error.unwrap_or_default()) }
            }).await.unwrap();
            let (predicates, written) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let (subjects, _, written) = notify_rx.recv().await.expect("write notification");
                    if let Some(predicates) = subjects.get(&second) {
                        if predicates.iter().any(|value| value == "test:createRelation") {
                            break (predicates.clone(), written);
                        }
                    }
                }
            }).await.unwrap();
            let facts = app.state::<QueryWorker>().capture_write_facts(&second, &predicates, &written);
            let entity = second.clone();
            let owners = executor.read(move |conn| {
                let cache = load_query_property_cache(conn);
                let mut owners = try_collect_affected_jobs_with_facts(conn, &entity, &cache, &predicates, facts.as_deref())?
                    .into_iter().filter(|(_, p, _)| p == property).map(|(owner, _, _)| owner).collect::<Vec<_>>();
                owners.sort();
                Ok(owners)
            }).await.unwrap();
            assert_eq!(owners, expected, "{operation} must schedule its affected owner(s)");
        }
    }

    /// `collect_affected_jobs` cenário B: entity é o owner → recebe job para si.
    #[test]
    fn test_collect_affected_jobs_scenario_b_entity_is_owner() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        let config_json = r#"{"targetClass":"foundation:Task","filters":[]}"#;
        let owner = "foundation:proj1";

        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);
        insert_triple_iri(&conn, prop, "rdfs:domain", "foundation:Project", 1);
        insert_triple_iri(&conn, owner, "rdf:type", "foundation:Project", 1);

        let cache = load_query_property_cache(&conn);

        // No task instances → scenario A produces nothing.
        // Owner itself triggers scenario B.
        let jobs = collect_affected_jobs(&conn, owner, &cache);
        assert!(jobs.iter().any(|(o, p, _)| o == owner && p == prop));
    }

    #[test]
    fn query_definition_change_only_schedules_its_existing_owners() {
        let conn = setup_db();
        let property = "foundation:myQueryProp";
        let owner = "foundation:proj1";
        let config = r#"{"targetClass":"foundation:Task","filters":[]}"#;

        for iri in [property, "foundation:otherQueryProp"] {
            insert_triple_literal(&conn, iri, "foundation:queryConfig", config, 1);
            insert_triple_iri(&conn, iri, "rdfs:domain", "foundation:Project", 1);
        }
        insert_triple_iri(&conn, owner, "rdf:type", "foundation:Project", 1);

        let cache = load_query_property_cache(&conn);
        let jobs = collect_affected_jobs(&conn, property, &cache);

        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].0, owner);
        assert_eq!(jobs[0].1, property);
    }

    /// Invalidação: entity cujo IRI está no cache como property_iri → needs_reload=true.
    #[test]
    fn test_needs_reload_when_entity_is_cached_property() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        let config_json = r#"{"targetClass":"foundation:Task","filters":[]}"#;
        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);

        let cache = Arc::new(load_query_property_cache(&conn));

        let needs_reload =
            cache.iter().any(|e| e.property_iri == prop) || has_query_config(&conn, prop);

        assert!(
            needs_reload,
            "property IRI presente no cache deve forçar reload"
        );
    }

    /// Invalidação: entity alheia ao cache sem queryConfig → sem reload.
    #[test]
    fn test_no_reload_for_unrelated_entity() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        let config_json = r#"{"targetClass":"foundation:Task","filters":[]}"#;
        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);

        let cache = Arc::new(load_query_property_cache(&conn));
        let unrelated = "foundation:someOtherEntity";

        let needs_reload =
            cache.iter().any(|e| e.property_iri == unrelated) || has_query_config(&conn, unrelated);

        assert!(!needs_reload, "entity alheia não deve forçar reload");
    }

    /// Invalidação: entity com triple queryConfig → needs_reload=true mesmo ausente do cache anterior.
    #[test]
    fn test_needs_reload_when_entity_has_query_config_triple() {
        let conn = setup_db();
        let prop = "foundation:existingProp";
        let new_prop = "foundation:newQueryProp";
        let config_json = r#"{"targetClass":"foundation:Task","filters":[]}"#;

        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);
        let cache = Arc::new(load_query_property_cache(&conn));

        insert_triple_literal(&conn, new_prop, "foundation:queryConfig", config_json, 2);

        let needs_reload =
            cache.iter().any(|e| e.property_iri == new_prop) || has_query_config(&conn, new_prop);

        assert!(needs_reload, "nova queryConfig triple deve forçar reload");
    }

    // ── Novos testes para o guard pré-read ──────────────────────────────────────

    /// (a) Guard descarta quando writtenPredicates não intersecta relevant_predicates.
    #[test]
    fn test_guard_discards_irrelevant_predicates() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        // Config com filtro em foundation:dueDate
        let config_json = r#"{"targetClass":"foundation:Task","filters":[{"propertyIri":"foundation:dueDate","operator":"exists"}]}"#;
        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);

        let entries = load_query_property_cache(&conn);
        let relevant = build_relevant_predicates(&entries);

        let written: Vec<String> = vec!["foundation:someUnrelatedProp".to_string()];
        let force_reload = false;

        let should_skip =
            !written.is_empty() && !force_reload && !written.iter().any(|p| relevant.contains(p));

        assert!(
            should_skip,
            "escrita em predicate irrelevante deve ser descartada sem read"
        );
    }

    /// (b) Guard NÃO descarta para `rdf:type` — necessário para cenário A (tipar entidade-alvo).
    #[test]
    fn test_guard_passes_rdf_type() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        let config_json = r#"{"targetClass":"foundation:Task","filters":[]}"#;
        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);

        let entries = load_query_property_cache(&conn);
        let relevant = build_relevant_predicates(&entries);

        let written: Vec<String> = vec!["rdf:type".to_string()];
        let force_reload = false;

        let should_skip =
            !written.is_empty() && !force_reload && !written.iter().any(|p| relevant.contains(p));

        assert!(!should_skip, "rdf:type deve sempre passar pelo guard");
        assert!(
            relevant.contains("rdf:type"),
            "rdf:type deve estar no allowlist"
        );
    }

    /// (c) Guard NÃO descarta e sinaliza reload para `foundation:queryConfig`.
    #[test]
    fn test_guard_passes_and_forces_reload_for_query_config() {
        let conn = setup_db();
        let entries = load_query_property_cache(&conn); // cache vazio
        let relevant = build_relevant_predicates(&entries);

        let written: Vec<String> = vec!["foundation:queryConfig".to_string()];
        // O listener seta force_reload=true quando detecta foundation:queryConfig
        let force_reload = written
            .iter()
            .any(|p| p == "foundation:queryConfig" || p == "rdfs:domain");

        let should_skip =
            !written.is_empty() && !force_reload && !written.iter().any(|p| relevant.contains(p));

        assert!(
            !should_skip,
            "foundation:queryConfig não deve ser descartado"
        );
        assert!(
            force_reload,
            "foundation:queryConfig deve ativar force_reload"
        );
        assert!(
            relevant.contains("foundation:queryConfig"),
            "foundation:queryConfig deve estar no allowlist fixo"
        );
    }

    #[test]
    fn query_guards_follow_space_padded_owner_inputs() {
        let config = query_property::parse_query_config(r#"{
            "targetClass":"test:Row",
            "filters":[
                {"propertyIri":"test:belongs","operator":"eq","value":" {{self.test:scope}} "},
                {"propertyIri":"test:time","operator":"between",
                 "valueFrom":" {{self.test:start}}", "valueTo":"{{self.test:end}} "}
            ]
        }"#).unwrap();
        let mut inputs = HashSet::new();
        add_query_inputs(&mut inputs, &config);
        for field in ["test:scope", "test:start", "test:end"] {
            assert!(inputs.contains(field));
        }
    }

    /// (d) Derivação do HashSet: filters + order_by + predicados fixos todos presentes.
    #[test]
    fn test_build_relevant_predicates_includes_all_sources() {
        let conn = setup_db();
        let prop = "foundation:myQueryProp";
        let config_json = r#"{
            "targetClass": "foundation:Task",
            "filters": [
                {"propertyIri": "foundation:assignee", "operator": "eq",
                 "value": "{{self.foundation:holder}}"},
                {"propertyIri": "foundation:dueDate", "operator": "between",
                 "valueFrom": "{{self.foundation:startDate}}", "valueTo": "{{self.foundation:endDate}}"},
                {"propertyIri": "foundation:parent", "operator": "eq", "value": "{{self.iri}}"}
            ],
            "orderBy": [{"propertyIri": "foundation:priority", "direction": "asc"}]
        }"#;
        insert_triple_literal(&conn, prop, "foundation:queryConfig", config_json, 1);

        let entries = load_query_property_cache(&conn);
        let relevant = build_relevant_predicates(&entries);
        assert!(relevant.contains("foundation:parent"));
        assert!(!relevant.contains("iri"));

        // Predicados fixos
        assert!(
            relevant.contains("rdf:type"),
            "rdf:type deve estar presente"
        );
        assert!(
            relevant.contains("foundation:queryConfig"),
            "foundation:queryConfig deve estar presente"
        );
        assert!(
            relevant.contains("rdfs:domain"),
            "rdfs:domain deve estar presente"
        );
        // Predicados do config
        assert!(
            relevant.contains("foundation:dueDate"),
            "filter propertyIri deve estar presente"
        );
        assert!(
            relevant.contains("foundation:priority"),
            "orderBy propertyIri deve estar presente"
        );
        for property in [
            "foundation:holder",
            "foundation:startDate",
            "foundation:endDate",
        ] {
            assert!(
                relevant.contains(property),
                "missing owner dependency {property}"
            );
        }
    }
}
// Isolated QA only. Call the real query worker on the fixture without any external event.
#[cfg(test)]
pub(super) async fn evaluate_test_owner<R: Runtime>(
    app: &AppHandle<R>,
    db: &DbExecutor,
    owner: &str,
) -> Result<(), String> {
    let (mut cache, mut predicates) = db.read(|c| load_cache_and_predicates(c)).await?;
    process_entity_update(
        app,
        db,
        owner,
        &mut cache,
        &mut predicates,
        false,
        &[],
        &["rdf:type".to_string()],
        None,
    )
    .await
}

#[cfg(test)]
pub(crate) fn qa_count_evaluations(owner:&str, reset:bool) ->usize {
    let mut data=CONFIRMATION_EVALUATIONS.lock().unwrap();
    if reset {data.insert(owner.to_string(), 0);}
    *data.get(owner).unwrap()
}

#[cfg(test)]
pub(crate) async fn qa_confirm_source_only(db:&DbExecutor,owner:&str,field:&str) {
    refresh_query_result(db,owner,field).await.unwrap();
}
