use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use tauri::{AppHandle, Emitter, Manager, Runtime, State};

/// A creation-query declares interest in new instances of a class that have a specific
/// property pointing at a specific value (e.g. AIConversationMessage.partOfConversation=convIri).
/// The backend matches new triples against registered queries in memory — no DB query per emit.
#[derive(Clone, Debug)]
pub struct CreationQuery {
    /// IRI of the class the new subject must belong to (matched against rdf:type triples).
    pub class_iri: String,
    /// Predicate the new triple must carry.
    pub predicate: String,
    /// Object IRI or literal value the predicate must equal.
    pub object_value: String,
}

/// A single event stored in the in-memory ring for cursor-based replay.
#[derive(Clone, Debug)]
pub struct ReplayEvent {
    pub tx: i64,
    pub event_name: String,
    pub entity_id: String,
    /// Predicates changed — only meaningful for entity-updated events.
    pub changed_predicates: Vec<String>,
    /// Class, predicate and object value carried by `entity-joined-set` events —
    /// must reach the frontend on replay so consumers can match their creation-query.
    /// `None` for the other event types.
    pub class_iri: Option<String>,
    pub predicate: Option<String>,
    pub object_value: Option<String>,
}

/// Maximum number of events kept in the replay ring.
const RING_CAPACITY: usize = 1024;

/// App-level pub/sub registry for entity events.
///
/// The frontend declares which entity IRIs it currently shows (exact match) plus
/// optional IRI substring patterns for collection views (e.g. a Notification Center
/// watching every `foundation:AINotification_*`). The backend emits `entity-updated`,
/// `entity-referenced` and `entity-deleted` ONLY for entities matching the current set.
///
/// The set is replaced wholesale on every change, so a webview reload self-heals:
/// the old subscriptions are dropped the moment the freshly mounted UI re-declares
/// what it shows. No reference counting on the backend — the frontend owns the truth.
///
/// Extended with:
/// - creation-queries (Classe+Prop=Valor) matched in memory from the write payload
/// - a ring of recent events keyed by tx for lossless replay during subscription gaps
#[derive(Default)]
pub struct SubscriptionRegistry {
    inner: Mutex<Subscriptions>,
}

#[derive(Default)]
struct Subscriptions {
    iris: HashSet<String>,
    patterns: Vec<String>,
    creation_queries: Vec<CreationQuery>,
    predicates: HashMap<String, PredicateSubscriber>,
    predicate_revision: u64,
    predicate_tombstones: VecDeque<String>,
    predicate_capacity_exhausted: bool,
    predicate_broad_mode: bool,
    ring: VecDeque<ReplayEvent>,
    pending_ui_updates: HashMap<String, ReplayEvent>,
    ui_update_batch_scheduled: bool,
    internal_creation_signals: HashSet<(String, i64)>,
    internal_creation_order: VecDeque<(String, i64)>,
}

struct PredicateSubscriber {
    webview: String,
    window: String,
    sequence: u64,
    predicates: HashSet<String>,
}

impl SubscriptionRegistry {
    fn queue_ui_update(&self, event: ReplayEvent) -> bool {
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        guard
            .pending_ui_updates
            .entry(event.entity_id.clone())
            .and_modify(|pending| {
                pending.tx = pending.tx.max(event.tx);
                for predicate in &event.changed_predicates {
                    if !pending.changed_predicates.contains(predicate) {
                        pending.changed_predicates.push(predicate.clone());
                    }
                }
            })
            .or_insert(event);
        if guard.ui_update_batch_scheduled {
            false
        } else {
            guard.ui_update_batch_scheduled = true;
            true
        }
    }

    fn take_ui_updates(&self) -> Vec<ReplayEvent> {
        self.inner
            .lock()
            .map(|mut guard| {
                guard.ui_update_batch_scheduled = false;
                let mut updates = std::mem::take(&mut guard.pending_ui_updates)
                    .into_values()
                    .collect::<Vec<_>>();
                updates.sort_by(|a, b| a.entity_id.cmp(&b.entity_id));
                updates
            })
            .unwrap_or_default()
    }

    fn open_predicates(&self, webview: &str, window: &str) -> Result<Option<String>, String> {
        if webview.trim().is_empty() || window.trim().is_empty() {
            return Err("Invalid predicate subscriber".into());
        }
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "Predicate registry unavailable".to_string())?;
        if guard.predicate_broad_mode {
            return Ok(None);
        }
        if guard.predicates.len() >= 64 {
            guard.predicate_capacity_exhausted = true;
            guard.predicate_broad_mode = true;
            return Ok(None);
        }
        let token = loop {
            let token = uuid::Uuid::new_v4().to_string();
            if !guard.predicates.contains_key(&token)
                && !guard.predicate_tombstones.contains(&token)
            {
                break token;
            }
        };
        guard.predicates.insert(
            token.clone(),
            PredicateSubscriber {
                webview: webview.to_owned(),
                window: window.to_owned(),
                sequence: 0,
                predicates: HashSet::new(),
            },
        );
        guard.predicate_revision = guard.predicate_revision.wrapping_add(1);
        Ok(Some(token))
    }

    fn update_predicates(
        &self,
        webview: &str,
        token: &str,
        sequence: u64,
        predicates: Vec<String>,
    ) -> Result<(), String> {
        if webview.trim().is_empty()
            || predicates.len() > 50
            || predicates.iter().any(|value| value.trim().is_empty())
        {
            return Err("Invalid predicate subscriptions".into());
        }
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "Predicate registry unavailable".to_string())?;
        let subscriber = guard
            .predicates
            .get_mut(token)
            .ok_or("Predicate subscriber not registered")?;
        if subscriber.webview != webview || sequence <= subscriber.sequence {
            return Err("Stale predicate subscription".into());
        }
        subscriber.sequence = sequence;
        subscriber.predicates = predicates.into_iter().collect();
        guard.predicate_revision = guard.predicate_revision.wrapping_add(1);
        Ok(())
    }

    fn close_predicates(&self, webview: &str, token: &str, sequence: u64) -> Result<bool, String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "Predicate registry unavailable".to_string())?;
        let subscriber = guard
            .predicates
            .get_mut(token)
            .ok_or("Predicate subscriber not registered")?;
        if subscriber.webview != webview || sequence <= subscriber.sequence {
            return Err("Stale predicate subscription".into());
        }
        guard.predicates.remove(token);
        guard.predicate_tombstones.push_back(token.to_owned());
        while guard.predicate_tombstones.len() > 64 {
            guard.predicate_tombstones.pop_front();
        }
        let wake =
            std::mem::take(&mut guard.predicate_capacity_exhausted) && !guard.predicate_broad_mode;
        guard.predicate_revision = guard.predicate_revision.wrapping_add(1);
        Ok(wake)
    }

    #[cfg(test)]
    fn replace_predicates(
        &self,
        webview: &str,
        window: &str,
        predicates: Vec<String>,
    ) -> Result<(), String> {
        let token = self.open_predicates(webview, window)?.ok_or("broad mode")?;
        self.update_predicates(webview, &token, 1, predicates)
    }

    fn matching_predicates(&self, predicates: &[String]) -> Result<(Vec<String>, bool), String> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| "Predicate registry unavailable".to_string())?;
        if guard.predicate_broad_mode {
            return Ok((Vec::new(), true));
        }
        let union: HashSet<&String> = guard
            .predicates
            .values()
            .flat_map(|subscriber| &subscriber.predicates)
            .collect();
        Ok((
            predicates
                .iter()
                .filter(|p| union.contains(*p))
                .cloned()
                .collect(),
            union.len() > 50,
        ))
    }

    fn reconcile_predicate_webviews<R: Runtime>(&self, webview: &tauri::Webview<R>) -> bool {
        let Ok(revision) = self.inner.lock().map(|guard| guard.predicate_revision) else {
            return false;
        };
        let window = webview.window();
        let live: HashSet<String> = window
            .webviews()
            .into_iter()
            .map(|view| view.label().to_owned())
            .collect();
        if let Ok(mut guard) = self.inner.lock() {
            if guard.predicate_revision == revision {
                let before = guard.predicates.len();
                guard.predicates.retain(|_, subscriber| {
                    subscriber.window != window.label() || live.contains(&subscriber.webview)
                });
                guard.predicate_revision = guard.predicate_revision.wrapping_add(1);
                if guard.predicates.len() < before
                    && guard.predicate_capacity_exhausted
                    && !guard.predicate_broad_mode
                {
                    guard.predicate_capacity_exhausted = false;
                    return true;
                }
            }
        }
        false
    }
    /// Records a non-gated creation signal so the corresponding write notification
    /// does not also emit an update signal for the same entity revision.
    pub fn mark_internal_creation(&self, entity_id: &str, tx: i64) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (entity_id.to_owned(), tx);
        if !guard.internal_creation_signals.insert(key.clone()) {
            return false;
        }
        guard.internal_creation_order.push_back(key);
        while guard.internal_creation_order.len() > RING_CAPACITY {
            if let Some(expired) = guard.internal_creation_order.pop_front() {
                guard.internal_creation_signals.remove(&expired);
            }
        }
        true
    }

    /// Consumes a creation marker when its write notification is dispatched.
    pub fn take_internal_creation(&self, entity_id: &str, tx: i64) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (entity_id.to_owned(), tx);
        let removed = guard.internal_creation_signals.remove(&key);
        if removed {
            guard
                .internal_creation_order
                .retain(|pending| pending != &key);
        }
        removed
    }

    pub fn replace(
        &self,
        iris: Vec<String>,
        patterns: Vec<String>,
        creation_queries: Vec<CreationQuery>,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.iris = iris.into_iter().collect();
            guard.patterns = patterns;
            guard.creation_queries = creation_queries;
        }
    }

    pub fn is_subscribed(&self, entity_id: &str) -> bool {
        match self.inner.lock() {
            Ok(guard) => {
                guard.iris.contains(entity_id)
                    || guard
                        .patterns
                        .iter()
                        .any(|p| entity_id.contains(p.as_str()))
            }
            Err(_) => false,
        }
    }

    /// Returns all creation-queries currently registered.
    pub fn creation_queries(&self) -> Vec<CreationQuery> {
        self.inner
            .lock()
            .map(|g| g.creation_queries.clone())
            .unwrap_or_default()
    }

    /// Push an event into the replay ring, dropping the oldest entry when full.
    pub fn push_ring(&self, event: ReplayEvent) {
        if let Ok(mut guard) = self.inner.lock() {
            if guard.ring.len() >= RING_CAPACITY {
                guard.ring.pop_front();
            }
            guard.ring.push_back(event);
        }
    }

    /// Returns events with tx >= since_tx in ascending tx order (ring path).
    /// The inclusive lower-bound covers the edge case where the frontend snapshot
    /// captured exactly the TX of a message that was not yet delivered — using `>`
    /// would permanently drop that event from replay.
    /// Callers fall back to the triples table when the ring does not cover the cursor.
    pub fn replay_since(&self, since_tx: i64) -> Vec<ReplayEvent> {
        self.inner
            .lock()
            .map(|guard| {
                guard
                    .ring
                    .iter()
                    .filter(|e| e.tx >= since_tx)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns the minimum tx stored in the ring, or i64::MAX when empty.
    /// Used by callers to decide whether the ring covers the requested since_tx.
    pub fn ring_min_tx(&self) -> i64 {
        self.inner
            .lock()
            .map(|guard| guard.ring.front().map(|e| e.tx).unwrap_or(i64::MAX))
            .unwrap_or(i64::MAX)
    }
}

/// True when the entity is currently shown by the frontend. When no registry is
/// managed (CI / in-memory mode) there is no UI to filter for, so emit unconditionally.
fn subscribed<R: Runtime>(app: &AppHandle<R>, entity_id: &str) -> bool {
    app.try_state::<SubscriptionRegistry>()
        .map(|r| r.is_subscribed(entity_id))
        .unwrap_or(true)
}

pub fn emit_entity_updated<R: Runtime>(app: &AppHandle<R>, entity_id: &str) {
    if subscribed(app, entity_id) {
        let payload = serde_json::json!({ "entityId": entity_id });
        if let Some(registry) = app.try_state::<SubscriptionRegistry>() {
            let event = ReplayEvent {
                tx: 0,
                event_name: "entity-updated".into(),
                entity_id: entity_id.to_owned(),
                changed_predicates: vec![],
                class_iri: None,
                predicate: None,
                object_value: None,
            };
            registry.push_ring(event.clone());
            schedule_ui_update_batch(app, &registry, event);
        }
        // Keep this event for Rust listeners. The frontend consumes the batch event.
        app.emit("entity-updated", payload).ok();
    }
}

pub fn emit_entity_updated_with<R: Runtime>(app: &AppHandle<R>, entity_id: &str, changed_predicates: &[String]) {
    emit_entity_updated_with_tx(app, entity_id, changed_predicates, 0);
}

pub fn emit_entity_updated_with_tx<R: Runtime>(
    app: &AppHandle<R>,
    entity_id: &str,
    changed_predicates: &[String],
    tx: i64,
) {
    if subscribed(app, entity_id) {
        let payload = serde_json::json!({
            "entityId": entity_id,
            "changedPredicates": changed_predicates,
            "tx": tx,
        });
        if let Some(registry) = app.try_state::<SubscriptionRegistry>() {
            let event = ReplayEvent {
                tx,
                event_name: "entity-updated".into(),
                entity_id: entity_id.to_owned(),
                changed_predicates: changed_predicates.to_vec(),
                class_iri: None,
                predicate: None,
                object_value: None,
            };
            registry.push_ring(event.clone());
            schedule_ui_update_batch(app, &registry, event);
        }
        // Keep this event for Rust listeners. The frontend consumes the batch event.
        app.emit("entity-updated", payload).ok();
    }
}

const UI_UPDATE_BATCH_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

fn schedule_ui_update_batch<R: Runtime>(
    app: &AppHandle<R>,
    registry: &SubscriptionRegistry,
    event: ReplayEvent,
) {
    if !registry.queue_ui_update(event) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(UI_UPDATE_BATCH_WINDOW).await;
        let Some(registry) = app.try_state::<SubscriptionRegistry>() else {
            return;
        };
        let events = registry.take_ui_updates();
        if events.is_empty() {
            return;
        }
        let events = events
            .into_iter()
            .filter(|event| subscribed(&app, &event.entity_id))
            .map(|event| {
                serde_json::json!({
                    "entityId": event.entity_id,
                    "changedPredicates": event.changed_predicates,
                    "tx": event.tx,
                })
            })
            .collect::<Vec<_>>();
        if !events.is_empty() {
            let _ = app.emit("entity-updated-batch", serde_json::json!({ "events": events }));
        }
    });
}

const PREDICATE_INVALIDATION_CAPACITY: usize = 256;
const PREDICATE_INVALIDATION_WINDOW: std::time::Duration = std::time::Duration::from_millis(50);
const PREDICATE_EMIT_RETRIES: usize = 3;

#[derive(Default)]
struct PredicateWorkerRegistry {
    queue: std::sync::Mutex<
        Option<(
            tokio::sync::mpsc::Sender<(Vec<String>, i64)>,
            std::sync::Arc<std::sync::atomic::AtomicBool>,
        )>,
    >,
}

#[derive(Clone)]
pub struct PredicateInvalidationSender<R: Runtime> {
    sender: tokio::sync::mpsc::Sender<(Vec<String>, i64)>,
    overflow: std::sync::Arc<std::sync::atomic::AtomicBool>,
    app: AppHandle<R>,
}

impl<R: Runtime> PredicateInvalidationSender<R> {
    pub fn enqueue(&self, changed_predicates: &[String], tx: i64) {
        let predicates = match self
            .app
            .try_state::<SubscriptionRegistry>()
            .map(|registry| registry.matching_predicates(changed_predicates))
        {
            Some(Ok((predicates, broad))) if predicates.is_empty() && !broad => return,
            Some(Ok((predicates, broad))) => {
                if broad {
                    self.overflow
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                predicates
            }
            _ => {
                self.overflow
                    .store(true, std::sync::atomic::Ordering::Release);
                Vec::new()
            }
        };
        if let Err(error) = self.sender.try_send((predicates, tx)) {
            self.overflow
                .store(true, std::sync::atomic::Ordering::Release);
            if matches!(error, tokio::sync::mpsc::error::TrySendError::Closed(_)) {
                let restarted = start_predicate_invalidation_worker(self.app.clone());
                restarted
                    .overflow
                    .store(true, std::sync::atomic::Ordering::Release);
                if restarted.sender.try_send((Vec::new(), tx)).is_err() {
                    let _ = self.app.emit(
                        "predicate-invalidation",
                        serde_json::json!({ "predicates": [], "overflow": true }),
                    );
                }
            }
        }
    }
}

pub fn start_predicate_invalidation_worker<R: Runtime>(
    app: AppHandle<R>,
) -> PredicateInvalidationSender<R> {
    start_predicate_invalidation_worker_with_emit(
        app.clone(),
        std::sync::Arc::new(move |value| {
            app.emit("predicate-invalidation", value)
                .map_err(|error| error.to_string())
        }),
    )
}

fn retry_pending_predicate_invalidation<R: Runtime>(app: &AppHandle<R>) {
    let pending = app
        .try_state::<PredicateWorkerRegistry>()
        .and_then(|registry| {
            registry.queue.lock().ok().and_then(|guard| {
                guard
                    .as_ref()
                    .map(|(sender, overflow)| (sender.clone(), overflow.clone()))
            })
        });
    if let Some((sender, overflow)) = pending {
        if overflow.load(std::sync::atomic::Ordering::Acquire) {
            if sender.is_closed() {
                let restarted = start_predicate_invalidation_worker(app.clone());
                restarted
                    .overflow
                    .store(true, std::sync::atomic::Ordering::Release);
                let _ = restarted.sender.try_send((Vec::new(), 0));
            } else {
                let _ = sender.try_send((Vec::new(), 0));
            }
        }
    }
}

fn start_predicate_invalidation_worker_with_emit<R: Runtime>(
    app: AppHandle<R>,
    emit: std::sync::Arc<dyn Fn(serde_json::Value) -> Result<(), String> + Send + Sync>,
) -> PredicateInvalidationSender<R> {
    app.manage(PredicateWorkerRegistry::default());
    let registry = app.state::<PredicateWorkerRegistry>();
    let mut guard = registry
        .queue
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some((sender, overflow)) = guard.as_ref().filter(|(sender, _)| !sender.is_closed()) {
        return PredicateInvalidationSender {
            sender: sender.clone(),
            overflow: overflow.clone(),
            app: app.clone(),
        };
    }
    let (sender, mut receiver) =
        tokio::sync::mpsc::channel::<(Vec<String>, i64)>(PREDICATE_INVALIDATION_CAPACITY);
    let overflow = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_overflow = overflow.clone();
    let retry_sender = sender.clone();
    let worker_app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut consecutive_failures = 0usize;
        while let Some((first, tx)) = receiver.recv().await {
            let mut predicates: HashSet<String> = first.into_iter().collect();
            let mut max_tx = tx;
            let deadline = tokio::time::Instant::now() + PREDICATE_INVALIDATION_WINDOW;
            loop {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(deadline) => break,
                    next = receiver.recv() => match next {
                        Some((items, tx)) => { predicates.extend(items); max_tx = max_tx.max(tx); },
                        None => break,
                    }
                }
            }
            let broad = worker_overflow.swap(false, std::sync::atomic::Ordering::AcqRel)
                || predicates.len() > 50;
            let values: Vec<String> = if broad {
                Vec::new()
            } else {
                predicates.into_iter().collect()
            };
            let sticky = worker_app
                .try_state::<SubscriptionRegistry>()
                .and_then(|registry| {
                    registry
                        .inner
                        .lock()
                        .ok()
                        .map(|guard| guard.predicate_broad_mode)
                })
                .unwrap_or(true);
            let mut payload = serde_json::json!({
                "predicates": values, "tx": max_tx, "overflow": broad,
            });
            if sticky {
                payload["mode"] = serde_json::json!("broad");
            }
            if emit(payload).is_err() {
                worker_overflow.store(true, std::sync::atomic::Ordering::Release);
                consecutive_failures += 1;
                if consecutive_failures <= PREDICATE_EMIT_RETRIES {
                    let _ = retry_sender.try_send((Vec::new(), max_tx));
                } else {
                    crate::commands::log_backend(
                        "warn",
                        "[realtime] predicate invalidation unavailable; reconciliation pending",
                    );
                }
            } else {
                consecutive_failures = 0;
            }
        }
    });
    *guard = Some((sender.clone(), overflow.clone()));
    drop(guard);
    PredicateInvalidationSender {
        sender,
        overflow,
        app,
    }
}

pub fn emit_entity_referenced(app: &AppHandle, entity_id: &str) {
    emit_entity_referenced_with_tx(app, entity_id, 0);
}

pub fn emit_entity_referenced_with_tx(app: &AppHandle, entity_id: &str, tx: i64) {
    if subscribed(app, entity_id) {
        let payload = serde_json::json!({ "entityId": entity_id, "tx": tx });
        if let Some(registry) = app.try_state::<SubscriptionRegistry>() {
            registry.push_ring(ReplayEvent {
                tx,
                event_name: "entity-referenced".into(),
                entity_id: entity_id.to_owned(),
                changed_predicates: vec![],
                class_iri: None,
                predicate: None,
                object_value: None,
            });
        }
        app.emit("entity-referenced", payload).ok();
    }
}

pub fn emit_entity_deleted(app: &AppHandle, entity_id: &str) {
    if subscribed(app, entity_id) {
        app.emit(
            "entity-deleted",
            serde_json::json!({ "entityId": entity_id }),
        )
        .ok();
    }
}

/// Non-gated internal signal for backend reactors (task execution, recurrence,
/// scheduler). Unlike `entity-updated`/`entity-created` — which the frontend
/// subscription registry filters — this fires for EVERY written subject so backend
/// logic runs whether or not the UI is currently showing the entity. The frontend
/// must never listen to this; it exists purely to drive server-side automation.
///
/// `written_predicates` carries the predicates written in the same transaction batch
/// for this subject — already available in memory at the call site (no DB cost).
/// Reactors MAY inspect `writtenPredicates` to skip an `executor.read()` when none
/// of their relevant predicates were touched. Existing listeners that parse only
/// `entityId` are unaffected: unknown JSON fields are ignored by `serde_json`.
pub fn emit_entity_changed_internal<R: Runtime>(
    app: &AppHandle<R>,
    entity_id: &str,
    written_predicates: &[String],
    tx: i64,
) {
    emit_entity_changed_internal_for_event(
        app,
        "entity-updated",
        entity_id,
        written_predicates,
        tx,
    );
}

pub fn emit_entity_changed_internal_for_event<R: Runtime>(
    app: &AppHandle<R>,
    event_key: &str,
    entity_id: &str,
    written_predicates: &[String],
    tx: i64,
) {
    emit_entity_changed_internal_event(app, event_key, entity_id, written_predicates, tx, false);
}

fn emit_entity_changed_internal_event<R: Runtime>(
    app: &AppHandle<R>,
    event_key: &str,
    entity_id: &str,
    written_predicates: &[String],
    tx: i64,
    committed_creation: bool,
) {
    let mut payload = serde_json::json!({
            "entityId": entity_id,
            "writtenPredicates": written_predicates,
            "tx": tx,
            "eventKey": event_key,
        });
    if committed_creation {
        payload["queryCreationCommitted"] = serde_json::Value::Bool(true);
    }
    app.emit("entity-changed-internal", payload).ok();
    if tx > 0 && written_predicates.iter().any(|predicate| predicate == "foundation:hasStatus") {
        if let Some(executor) = app.try_state::<crate::owl::DbExecutor>().map(|state| state.inner().clone()) {
            let app = app.clone();
            let entity = entity_id.to_string();
            tauri::async_runtime::spawn(async move {
                let current_entity = entity.clone();
                let statuses = executor.read(move |conn| {
                    let previous = crate::owl::get_iri_property_as_of(
                        conn, &current_entity, "foundation:hasStatus", tx - 1,
                    ).map_err(|error| error.to_string())?;
                    let next = crate::owl::get_iri_property_as_of(
                        conn, &current_entity, "foundation:hasStatus", tx,
                    ).map_err(|error| error.to_string())?;
                    Ok((previous, next))
                }).await;
                if let Ok((Some(previous_status), Some(new_status))) = statuses {
                    if previous_status != new_status {
                        app.emit("entity-status-transition-internal", serde_json::json!({
                            "entityId": entity,
                            "tx": tx,
                            "previousStatus": previous_status,
                            "newStatus": new_status,
                        })).ok();
                    }
                }
            });
        }
    }
}

/// Emits the generic write notification unless an explicit creation event has
/// already been emitted for this exact entity revision.
pub fn emit_internal_write_update<R: Runtime>(
    app: &AppHandle<R>,
    entity_id: &str,
    written_predicates: &[String],
    tx: i64,
) {
    if app
        .try_state::<SubscriptionRegistry>()
        .is_some_and(|registry| registry.take_internal_creation(entity_id, tx))
    {
        return;
    }
    emit_entity_changed_internal(app, entity_id, written_predicates, tx);
}

/// Forward complete write facts to QueryWorker without changing public events.
/// An absent fact set means callers cannot prove the full write contents.
pub fn emit_internal_write_update_with_facts<R: Runtime>(
    app: &AppHandle<R>,
    entity_id: &str,
    written_predicates: &[String],
    tx: i64,
    written_facts: Option<&[(String, String)]>,
) {
    let duplicate_creation = app.try_state::<SubscriptionRegistry>()
        .is_some_and(|registry| registry.take_internal_creation(entity_id, tx));
    let payload = serde_json::json!({
        "entityId": entity_id,
        "writtenPredicates": written_predicates,
        "writtenFacts": written_facts,
        "tx": tx,
        "eventKey": "entity-updated",
    });
    if duplicate_creation {
        app.emit("query-entity-changed-internal", payload).ok();
    } else {
        app.emit("entity-changed-internal", payload).ok();
    }
}

/// Emit a pre-built event queued during a batch, honoring the registry for entity-*
/// events while passing every other event through untouched.
pub fn emit_queued<R: Runtime>(app: &AppHandle<R>, name: &str, payload: serde_json::Value) {
    emit_queued_inner(app, name, payload, false);
}

/// A batch caller invokes this only after the entity creation transaction commits.
pub(crate) fn emit_queued_from_committed_write<R: Runtime>(app: &AppHandle<R>, name: &str, payload: serde_json::Value) {
    emit_queued_inner(app, name, payload, true);
}

fn emit_queued_inner<R: Runtime>(app: &AppHandle<R>, name: &str, payload: serde_json::Value, committed_write: bool) {
    if name == "entity-updated" {
        if let Some(entity_id) = payload.get("entityId").and_then(|value| value.as_str()) {
            let predicates = payload
                .get("changedPredicates")
                .and_then(serde_json::Value::as_array)
                .map(|values| values.iter().filter_map(serde_json::Value::as_str).map(str::to_owned).collect::<Vec<_>>())
                .unwrap_or_default();
            let tx = payload.get("tx").and_then(serde_json::Value::as_i64).unwrap_or(0);
            emit_entity_updated_with_tx(app, entity_id, &predicates, tx);
            return;
        }
    }
    let gated = matches!(
        name,
        "entity-updated" | "entity-referenced" | "entity-deleted"
    );
    if gated {
        if let Some(entity_id) = payload.get("entityId").and_then(|v| v.as_str()) {
            if !subscribed(app, entity_id) {
                return;
            }
        }
    }
    if name == "entity-created" {
        if let (Some(entity_id), Some(tx)) = (
            payload.get("entityId").and_then(|value| value.as_str()),
            payload.get("tx").and_then(|value| value.as_i64()),
        ) {
            let first_signal = app
                .try_state::<SubscriptionRegistry>()
                .is_none_or(|registry| registry.mark_internal_creation(entity_id, tx));
            if first_signal {
                emit_entity_changed_internal_event(
                    app,
                    name,
                    entity_id,
                    &["rdf:type".to_string()],
                    tx,
                    committed_write,
                );
            }
        }
    }
    app.emit(name, payload).ok();
}

/// Emit an `entity-joined-set` event announcing a new entity that matches a creation-query.
/// The frontend adds the new entity to the displayed set and begins watching its updates.
pub fn emit_entity_joined_set(
    app: &AppHandle,
    entity_id: &str,
    class_iri: &str,
    predicate: &str,
    object_value: &str,
    tx: i64,
) {
    if let Some(registry) = app.try_state::<SubscriptionRegistry>() {
        registry.push_ring(ReplayEvent {
            tx,
            event_name: "entity-joined-set".into(),
            entity_id: entity_id.to_owned(),
            changed_predicates: vec![],
            class_iri: Some(class_iri.to_owned()),
            predicate: Some(predicate.to_owned()),
            object_value: Some(object_value.to_owned()),
        });
    }
    app.emit(
        "entity-joined-set",
        serde_json::json!({
            "entityId": entity_id,
            "classIri": class_iri,
            "predicate": predicate,
            "objectValue": object_value,
            "tx": tx,
        }),
    )
    .ok();
}

/// Frontend declares the full set of entity IRIs (and IRI substring patterns) it is
/// currently displaying, plus creation-queries for discovering new entities.
/// Replaces the previous set; called on every mount/unmount.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn events__set_subscriptions(
    iris: Vec<String>,
    patterns: Vec<String>,
    registry: State<'_, SubscriptionRegistry>,
) -> Result<(), String> {
    crate::diagnostics::log_backend(
        "debug",
        &format!(
            "[REALTIME] subscriptions set: {} iris, {} patterns",
            iris.len(),
            patterns.len()
        ),
    );
    registry.replace(iris, patterns, vec![]);
    Ok(())
}

/// Frontend declares the full set including creation-queries for reactive entity discovery.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn events__set_subscriptions_v2(
    iris: Vec<String>,
    patterns: Vec<String>,
    creation_queries: Vec<serde_json::Value>,
    registry: State<'_, SubscriptionRegistry>,
) -> Result<(), String> {
    let queries: Vec<CreationQuery> = creation_queries
        .into_iter()
        .filter_map(|v| {
            let class_iri = v.get("classIri")?.as_str()?.to_owned();
            let predicate = v.get("predicate")?.as_str()?.to_owned();
            let object_value = v.get("objectValue")?.as_str()?.to_owned();
            Some(CreationQuery {
                class_iri,
                predicate,
                object_value,
            })
        })
        .collect();
    crate::diagnostics::log_backend(
        "debug",
        &format!(
            "[REALTIME] subscriptions_v2 set: {} iris, {} patterns, {} creation_queries",
            iris.len(),
            patterns.len(),
            queries.len()
        ),
    );
    registry.replace(iris, patterns, queries);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn events__open_predicate_subscription(
    registry: State<'_, SubscriptionRegistry>,
    webview: tauri::Webview,
    app: AppHandle,
) -> Result<serde_json::Value, String> {
    if registry.reconcile_predicate_webviews(&webview) {
        let _ = app.emit("predicate-capacity-available", ());
    }
    match registry.open_predicates(webview.label(), webview.window().label()) {
        Ok(None) => {
            let _ = app.emit(
                "predicate-subscription-mode",
                serde_json::json!({"mode": "broad"}),
            );
            let sender = start_predicate_invalidation_worker(app.clone());
            sender
                .overflow
                .store(true, std::sync::atomic::Ordering::Release);
            sender.enqueue(&[], 0);
            retry_pending_predicate_invalidation(&app);
            Ok(serde_json::json!({"mode": "broad"}))
        }
        Ok(Some(token)) => Ok(serde_json::json!({"mode": "filtered", "token": token})),
        Err(error) => {
            let _ = app.emit(
                "predicate-invalidation",
                serde_json::json!({"predicates": [], "overflow": true}),
            );
            Err(error)
        }
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn events__close_predicate_subscription(
    token: String,
    sequence: u64,
    registry: State<'_, SubscriptionRegistry>,
    webview: tauri::Webview,
    app: AppHandle,
) -> Result<(), String> {
    if registry.close_predicates(webview.label(), &token, sequence)? {
        let _ = app.emit("predicate-capacity-available", ());
    }
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn events__set_predicate_subscriptions(
    token: String,
    sequence: u64,
    predicates: Vec<String>,
    registry: State<'_, SubscriptionRegistry>,
    app: AppHandle,
    webview: tauri::Webview,
) -> Result<(), String> {
    registry.update_predicates(webview.label(), &token, sequence, predicates)?;
    retry_pending_predicate_invalidation(&app);
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PredicateReplayRequestCursor {
    tx: i64,
    subject: String,
    predicate: String,
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn events__replay_predicate_changes(
    predicates: Vec<String>,
    since_tx: i64,
    snapshot_tx: Option<i64>,
    cursor: Option<PredicateReplayRequestCursor>,
    limit: usize,
    executor: State<'_, crate::owl::DbExecutor>,
) -> Result<serde_json::Value, String> {
    executor
        .read(move |conn| {
            replay_predicate_page(conn, &predicates, since_tx, snapshot_tx, cursor, limit)
        })
        .await
}

fn replay_predicate_page(
    conn: &crate::owl::Connection,
    predicates: &[String],
    since_tx: i64,
    snapshot_tx: Option<i64>,
    cursor: Option<PredicateReplayRequestCursor>,
    limit: usize,
) -> Result<serde_json::Value, String> {
    let cursor = cursor.map(|c| crate::owl::PredicateReplayCursor {
        tx: c.tx,
        subject: c.subject,
        predicate: c.predicate,
    });
    let page = crate::owl::replay_predicate_changes(
        conn,
        predicates,
        since_tx,
        snapshot_tx,
        cursor.as_ref(),
        limit,
    )
    .map_err(|e| e.to_string())?;
    let changes: Vec<_> = page.changes.into_iter().map(|change| serde_json::json!({
            "tx": change.cursor.tx, "subject": change.cursor.subject, "predicate": change.cursor.predicate,
            "hasAdditions": change.has_additions, "hasRemovals": change.has_removals,
        })).collect();
    let next_cursor = page.next_cursor.map(|cursor| {
        serde_json::json!({
            "tx": cursor.tx, "subject": cursor.subject, "predicate": cursor.predicate,
        })
    });
    Ok(
        serde_json::json!({ "changes": changes, "snapshotTx": page.snapshot_tx,
            "nextCursor": next_cursor, "hasMore": page.has_more, "coverage": "unverified" }),
    )
}

/// Returns events from the ring with tx >= since_tx. Falls back to the triples table
/// when the ring does not cover the cursor (ring_min_tx > since_tx).
#[tauri::command]
#[allow(non_snake_case)]
pub async fn events__replay_since(
    since_tx: i64,
    executor: State<'_, crate::owl::DbExecutor>,
    registry: State<'_, SubscriptionRegistry>,
) -> Result<Vec<serde_json::Value>, String> {
    let ring_min = registry.ring_min_tx();
    if ring_min <= since_tx {
        // Ring covers the cursor — fast path, no DB access.
        let events = registry.replay_since(since_tx);

        // Dedup within the replay window: the subscription gap may have already
        // delivered some of these events before the frontend called replay.
        // Emitting the same (entityId, eventName) pair twice causes the bubble
        // to re-render with stale data and can produce visible duplicates.
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let deduplicated: Vec<serde_json::Value> = events
            .into_iter()
            .filter(|e| seen.insert((e.entity_id.clone(), e.event_name.clone())))
            .map(|e| {
                serde_json::json!({
                    "tx": e.tx,
                    "event": e.event_name,
                    "entityId": e.entity_id,
                    "changedPredicates": e.changed_predicates,
                    "classIri": e.class_iri,
                    "predicate": e.predicate,
                    "objectValue": e.object_value,
                })
            })
            .collect();

        return Ok(deduplicated);
    }

    // Ring does not cover the cursor — fall back to triples table.
    // Uses >= since_tx (inclusive) so that a triple whose TX equals the frontend
    // snapshot is never silently dropped from replay (same rationale as the ring path).
    executor
        .read(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT t.subject, t.predicate, t.tx
             FROM triples t
             WHERE t.tx >= ?1 AND t.retracted = 0
             ORDER BY t.tx ASC
             LIMIT 500",
                )
                .map_err(|e| e.to_string())?;

            let rows: Vec<(String, String, i64)> = stmt
                .query_map(rusqlite::params![since_tx], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(|e| e.to_string())?
                .filter_map(|r| r.ok())
                .collect();

            // Dedup by entityId on the DB path as well — the same subject can appear in
            // multiple triples within the window; one entity-updated per entity is enough.
            let mut seen: HashSet<String> = HashSet::new();
            let events: Vec<serde_json::Value> = rows
                .into_iter()
                .filter(|(subject, _, _)| seen.insert(subject.clone()))
                .map(|(subject, predicate, tx)| {
                    serde_json::json!({
                        "tx": tx,
                        "event": "entity-updated",
                        "entityId": subject,
                        "changedPredicates": [predicate],
                    })
                })
                .collect();

            Ok(events)
        })
        .await
}

#[cfg(test)]
mod internal_event_tests {
    use super::{
        emit_internal_write_update, emit_queued, start_predicate_invalidation_worker,
        SubscriptionRegistry,
    };
    use serde_json::Value;
    use std::sync::{Arc, Mutex};
    use tauri::{Listener, Manager};

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prototype_broad_mode_under_burst_and_p0() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let registry = app.state::<SubscriptionRegistry>();
        let mut tokens = Vec::new();
        for i in 0..64 {
            let token = registry
                .open_predicates("main", "main")
                .unwrap()
                .expect("filtered");
            registry
                .update_predicates("main", &token, 1, vec![format!("test:p{}", i % 4)])
                .unwrap();
            tokens.push(token);
        }
        let total = Arc::new(AtomicUsize::new(0));
        let broad_events = Arc::new(AtomicUsize::new(0));
        let counter = total.clone();
        let broad_counter = broad_events.clone();
        app.listen("predicate-invalidation", move |event| {
            counter.fetch_add(1, Ordering::SeqCst);
            let data: Value = serde_json::from_str(event.payload()).unwrap();
            if data["overflow"] == true {
                broad_counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        let sender = start_predicate_invalidation_worker(app.handle().clone());
        let start = std::time::Instant::now();
        for tx in 0..5000 {
            sender.enqueue(&["test:p0".into()], tx);
        }
        let normal_us = start.elapsed().as_micros();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let normal_events = total.swap(0, Ordering::SeqCst);
        broad_events.store(0, Ordering::SeqCst);
        let broad = registry.open_predicates("main", "main").unwrap();
        assert_eq!(broad, None);
        assert!(
            registry
                .matching_predicates(&["test:unknown".into()])
                .unwrap()
                .1
        );
        registry.close_predicates("main", &tokens[0], 2).unwrap();
        assert_eq!(registry.open_predicates("main", "main").unwrap(), broad);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fixture.sqlite");
        let conn = foundation_core::eavto::initialize_db(&path).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, path);
        let producer = start_predicate_invalidation_worker(app.handle().clone());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let burst = tokio::spawn(async move {
            let start = std::time::Instant::now();
            let _ = started_tx.send(());
            for tx in 5000..10000 {
                producer.enqueue(&["test:unknown".into()], tx);
            }
            start.elapsed().as_micros()
        });
        started_rx.await.unwrap();
        let p0_started = std::time::Instant::now();
        executor
            .write_with_priority(crate::write_priority::USER_ACTION, |conn| {
                let triple = crate::owl::Triple::new(
                    "test:p0",
                    "rdfs:label",
                    crate::owl::Object::Literal {
                        value: "fixture".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                );
                crate::owl::assert_raw_triples_with_tx(conn, &[triple], "test")
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        let p0_us = p0_started.elapsed().as_micros();
        let broad_us = burst.await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let event_count = total.load(Ordering::SeqCst);
        assert!(broad_events.load(Ordering::SeqCst) > 0);
        eprintln!("PROTOTYPE_BROAD normal_5000_us={normal_us} broad_5000_us={broad_us} normal_events={normal_events} broad_events={event_count} p0_us={p0_us}");
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prototype_broad_mode_retries_failed_emission() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let registry = app.state::<SubscriptionRegistry>();
        for _ in 0..64 {
            registry.open_predicates("main", "main").unwrap();
        }
        assert_eq!(registry.open_predicates("main", "main").unwrap(), None);
        let attempts = Arc::new(AtomicUsize::new(0));
        let successes = Arc::new(AtomicUsize::new(0));
        let attempts_fn = attempts.clone();
        let successes_fn = successes.clone();
        let sender = super::start_predicate_invalidation_worker_with_emit(
            app.handle().clone(),
            Arc::new(move |value| {
                if attempts_fn.fetch_add(1, Ordering::SeqCst) < 2 {
                    return Err("synthetic bridge failure".into());
                }
                if value["overflow"] == true && value["mode"] == "broad" {
                    successes_fn.fetch_add(1, Ordering::SeqCst);
                }
                Ok(())
            }),
        );
        sender.enqueue(&["test:any".into()], 1);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(attempts.load(Ordering::SeqCst) >= 3);
        assert!(successes.load(Ordering::SeqCst) >= 1);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prototype_broad_mode_recovers_on_resubscribe_without_new_commit() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let registry = app.state::<SubscriptionRegistry>();
        for _ in 0..65 {
            registry.open_predicates("main", "main").unwrap();
        }
        let allowed = Arc::new(AtomicBool::new(false));
        let success = Arc::new(AtomicUsize::new(0));
        let gate = allowed.clone();
        let counted = success.clone();
        let sender = super::start_predicate_invalidation_worker_with_emit(
            app.handle().clone(),
            Arc::new(move |_| {
                if !gate.load(Ordering::SeqCst) {
                    return Err("offline".into());
                }
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );
        sender.enqueue(&["test:any".into()], 1);
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        assert_eq!(success.load(Ordering::SeqCst), 0);
        allowed.store(true, Ordering::SeqCst);
        super::retry_pending_predicate_invalidation(app.handle());
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert_eq!(success.load(Ordering::SeqCst), 1);
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prototype_broad_mode_sustained_commits() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let registry = app.state::<SubscriptionRegistry>();
        for _ in 0..65 {
            registry.open_predicates("main", "main").unwrap();
        }
        let events = Arc::new(AtomicUsize::new(0));
        let counted = events.clone();
        app.listen("predicate-invalidation", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        let sender = start_predicate_invalidation_worker(app.handle().clone());
        let start = std::time::Instant::now();
        for tx in 0..250 {
            sender.enqueue(&["test:any".into()], tx);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let event_count = events.load(Ordering::SeqCst);
        assert!(event_count > 1 && event_count < 250);
        eprintln!("PROTOTYPE_BROAD_SUSTAINED commits=250 elapsed_ms={} events={} estimated_refetches_10_views={}", start.elapsed().as_millis(), event_count, event_count * 10);
    }

    #[test]
    fn predicate_subscribers_are_isolated_and_reject_stale_updates() {
        let registry = SubscriptionRegistry::default();
        let a = registry
            .open_predicates("a", "same-window")
            .unwrap()
            .expect("filtered");
        let b = registry
            .open_predicates("b", "same-window")
            .unwrap()
            .expect("filtered");
        registry
            .update_predicates("a", &a, 1, vec!["test:a".into()])
            .unwrap();
        registry
            .update_predicates("b", &b, 1, vec!["test:b".into()])
            .unwrap();
        let both = registry
            .matching_predicates(&["test:a".into(), "test:b".into()])
            .unwrap();
        assert_eq!(both.0.len(), 2);
        assert!(!both.1);
        assert!(registry
            .update_predicates("a", &a, 1, vec!["test:bad".into()])
            .is_err());
        assert!(registry
            .update_predicates("a", &a, 2, vec![String::new()])
            .is_err());
        assert_eq!(
            registry
                .matching_predicates(&["test:a".into()])
                .unwrap()
                .0
                .len(),
            1
        );
        registry.close_predicates("a", &a, 2).unwrap();
        assert!(registry
            .update_predicates("a", &a, 3, vec!["test:a".into()])
            .is_err());
        assert_eq!(
            registry
                .matching_predicates(&["test:b".into()])
                .unwrap()
                .0
                .len(),
            1
        );
        let newer = registry
            .open_predicates("a", "same-window")
            .unwrap()
            .expect("filtered");
        assert_ne!(a, newer);
        assert!(registry.close_predicates("a", &a, 100).is_err());
        registry
            .update_predicates(
                "a",
                &newer,
                1,
                (0..50).map(|n| format!("test:{n}")).collect(),
            )
            .unwrap();
        assert!(registry.matching_predicates(&["test:b".into()]).unwrap().1);
        assert!(registry
            .update_predicates(
                "a",
                &newer,
                2,
                (0..51).map(|n| format!("test:{n}")).collect()
            )
            .is_err());
        assert!(registry.matching_predicates(&["test:b".into()]).unwrap().1);
    }

    #[test]
    fn concurrent_predicate_updates_cannot_roll_back_sequence() {
        let registry = std::sync::Arc::new(SubscriptionRegistry::default());
        let token = registry
            .open_predicates("view", "window")
            .unwrap()
            .expect("filtered");
        std::thread::scope(|scope| {
            for sequence in 1..=100 {
                let registry = registry.clone();
                let token = token.clone();
                scope.spawn(move || {
                    let _ = registry.update_predicates(
                        "view",
                        &token,
                        sequence,
                        vec![format!("test:{sequence}")],
                    );
                });
            }
        });
        assert_eq!(
            registry
                .matching_predicates(&["test:100".into()])
                .unwrap()
                .0,
            ["test:100"]
        );
        assert!(registry
            .update_predicates("view", &token, 50, vec!["test:old".into()])
            .is_err());
        registry
            .update_predicates("view", &token, 101, Vec::new())
            .unwrap();
        registry
            .update_predicates("view", &token, 102, vec!["test:new".into()])
            .unwrap();
        assert_eq!(
            registry
                .matching_predicates(&["test:new".into()])
                .unwrap()
                .0,
            ["test:new"]
        );
    }
    #[test]
    fn delayed_open_same_label_cannot_replace_new_subscription_and_limit_is_explicit() {
        let registry = SubscriptionRegistry::default();
        let newer = registry
            .open_predicates("same-label", "window")
            .unwrap()
            .expect("filtered");
        registry
            .update_predicates("same-label", &newer, 1, vec!["test:new".into()])
            .unwrap();
        let delayed = registry
            .open_predicates("same-label", "window")
            .unwrap()
            .expect("filtered");
        registry
            .update_predicates("same-label", &delayed, 1, vec!["test:old".into()])
            .unwrap();
        assert_eq!(
            registry
                .matching_predicates(&["test:new".into(), "test:old".into()])
                .unwrap()
                .0
                .len(),
            2
        );
        registry
            .close_predicates("same-label", &delayed, 2)
            .unwrap();
        assert_eq!(
            registry
                .matching_predicates(&["test:new".into()])
                .unwrap()
                .0,
            ["test:new"]
        );
        assert!(registry
            .update_predicates("same-label", &delayed, 3, vec!["test:old".into()])
            .is_err());
        for i in 1..64 {
            registry
                .open_predicates(&format!("view-{i}"), "window")
                .unwrap();
        }
        assert!(registry
            .open_predicates("extra", "window")
            .unwrap()
            .is_none());
        assert!(
            registry
                .matching_predicates(&["test:new".into()])
                .unwrap()
                .1
        );
        assert!(!registry.close_predicates("same-label", &newer, 2).unwrap());
        assert!(registry
            .open_predicates("extra", "window")
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn predicate_subscription_filters_changes_and_survives_legacy_subscription_updates() {
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = events.clone();
        app.listen("predicate-invalidation", move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
        let registry = app.state::<SubscriptionRegistry>();
        registry
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        registry.replace(vec!["test:other".into()], vec![], vec![]);
        let sender = start_predicate_invalidation_worker(app.handle().clone());
        sender.enqueue(&["test:name".into(), "test:unwatched".into()], 7);
        sender.enqueue(&["test:unwatched".into()], 8);
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let captured = events.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0]["predicates"], serde_json::json!(["test:name"]));
        assert_eq!(captured[0]["tx"], 7);
        assert!(registry
            .replace_predicates("test", "window", vec![String::new()])
            .is_err());
    }

    #[tokio::test]
    async fn predicate_invalidation_overflow_recovers_broadly_and_constant_flow_does_not_starve() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        app.state::<SubscriptionRegistry>()
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        let (bounded_sender, _bounded_receiver) = tokio::sync::mpsc::channel(1);
        let overflow = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let bounded = super::PredicateInvalidationSender {
            sender: bounded_sender,
            overflow: overflow.clone(),
            app: app.handle().clone(),
        };
        bounded.enqueue(&["test:name".into()], 1);
        bounded.enqueue(&["test:name".into()], 2);
        assert!(overflow.load(Ordering::Acquire));
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = events.clone();
        app.listen("predicate-invalidation", move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
        let invalidator = start_predicate_invalidation_worker(app.handle().clone());
        let start = std::time::Instant::now();
        for tx in 0..5000 {
            invalidator.enqueue(&["test:name".into()], tx);
        }
        let enqueue_elapsed = start.elapsed();
        invalidator.overflow.store(true, Ordering::Release);
        invalidator.enqueue(&["test:name".into()], 5000);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event["overflow"] == true));
        let emitted_before = events.lock().unwrap().len();
        let remaining = Arc::new(AtomicUsize::new(40));
        let producer_remaining = remaining.clone();
        let producer = tokio::spawn(async move {
            for tx in 0..40 {
                invalidator.enqueue(&["test:name".into()], tx);
                producer_remaining.fetch_sub(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(remaining.load(Ordering::SeqCst) > 0);
        assert!(events.lock().unwrap().len() > emitted_before);
        producer.await.unwrap();
        eprintln!("predicate_enqueue_5000_ms={}", enqueue_elapsed.as_millis());
    }

    #[tokio::test]
    async fn missing_predicate_registry_forces_broad_reconciliation() {
        let app = tauri::test::mock_app();
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = events.clone();
        app.listen("predicate-invalidation", move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
        let invalidator = start_predicate_invalidation_worker(app.handle().clone());
        invalidator.enqueue(&["test:name".into()], 1);
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event["overflow"] == true));
    }

    #[tokio::test]
    async fn predicate_worker_is_singleton_and_emit_failure_retries_broadly() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        app.state::<SubscriptionRegistry>()
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
        let attempts = calls.clone();
        let values = captured.clone();
        let emit = Arc::new(move |value: Value| {
            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err("injected emit failure".into());
            }
            values.lock().unwrap().push(value);
            Ok(())
        });
        let first = super::start_predicate_invalidation_worker_with_emit(
            app.handle().clone(),
            emit.clone(),
        );
        let second =
            super::start_predicate_invalidation_worker_with_emit(app.handle().clone(), emit);
        assert!(first.sender.same_channel(&second.sender));
        first.enqueue(&["test:name".into()], 1);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(captured.lock().unwrap()[0]["overflow"], true);
    }

    #[tokio::test]
    async fn predicate_emit_failure_has_bounded_retries_and_closed_channel_is_broad() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        app.state::<SubscriptionRegistry>()
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let attempts = calls.clone();
        let recovered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let emit_recovered = recovered.clone();
        let emitted = Arc::new(Mutex::new(Vec::<bool>::new()));
        let emitted_values = emitted.clone();
        let invalidator = super::start_predicate_invalidation_worker_with_emit(
            app.handle().clone(),
            Arc::new(move |_| {
                attempts.fetch_add(1, Ordering::SeqCst);
                if emit_recovered.load(Ordering::Acquire) {
                    emitted_values.lock().unwrap().push(true);
                    Ok(())
                } else {
                    Err("emit unavailable".into())
                }
            }),
        );
        invalidator.enqueue(&["test:name".into()], 1);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert!(invalidator.overflow.load(Ordering::Acquire));
        recovered.store(true, Ordering::Release);
        super::retry_pending_predicate_invalidation(&app.handle());
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert_eq!(emitted.lock().unwrap().len(), 1);
        assert!(!invalidator.overflow.load(Ordering::Acquire));
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        app.state::<SubscriptionRegistry>()
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        drop(receiver);
        let closed = super::PredicateInvalidationSender {
            sender,
            overflow: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            app: app.handle().clone(),
        };
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = events.clone();
        app.listen("predicate-invalidation", move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
        closed.enqueue(&["test:name".into()], 2);
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert_eq!(events.lock().unwrap()[0]["overflow"], true);
    }

    #[tokio::test]
    async fn stopped_predicate_worker_can_restart_without_a_second_live_worker() {
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        app.state::<SubscriptionRegistry>()
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        let first = super::start_predicate_invalidation_worker_with_emit(
            app.handle().clone(),
            Arc::new(|_| -> Result<(), String> { panic!("injected worker failure") }),
        );
        first.enqueue(&["test:name".into()], 1);
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(first.sender.is_closed());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = events.clone();
        app.listen("predicate-invalidation", move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
        first.enqueue(&["test:name".into()], 2);
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert_eq!(events.lock().unwrap()[0]["overflow"], true);
        let second = start_predicate_invalidation_worker(app.handle().clone());
        let third = start_predicate_invalidation_worker(app.handle().clone());
        assert!(!second.sender.is_closed());
        assert!(!first.sender.same_channel(&second.sender));
        assert!(second.sender.same_channel(&third.sender));
    }

    #[test]
    fn predicate_replay_reports_additions_removals_pages_and_unverified_coverage() {
        use crate::owl::{Object, Triple};
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&dir.path().join("replay.sqlite")).unwrap();
        let before = crate::owl::current_snapshot_tx(&conn).unwrap();
        let fact = Triple::new(
            "test:subject",
            "test:name",
            Object::Literal {
                value: "Alice".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        );
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[fact.clone()], "test").unwrap();
        crate::owl::retract_raw_triples(&mut conn, &[fact], "test").unwrap();
        let predicates = vec!["test:name".to_string()];
        let first =
            super::replay_predicate_page(&conn, &predicates, before, None, None, 1).unwrap();
        assert_eq!(first["coverage"], "unverified");
        assert_eq!(first["hasMore"], true);
        assert_eq!(first["changes"][0]["hasAdditions"], true);
        let cursor: super::PredicateReplayRequestCursor =
            serde_json::from_value(first["nextCursor"].clone()).unwrap();
        let second = super::replay_predicate_page(
            &conn,
            &predicates,
            before,
            first["snapshotTx"].as_i64(),
            Some(cursor),
            1,
        )
        .unwrap();
        assert_eq!(second["changes"][0]["hasRemovals"], true);
        assert_eq!(second["hasMore"], false);
    }

    #[tokio::test]
    async fn committed_creation_and_retraction_trigger_predicate_invalidation() {
        use crate::owl::{Object, Triple};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify.sqlite");
        let conn = foundation_core::eavto::initialize_db(&path).unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let executor = crate::owl::DbExecutor::new_with_notify(conn, path, Some(sender));
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        app.state::<SubscriptionRegistry>()
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = events.clone();
        app.listen("predicate-invalidation", move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
        let invalidator = start_predicate_invalidation_worker(app.handle().clone());
        let fact = Triple::new(
            "test:subject",
            "test:name",
            Object::Literal {
                value: "Nome".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        );
        let first = fact.clone();
        executor
            .write(move |conn| {
                crate::owl::assert_raw_triples_with_tx(conn, &[first], "test")
                    .map(|_| String::new())
                    .map_err(|e| e.to_string())
            })
            .await
            .unwrap();
        executor
            .write(move |conn| {
                crate::owl::retract_raw_triples(conn, &[fact], "test")
                    .map(|_| String::new())
                    .map_err(|e| e.to_string())
            })
            .await
            .unwrap();
        for _ in 0..2 {
            let (subjects, _, triples) = receiver.recv().await.unwrap();
            for (subject, predicates) in subjects {
                let tx = triples
                    .iter()
                    .filter(|triple| triple.subject == subject)
                    .map(|triple| triple.tx)
                    .max()
                    .unwrap_or(0);
                invalidator.enqueue(&predicates, tx);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["predicates"], serde_json::json!(["test:name"]));
    }

    #[tokio::test]
    async fn predicate_invalidation_handles_5000_commits_without_reporting_rollback() {
        use crate::owl::{Object, Triple};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("burst.sqlite");
        let conn = foundation_core::eavto::initialize_db(&path).unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let executor = crate::owl::DbExecutor::new_with_notify(conn, path, Some(sender));
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        app.state::<SubscriptionRegistry>()
            .replace_predicates("test", "window", vec!["test:name".into()])
            .unwrap();
        let invalidator = start_predicate_invalidation_worker(app.handle().clone());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured = events.clone();
        app.listen("predicate-invalidation", move |event| {
            captured
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap())
        });
        let started = std::time::Instant::now();
        for index in 0..5000 {
            executor
                .write(move |conn| {
                    let fact = Triple::new(
                        &format!("test:item-{index}"),
                        "test:name",
                        Object::Literal {
                            value: "value".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        },
                    );
                    crate::owl::assert_raw_triples_with_tx(conn, &[fact], "test")
                        .map(|_| String::new())
                        .map_err(|e| e.to_string())
                })
                .await
                .unwrap();
            let (subjects, _, triples) = receiver.recv().await.unwrap();
            for (subject, predicates) in subjects {
                let tx = triples
                    .iter()
                    .filter(|triple| triple.subject == subject)
                    .map(|triple| triple.tx)
                    .max()
                    .unwrap_or(0);
                invalidator.enqueue(&predicates, tx);
            }
        }
        let elapsed = started.elapsed();
        let result = executor
            .write(|conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let fact = Triple::new(
                        "test:rollback",
                        "test:name",
                        Object::Literal {
                            value: "value".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        },
                    );
                    crate::owl::assert_raw_triples_with_tx(conn, &[fact], "test")
                        .map_err(|e| e.to_string())?;
                    Err::<String, String>("rollback".into())
                })
            })
            .await;
        assert!(result.is_err());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), receiver.recv())
                .await
                .is_err()
        );
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        assert!(!events.lock().unwrap().is_empty());
        assert!(events.lock().unwrap().len() < 5000);
        eprintln!(
            "predicate_5000_commits_ms={} invalidations={}",
            elapsed.as_millis(),
            events.lock().unwrap().len()
        );
    }

    #[test]
    fn creation_notification_is_not_repeated_as_an_update_without_ui_subscribers() {
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured_events = events.clone();
        app.listen("entity-changed-internal", move |event| {
            let payload = serde_json::from_str(event.payload()).unwrap();
            captured_events.lock().unwrap().push(payload);
        });
        let entity_iri = "foundation:CreatedInBatch_1";
        let tx = 41;

        emit_queued(
            &app.handle(),
            "entity-created",
            serde_json::json!({"entityId": entity_iri, "tx": tx}),
        );
        emit_internal_write_update(&app.handle(), entity_iri, &["rdf:type".into()], tx);

        assert!(!app
            .state::<SubscriptionRegistry>()
            .is_subscribed(entity_iri));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["entityId"], entity_iri);
        assert_eq!(events[0]["eventKey"], "entity-created");
        assert_eq!(events[0]["tx"], tx);
    }

    #[test]
    fn distinct_entities_created_in_one_write_keep_distinct_events() {
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured_events = events.clone();
        app.listen("entity-changed-internal", move |event| {
            let payload = serde_json::from_str(event.payload()).unwrap();
            captured_events.lock().unwrap().push(payload);
        });

        for entity_iri in ["foundation:CreatedInBatch_1", "foundation:CreatedInBatch_2"] {
            emit_queued(
                &app.handle(),
                "entity-created",
                serde_json::json!({"entityId": entity_iri, "tx": 42}),
            );
        }
        for entity_iri in ["foundation:CreatedInBatch_1", "foundation:CreatedInBatch_2"] {
            emit_internal_write_update(&app.handle(), entity_iri, &["rdf:type".into()], 42);
        }

        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["eventKey"], "entity-created");
        assert_eq!(events[1]["eventKey"], "entity-created");
        assert_ne!(events[0]["entityId"], events[1]["entityId"]);
    }

    #[test]
    fn later_revision_is_emitted_as_an_update_after_creation_marker_is_consumed() {
        let app = tauri::test::mock_app();
        app.manage(SubscriptionRegistry::default());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let captured_events = events.clone();
        app.listen("entity-changed-internal", move |event| {
            let payload = serde_json::from_str(event.payload()).unwrap();
            captured_events.lock().unwrap().push(payload);
        });
        let entity_iri = "foundation:CreatedThenUpdated_1";

        emit_queued(
            &app.handle(),
            "entity-created",
            serde_json::json!({"entityId": entity_iri, "tx": 50}),
        );
        emit_internal_write_update(&app.handle(), entity_iri, &["rdf:type".into()], 50);
        emit_internal_write_update(&app.handle(), entity_iri, &["rdfs:label".into()], 51);

        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["eventKey"], "entity-created");
        assert_eq!(events[1]["eventKey"], "entity-updated");
        assert_eq!(events[1]["tx"], 51);
    }
}

#[cfg(test)]
mod ui_update_batch_tests {
    use super::{ReplayEvent, SubscriptionRegistry};

    fn update(entity_id: &str, tx: i64, predicate: &str) -> ReplayEvent {
        ReplayEvent {
            tx,
            event_name: "entity-updated".into(),
            entity_id: entity_id.into(),
            changed_predicates: vec![predicate.into()],
            class_iri: None,
            predicate: None,
            object_value: None,
        }
    }

    #[test]
    fn coalesces_updates_by_entity_and_keeps_latest_tx_and_all_predicates() {
        let registry = SubscriptionRegistry::default();

        assert!(registry.queue_ui_update(update("foundation:DataSource_A", 10, "rdfs:label")));
        assert!(!registry.queue_ui_update(update("foundation:DataSource_A", 12, "foundation:hasStatus")));
        assert!(!registry.queue_ui_update(update("foundation:DataSource_A", 11, "foundation:isConnected")));
        assert!(!registry.queue_ui_update(update("foundation:DataSource_B", 13, "rdfs:label")));

        let batch = registry.take_ui_updates();
        assert_eq!(batch.len(), 2);
        let source_a = batch.iter().find(|event| event.entity_id == "foundation:DataSource_A").unwrap();
        assert_eq!(source_a.tx, 12);
        assert_eq!(source_a.changed_predicates.len(), 3);
        assert!(source_a.changed_predicates.contains(&"rdfs:label".to_string()));
        assert!(source_a.changed_predicates.contains(&"foundation:hasStatus".to_string()));
        assert!(source_a.changed_predicates.contains(&"foundation:isConnected".to_string()));
        assert!(registry.queue_ui_update(update("foundation:DataSource_A", 14, "rdfs:label")));
    }
}
