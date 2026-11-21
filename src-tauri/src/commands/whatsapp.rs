use crate::owl::DbExecutor;
use crate::whatsapp_store::{
    claim_whatsapp_media_download, enqueue_whatsapp_messages,
    load_whatsapp_message_for_media_retry, pending_whatsapp_profile_images, persist_whatsapp_batch,
    persist_whatsapp_media_attachment, persist_whatsapp_profile_image,
    prepare_whatsapp_media_reimport, resolve_whatsapp_profile_targets,
    set_whatsapp_extraction_status, set_whatsapp_media_status, set_whatsapp_media_status_by_iri,
    settle_whatsapp_media_reimport_page, whatsapp_history_coverage_summary,
    whatsapp_history_message_count, whatsapp_history_recovery_points,
    whatsapp_next_media_retry_delay, whatsapp_profile_image_needed, whatsapp_reimport_points,
    whatsapp_reimport_target_state, IncomingWhatsAppConversation, IncomingWhatsAppMedia,
    IncomingWhatsAppMessage, OntologyWhatsAppBackend, WhatsAppHistoryCoverageSummary,
};
use serde::Serialize;
use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};
use whatsapp_rust::download::DownloadParams;
use whatsapp_rust::prelude::Bot;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::wacore::types::events::Event;
use whatsapp_rust::waproto::buffa::Message as _;
use whatsapp_rust::{Jid, MediaRetryResult, MediaReuploadError, MediaReuploadRequest, PictureType};

const HISTORY_PERSIST_BATCH_SIZE: usize = 50;
const HISTORY_RECOVERY_PAGE_SIZE: i32 = 100;
const HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(45);
const HISTORY_RECOVERY_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(15);
const HISTORY_RECOVERY_DISCONNECTED_ERROR: &str =
    "A conexão WhatsApp caiu durante a retomada do histórico";
const HISTORY_RECOVERY_NO_RESPONSE_ERROR: &str =
    "O WhatsApp não respondeu à solicitação de página do histórico";
const HISTORY_RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

fn whatsapp_pairing_device_props() -> whatsapp_rust::wacore::store::DevicePropsOverride {
    whatsapp_rust::wacore::store::DevicePropsOverride::new()
        .with_os("Foundation")
        .with_platform_type(whatsapp_rust::waproto::whatsapp::device_props::PlatformType::UWP)
        .with_require_full_sync(true)
        .with_history_sync_config(
            whatsapp_rust::waproto::whatsapp::device_props::HistorySyncConfig {
                full_sync_days_limit: Some(365),
                on_demand_ready: Some(true),
                complete_on_demand_ready: Some(true),
                ..whatsapp_rust::wacore::store::device::default_history_sync_config()
            },
        )
}

#[derive(Debug, Clone)]
struct HistorySyncPageResult {
    request_id: Option<String>,
    processed: bool,
    message_count: usize,
    inserted_count: usize,
    succeeded: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppSessionSnapshot {
    pub state: String,
    pub qr_code: Option<String>,
    pub qr_expires_at: Option<String>,
    pub history_sync: WhatsAppHistorySyncSnapshot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsAppHistorySyncSnapshot {
    pub state: String,
    pub phase: String,
    pub progress: Option<u32>,
    pub imported_count: usize,
    pub total_count: usize,
    pub media_failures: usize,
    pub messages_per_minute: Option<u64>,
    pub rate_window_seconds: u64,
    pub rate_status: String,
    pub active_conversation_label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppMediaRecoverySnapshot {
    attempt_count: usize,
    in_flight_count: usize,
    pending_count: usize,
    terminal_count: usize,
    downloaded_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppProfileImageBackfillResult {
    state: String,
    groups_requested: usize,
    group_urls_returned: usize,
    group_images_saved: usize,
    people_requested: usize,
    people_images_returned: usize,
    people_images_saved: usize,
    failures: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WhatsAppProfileImageBackfillEvent {
    state: String,
    candidate_groups: usize,
    candidate_identities: usize,
    result: Option<WhatsAppProfileImageBackfillResult>,
    detail: Option<String>,
}

impl Default for WhatsAppHistorySyncSnapshot {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            phase: "idle".to_string(),
            progress: None,
            imported_count: 0,
            total_count: 0,
            media_failures: 0,
            messages_per_minute: None,
            rate_window_seconds: 60,
            rate_status: "idle".to_string(),
            active_conversation_label: None,
        }
    }
}

struct SessionState {
    state: String,
    qr_code: Option<String>,
    qr_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            state: "disconnected".to_string(),
            qr_code: None,
            qr_expires_at: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct WhatsAppService {
    connecting: Arc<AtomicBool>,
    state: Arc<Mutex<SessionState>>,
    history_sync: Arc<Mutex<WhatsAppHistorySyncSnapshot>>,
    history_rate: Arc<Mutex<HistoryRateWindow>>,
    history_rate_expiry_running: Arc<AtomicBool>,
    history_sync_lock: Arc<tokio::sync::Mutex<()>>,
    history_sync_events: Arc<Mutex<Option<tokio::sync::broadcast::Sender<HistorySyncPageResult>>>>,
    history_recovery_running: Arc<AtomicBool>,
    reimport_running: Arc<AtomicBool>,
    reimport_active: Arc<AtomicBool>,
    media_retry_scheduler_running: Arc<AtomicBool>,
    profile_images_syncing: Arc<AtomicBool>,
    bot: Arc<Mutex<Option<ActiveBot>>>,
}

#[derive(Default)]
struct HistoryRateWindow {
    started_at: Option<Instant>,
    confirmed_history_messages: VecDeque<(Instant, usize)>,
}

struct ActiveBot {
    client: Arc<whatsapp_rust::Client>,
    finished: tokio::sync::watch::Receiver<bool>,
}

fn is_stale_transient_session_state(state: Option<&str>) -> bool {
    matches!(state, Some("awaiting_qr" | "connecting" | "reconnecting"))
}

impl ActiveBot {
    fn is_running(&self) -> bool {
        !*self.finished.borrow()
    }

    async fn shutdown(self) {
        self.client.disconnect().await;
        let mut finished = self.finished;
        while !*finished.borrow() {
            if finished.changed().await.is_err() {
                break;
            }
        }
    }
}

struct ProfileImageSyncReset(Arc<AtomicBool>);

impl Drop for ProfileImageSyncReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct WhatsAppReimportReset {
    running: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
}

struct WhatsAppHistoryRecoveryReset(Arc<AtomicBool>);

impl Drop for WhatsAppHistoryRecoveryReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Drop for WhatsAppReimportReset {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.running.store(false, Ordering::Release);
    }
}

impl WhatsAppService {
    pub async fn restore_if_paired(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<bool, String> {
        crate::commands::log_backend("info", "[whatsapp] session restore phase=started");
        let backend = OntologyWhatsAppBackend::new(executor.clone());
        let saved_state = executor
            .read(|conn| crate::core_ontology::whatsapp::session_state(conn))
            .await?;
        if saved_state.as_deref() == Some("revoked") {
            backend
                .clear_protocol_state()
                .await
                .map_err(|error| error.to_string())?;
            self.transition(&app, &executor, "revoked").await?;
            return Ok(false);
        }
        let saved_history = executor
            .read(|conn| crate::core_ontology::whatsapp::history_sync_snapshot(conn))
            .await?;
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] session restore phase=state_loaded session={} history={} imported={}/{}",
                saved_state.as_deref().unwrap_or("unknown"),
                saved_history.0,
                saved_history.3,
                saved_history.4
            ),
        );
        let was_processing = saved_history.0 == "processing";
        let restored_phase = if matches!(saved_history.0.as_str(), "processing" | "interrupted")
            && saved_history.1 == "idle"
        {
            "initial_sync".to_string()
        } else {
            saved_history.1.clone()
        };
        self.set_history_sync(WhatsAppHistorySyncSnapshot {
            state: if was_processing {
                "interrupted".into()
            } else {
                saved_history.0.clone()
            },
            phase: restored_phase.clone(),
            progress: saved_history.2,
            imported_count: saved_history.3,
            total_count: saved_history.4,
            media_failures: saved_history.5,
            messages_per_minute: None,
            rate_window_seconds: HISTORY_RATE_WINDOW.as_secs(),
            rate_status: if restored_phase == "initial_sync" {
                "calculating".into()
            } else {
                "idle".into()
            },
            active_conversation_label: None,
        });
        if is_history_rate_phase(&self.snapshot().history_sync.phase) {
            self.reset_history_rate_window(&app);
        }
        if was_processing {
            persist_history_sync(&executor, &self.snapshot().history_sync).await?;
        }
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=checking_saved_device",
        );
        let has_paired_device = backend
            .has_paired_device()
            .await
            .map_err(|error| error.to_string())?;
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] session restore phase=saved_device_checked paired={has_paired_device}"
            ),
        );
        if !has_paired_device {
            if is_stale_transient_session_state(saved_state.as_deref()) {
                // QR codes and in-flight connection attempts belong to the process
                // that created them. After a restart there is no live QR to show.
                self.transition(&app, &executor, "disconnected").await?;
            }
            return Ok(false);
        }
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=connecting_saved_device",
        );
        self.connect(app, executor).await?;
        crate::commands::log_backend(
            "info",
            "[whatsapp] session restore phase=connection_start_returned",
        );
        Ok(true)
    }

    fn snapshot(&self) -> WhatsAppSessionSnapshot {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let is_qr_valid = state
            .qr_expires_at
            .is_some_and(|expires| expires > chrono::Utc::now());
        WhatsAppSessionSnapshot {
            state: state.state.clone(),
            qr_code: is_qr_valid.then(|| state.qr_code.clone()).flatten(),
            qr_expires_at: is_qr_valid
                .then(|| state.qr_expires_at.map(|expires| expires.to_rfc3339()))
                .flatten(),
            history_sync: self
                .history_sync
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
        }
    }

    fn connected_client(&self) -> Option<Arc<whatsapp_rust::Client>> {
        let bot = self.bot.lock().unwrap_or_else(|error| error.into_inner());
        let active = bot.as_ref()?;
        (active.is_running() && active.client.is_connected()).then(|| active.client.clone())
    }

    fn set_history_sync(&self, snapshot: WhatsAppHistorySyncSnapshot) {
        *self
            .history_sync
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = snapshot;
    }

    fn record_history_rate(&self, confirmed_history_messages: usize, app: &AppHandle) {
        if !is_history_rate_phase(&self.snapshot().history_sync.phase) {
            return;
        }
        let now = Instant::now();
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rate.started_at.get_or_insert(now);
        if confirmed_history_messages > 0 {
            rate.confirmed_history_messages
                .push_back((now, confirmed_history_messages));
        }
        while rate
            .confirmed_history_messages
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= HISTORY_RATE_WINDOW)
        {
            rate.confirmed_history_messages.pop_front();
        }
        let (messages_per_minute, rate_status) = history_rate_reading(&rate, now, true);
        drop(rate);
        let mut snapshot = self.snapshot().history_sync;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.messages_per_minute = messages_per_minute;
        snapshot.rate_status = rate_status.into();
        self.set_history_sync(snapshot);
        self.schedule_history_rate_expiry(app.clone());
    }

    fn refresh_history_rate(&self) {
        let snapshot = self.snapshot().history_sync;
        if !is_history_rate_phase(&snapshot.phase) {
            return;
        }
        let now = Instant::now();
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while rate
            .confirmed_history_messages
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= HISTORY_RATE_WINDOW)
        {
            rate.confirmed_history_messages.pop_front();
        }
        let (messages_per_minute, rate_status) = history_rate_reading(&rate, now, true);
        drop(rate);
        let mut snapshot = self.snapshot().history_sync;
        snapshot.messages_per_minute = messages_per_minute;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.rate_status = rate_status.into();
        self.set_history_sync(snapshot);
    }

    fn reset_history_rate_window(&self, app: &AppHandle) {
        let mut rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rate.started_at = Some(Instant::now());
        rate.confirmed_history_messages.clear();
        let mut snapshot = self.snapshot().history_sync;
        snapshot.messages_per_minute = None;
        snapshot.rate_window_seconds = HISTORY_RATE_WINDOW.as_secs();
        snapshot.rate_status = "calculating".into();
        self.set_history_sync(snapshot);
        drop(rate);
        self.schedule_history_rate_expiry(app.clone());
    }

    fn next_history_rate_expiry(&self) -> Option<Instant> {
        if !is_history_rate_phase(&self.snapshot().history_sync.phase) {
            return None;
        }
        let now = Instant::now();
        let rate = self
            .history_rate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let started_at = rate.started_at?;
        if now.duration_since(started_at) < HISTORY_RATE_WINDOW {
            return Some(started_at + HISTORY_RATE_WINDOW);
        }
        rate.confirmed_history_messages
            .front()
            .map(|(at, _)| *at + HISTORY_RATE_WINDOW)
    }

    fn schedule_history_rate_expiry(&self, app: AppHandle) {
        if self
            .history_rate_expiry_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let service = self.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(deadline) = service.next_history_rate_expiry() {
                tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                if !is_history_rate_phase(&service.snapshot().history_sync.phase) {
                    break;
                }
                service.refresh_history_rate();
                let _ = app.emit("whatsapp:history-sync", service.snapshot().history_sync);
            }
            service
                .history_rate_expiry_running
                .store(false, Ordering::Release);
            if service.next_history_rate_expiry().is_some() {
                service.schedule_history_rate_expiry(app);
            }
        });
    }

    fn ensure_background_recovery(&self, app: AppHandle, executor: DbExecutor) {
        if self.snapshot().state != "connected" {
            return;
        }
        let Some(client) = self.connected_client() else {
            return;
        };
        let Some(history_sync_events) = self
            .history_sync_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return;
        };
        let history = self.snapshot().history_sync;
        if history.phase == "initial_sync" && history.state != "interrupted" {
            return;
        }
        if should_resume_history_recovery(&history) {
            spawn_whatsapp_history_recovery(
                self.clone(),
                app,
                executor,
                client,
                history_sync_events,
            );
        } else if history.phase == "idle" && history.state == "completed" {
            spawn_whatsapp_reimport_worker(self.clone(), executor, client, history_sync_events);
        }
    }

    async fn transition(
        &self,
        app: &AppHandle,
        executor: &DbExecutor,
        state_name: &str,
    ) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.state = state_name.to_string();
            if state_name != "awaiting_qr" {
                state.qr_code = None;
                state.qr_expires_at = None;
            }
        }
        let state_name = state_name.to_string();
        executor
            .write(move |conn| {
                crate::core_ontology::whatsapp::set_session_state(conn, &state_name)?;
                Ok(String::new())
            })
            .await?;
        let _ = app.emit("whatsapp:status", self.snapshot());
        Ok(())
    }

    async fn connect(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        if self
            .connecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(self.snapshot());
        }
        let current_state = self.snapshot().state;
        let (active_bot, stale_bot) = {
            let mut bot = self.bot.lock().unwrap_or_else(|error| error.into_inner());
            match bot.as_ref() {
                Some(active) if active.is_running() && current_state != "revoked" => (true, None),
                Some(_) => (false, bot.take()),
                None => (false, None),
            }
        };
        if active_bot {
            self.connecting.store(false, Ordering::Release);
            self.ensure_background_recovery(app, executor);
            return Ok(self.snapshot());
        }
        if let Some(stale_bot) = stale_bot {
            stale_bot.shutdown().await;
        }
        if current_state == "revoked" {
            OntologyWhatsAppBackend::new(executor.clone())
                .clear_protocol_state()
                .await
                .map_err(|error| error.to_string())?;
        }
        if let Err(error) = self.transition(&app, &executor, "connecting").await {
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }

        let backend = Arc::new(OntologyWhatsAppBackend::new(executor.clone()));
        let qr_service = self.clone();
        let qr_app = app.clone();
        let qr_executor = executor.clone();
        let event_service = self.clone();
        let event_app = app.clone();
        let event_executor = executor.clone();
        let (history_sync_events, _) = tokio::sync::broadcast::channel(32);
        *self
            .history_sync_events
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(history_sync_events.clone());
        let history_sync_events_for_handler = history_sync_events.clone();
        let bot = Bot::builder()
            .with_backend_arc(backend)
            .with_device_props(whatsapp_pairing_device_props())
            .on_qr_code(move |code, timeout| {
                let service = qr_service.clone();
                let app = qr_app.clone();
                let executor = qr_executor.clone();
                async move {
                    {
                        let mut state = service.state.lock().unwrap_or_else(|error| error.into_inner());
                        state.state = "awaiting_qr".to_string();
                        state.qr_code = Some(code.clone());
                        state.qr_expires_at = Some(chrono::Utc::now() + chrono::Duration::from_std(timeout).unwrap_or_default());
                    }
                    let _ = service.transition(&app, &executor, "awaiting_qr").await;
                    let _ = app.emit("whatsapp:qr", service.snapshot());
                }
            })
            .on_event(move |event, client| {
                let service = event_service.clone();
                let app = event_app.clone();
                let executor = event_executor.clone();
                let history_sync_events_for_handler = history_sync_events_for_handler.clone();
                async move {
                    match &*event {
                        Event::PairSuccess(_) => {
                            crate::commands::log_backend(
                                "info",
                                "[whatsapp] device pairing succeeded; waiting for the paired socket to connect",
                            );
                            // PairSuccess is emitted before whatsapp-rust retires the
                            // pairing socket and reconnects with the newly paired
                            // device. Keep the UI in a transitional state here; profile
                            // queries must wait for Event::Connected on the new socket.
                            let _ = service.transition(&app, &executor, "reconnecting").await;
                        }
                        Event::Connected(_) => {
                            crate::commands::log_backend("info", "[whatsapp] client connection established");
                            let _ = service.transition(&app, &executor, "connected").await;
                            let history = service.snapshot().history_sync;
                            if should_resume_history_recovery(&history) {
                                spawn_whatsapp_history_recovery(
                                    service.clone(),
                                    app.clone(),
                                    executor.clone(),
                                    client.clone(),
                                    history_sync_events_for_handler.clone(),
                                );
                            } else if history.phase == "idle" && history.state == "completed" {
                                spawn_whatsapp_reimport_worker(
                                    service.clone(),
                                    executor.clone(),
                                    client.clone(),
                                    history_sync_events_for_handler.clone(),
                                );
                            }
                            if service
                                .profile_images_syncing
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                            {
                                let sync_service = service.clone();
                                let sync_executor = executor.clone();
                                let sync_client = client.clone();
                                tauri::async_runtime::spawn(async move {
                                    let result = async {
                                        let (identities, conversations) =
                                            pending_whatsapp_profile_images(&sync_executor).await?;
                                        sync_whatsapp_profile_images(
                                            &sync_executor,
                                            &sync_client,
                                            conversations,
                                            identities,
                                            true,
                                        )
                                        .await
                                    }
                                    .await;
                                    if let Err(error) = result {
                                        crate::commands::log_backend(
                                            "warn",
                                            &format!("[whatsapp] existing profile image backfill failed: {error}"),
                                        );
                                    }
                                    sync_service.profile_images_syncing.store(false, Ordering::Release);
                                });
                            }
                        }
                        Event::PairError(_) | Event::ConnectFailure(_) => {
                            crate::commands::log_backend("error", "[whatsapp] pairing or connection failed");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "A conexão caiu durante a importação; o histórico será retomado quando reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "error").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                            });
                        }
                        Event::Disconnected(_) => {
                            crate::commands::log_backend("warn", "[whatsapp] client disconnected; reconnecting");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "Conexão interrompida; o histórico será retomado automaticamente ao reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "reconnecting").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                            });
                        }
                        Event::LoggedOut(_) => {
                            crate::commands::log_backend("warn", "[whatsapp] linked device was logged out");
                            interrupt_history_sync_after_disconnect(
                                &service,
                                &app,
                                &executor,
                                "Sessão desconectada; o histórico será retomado após reconectar",
                            )
                            .await;
                            let _ = service.transition(&app, &executor, "revoked").await;
                            let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                request_id: None,
                                processed: true,
                                message_count: 0,
                                inserted_count: 0,
                                succeeded: false,
                            });
                        }
                        Event::HistorySync(history) => {
                            let provider_progress = history.progress();
                            let ack_history = history.clone();
                            let payload = history.clone();
                            let request_id = payload.peer_data_request_session_id().map(str::to_string);
                            if request_id.is_none() && !service.history_recovery_running.load(Ordering::Acquire) {
                                if service.snapshot().history_sync.phase != "initial_sync" {
                                    service.reset_history_rate_window(&app);
                                }
                                let mut snapshot = service.snapshot().history_sync;
                                if snapshot.phase != "initial_sync" {
                                    snapshot.phase = "initial_sync".into();
                                    snapshot.state = "processing".into();
                                }
                                snapshot.progress = provider_progress;
                                service.set_history_sync(snapshot.clone());
                                let _ = persist_history_sync(&executor, &snapshot).await;
                                let _ = app.emit("whatsapp:history-sync", snapshot);
                            }
                            crate::commands::log_backend(
                                "info",
                                &format!(
                                    "[whatsapp] history sync phase=notification request_id={} progress={}",
                                    request_id.as_deref().unwrap_or("live"),
                                    provider_progress
                                        .map_or_else(|| "unknown".to_string(), |value| format!("{value}%"))
                                ),
                            );
                            if let Some(request_id) = request_id.as_ref() {
                                let _ = history_sync_events_for_handler.send(HistorySyncPageResult {
                                    request_id: Some(request_id.clone()),
                                    processed: false,
                                    message_count: 0,
                                    inserted_count: 0,
                                    succeeded: true,
                                });
                            }
                            let history_service = service.clone();
                            let app = app.clone();
                            let executor = executor.clone();
                            let client = client.clone();
                            let history_sync_events = history_sync_events_for_handler.clone();
                            tauri::async_runtime::spawn(async move {
                                let _sync_guard = history_service.history_sync_lock.lock().await;
                                let reimport_page = request_id.is_some()
                                    && history_service.reimport_active.load(Ordering::Acquire);
                                let previous = history_service.snapshot().history_sync;
                                let (mut imported_count, mut total_count, mut media_failures_total) =
                                    if matches!(previous.state.as_str(), "processing" | "interrupted") {
                                        (previous.imported_count, previous.total_count, previous.media_failures)
                                    } else {
                                        (0, 0, 0)
                                    };
                                let recovery_active = history_service
                                    .history_recovery_running
                                    .load(Ordering::Acquire);
                                let mut reported_progress = if recovery_active {
                                    Some(progress_percent(imported_count, total_count))
                                } else {
                                    provider_progress
                                };
                                let imported_before = imported_count;
                                let known_total_before_page = total_count.max(imported_count);
                                if !reimport_page {
                                    history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                                        state: "processing".into(),
                                        phase: if request_id.is_none() { "initial_sync".into() } else { history_service.snapshot().history_sync.phase },
                                        progress: reported_progress,
                                        imported_count,
                                        total_count,
                                        media_failures: media_failures_total,
                                        ..history_service.snapshot().history_sync
                                    });
                                    let _ = persist_history_sync(&executor, &history_service.snapshot().history_sync).await;
                                    let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
                                }
                                let count_payload = payload.clone();
                                let chunk_total = match tauri::async_runtime::spawn_blocking(move || {
                                    count_history_messages(count_payload)
                                })
                                .await
                                {
                                    Ok(Ok(count)) => count,
                                    Ok(Err(error)) => {
                                        crate::commands::log_backend(
                                            "error",
                                            &format!("[whatsapp] could not count history messages: {error}"),
                                        );
                                        0
                                    }
                                    Err(error) => {
                                        crate::commands::log_backend(
                                            "error",
                                            &format!("[whatsapp] history counter task failed: {error}"),
                                        );
                                        0
                                    }
                                };
                                crate::commands::log_backend(
                                    "info",
                                    &format!(
                                        "[whatsapp] history sync phase=page_received request_id={} messages={chunk_total}",
                                        request_id.as_deref().unwrap_or("live")
                                    ),
                                );
                                total_count = known_total_before_page.saturating_add(chunk_total);
                                let count_local_progress = !reimport_page && (recovery_active || request_id.is_some());
                                reported_progress = if count_local_progress {
                                    Some(progress_percent(imported_count, total_count))
                                } else {
                                    provider_progress
                                };
                                if !reimport_page {
                                    history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                                        state: "processing".into(),
                                        phase: if request_id.is_none() { "initial_sync".into() } else if recovery_active { "conversation_recovery".into() } else { history_service.snapshot().history_sync.phase },
                                        progress: reported_progress,
                                        imported_count,
                                        total_count,
                                        media_failures: media_failures_total,
                                        ..history_service.snapshot().history_sync
                                    });
                                    let _ = persist_history_sync(&executor, &history_service.snapshot().history_sync).await;
                                    let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
                                }
                                let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
                                let parse_task = tauri::async_runtime::spawn_blocking(move || stream_history(payload, sender));
                                let mut persist_error = None;
                                while let Some((conversation, messages)) = receiver.recv().await {
                                    match persist_and_queue_whatsapp_batch(
                                        &executor,
                                        &client,
                                        vec![conversation],
                                        messages,
                                        Some((history_service.clone(), app.clone())),
                                        history_service.clone(),
                                    ).await {
                                        Ok((persisted, media_failures, confirmed_history_messages)) => {
                                            imported_count += persisted;
                                            media_failures_total += media_failures;
                                            if !reimport_page && should_record_history_rate(
                                                &history_service.snapshot().history_sync.phase,
                                                confirmed_history_messages,
                                            ) {
                                                history_service.record_history_rate(confirmed_history_messages, &app);
                                            }
                                            crate::commands::log_backend(
                                                "info",
                                                &format!(
                                                    "[whatsapp] history sync phase=messages_persisted request_id={} persisted={persisted} imported={imported_count}/{total_count}",
                                                    request_id.as_deref().unwrap_or("live")
                                                ),
                                            );
                                            reported_progress = if count_local_progress {
                                                Some(progress_percent(imported_count, total_count))
                                            } else {
                                                provider_progress
                                            };
                                            if !reimport_page {
                                history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                                                    state: "processing".into(),
                                                    phase: if request_id.is_none() {
                                                        "initial_sync".into()
                                                    } else {
                                                        history_service.snapshot().history_sync.phase
                                                    },
                                                    progress: reported_progress,
                                                    imported_count,
                                                    total_count,
                                                    media_failures: media_failures_total,
                                                    ..history_service.snapshot().history_sync
                                                });
                                                if request_id.is_some()
                                                    || imported_count % 100 < persisted
                                                    || imported_count == total_count
                                                {
                                                    let _ = persist_history_sync(&executor, &history_service.snapshot().history_sync).await;
                                                }
                                                let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
                                            }
                                        }
                                        Err(error) => {
                                            crate::commands::log_backend(
                                                "error",
                                                &format!(
                                                    "[whatsapp] history batch persistence failed after {imported_count}/{total_count} messages: {error}"
                                                ),
                                            );
                                            persist_error = Some("Falha ao persistir histórico do WhatsApp");
                                        }
                                    }
                                }
                                let parse_result = parse_task.await;
                                let source_persisted = persist_error.is_none()
                                    && matches!(parse_result, Ok(Ok(())));
                                let mut succeeded = source_persisted;
                                if source_persisted {
                                    match client
                                        .acknowledge_history_sync(ack_history.as_ref())
                                        .await
                                    {
                                        Ok(()) => crate::commands::log_backend(
                                            "info",
                                            &format!(
                                                "[whatsapp] history sync phase=acknowledged request_id={} after_source_persist",
                                                request_id.as_deref().unwrap_or("initial")
                                            ),
                                        ),
                                        Err(error) => {
                                            succeeded = false;
                                            crate::commands::log_backend(
                                                "error",
                                                &format!(
                                                    "[whatsapp] history sync could not acknowledge persisted batch request_id={}: {error}",
                                                    request_id.as_deref().unwrap_or("initial")
                                                ),
                                            );
                                        }
                                    }
                                } else if let Err(error) = client
                                    .reject_history_sync(ack_history.as_ref())
                                    .await
                                {
                                    crate::commands::log_backend(
                                        "error",
                                        &format!(
                                            "[whatsapp] history sync could not release failed batch without receipt request_id={}: {error}",
                                            request_id.as_deref().unwrap_or("initial")
                                        ),
                                    );
                                }
                                if !client.is_connected() {
                                    succeeded = false;
                                }
                                if !reimport_page {
                                    match whatsapp_history_message_count(&executor).await {
                                        Ok(persisted_history_count) => {
                                            imported_count = imported_count.max(persisted_history_count);
                                        }
                                        Err(error) => {
                                            succeeded = false;
                                            crate::commands::log_backend(
                                                "error",
                                                &format!("[whatsapp] could not reconcile persisted history count: {error}"),
                                            );
                                        }
                                    }
                                }
                                if request_id.is_some() {
                                    total_count = history_total_after_page(
                                        known_total_before_page,
                                        imported_before,
                                        imported_count.saturating_sub(imported_before),
                                    );
                                }
                                total_count = total_count.max(imported_count);
                                if count_local_progress {
                                    reported_progress = Some(progress_percent(imported_count, total_count));
                                }
                                let state = if !client.is_connected() {
                                    "interrupted"
                                } else if !succeeded {
                                    "error"
                                } else if request_id.is_some()
                                    || history_service
                                        .history_recovery_running
                                        .load(Ordering::Acquire)
                                {
                                    "processing"
                                } else if provider_progress.is_some_and(|value| value < 100) {
                                    "processing"
                                } else {
                                    "completed"
                                };
                                if !reimport_page {
                                    let initial_sync_complete = initial_sync_terminal(
                                        request_id.as_deref(),
                                        provider_progress,
                                        succeeded,
                                    );
                                    let previous_snapshot = history_service.snapshot().history_sync;
                                    history_service.set_history_sync(WhatsAppHistorySyncSnapshot {
                                        state: if initial_sync_complete { "processing" } else { state }.into(),
                                        phase: if initial_sync_complete {
                                            "conversation_recovery".into()
                                        } else if request_id.is_none() {
                                            "initial_sync".into()
                                        } else if history_service.history_recovery_running.load(Ordering::Acquire) {
                                            "conversation_recovery".into()
                                        } else {
                                            history_service.snapshot().history_sync.phase
                                        },
                                        progress: reported_progress,
                                        imported_count,
                                        total_count,
                                        media_failures: media_failures_total,
                                        messages_per_minute: if initial_sync_complete {
                                            None
                                        } else {
                                            previous_snapshot.messages_per_minute
                                        },
                                        rate_window_seconds: HISTORY_RATE_WINDOW.as_secs(),
                                        rate_status: if initial_sync_complete {
                                            "idle".into()
                                        } else {
                                            previous_snapshot.rate_status
                                        },
                                        active_conversation_label: if initial_sync_complete {
                                            None
                                        } else {
                                            previous_snapshot.active_conversation_label
                                        },
                                    });
                                    let current = history_service.snapshot().history_sync;
                                    crate::commands::log_backend(
                                        if current.state == "completed" { "info" } else { "warn" },
                                        &format!(
                                            "[whatsapp] history sync phase=page_completed state={} sync_phase={} request_id={} imported={imported_count}/{total_count}",
                                            current.state,
                                            current.phase,
                                            request_id.as_deref().unwrap_or("live")
                                        ),
                                    );
                                    let _ = persist_history_sync(&executor, &history_service.snapshot().history_sync).await;
                                    let _ = app.emit("whatsapp:history-sync", history_service.snapshot().history_sync);
                                    if initial_sync_complete {
                                        spawn_whatsapp_history_recovery(
                                            history_service.clone(),
                                            app.clone(),
                                            executor.clone(),
                                            client.clone(),
                                            history_sync_events.clone(),
                                        );
                                    }
                                }
                                if request_id.is_some() {
                                    let _ = history_sync_events.send(HistorySyncPageResult {
                                        request_id,
                                        processed: true,
                                        message_count: chunk_total,
                                        inserted_count: imported_count.saturating_sub(imported_before),
                                        succeeded,
                                    });
                                }
                            });
                        }
                        Event::Messages(batch) => {
                            let messages = batch.iter().filter_map(normalize_live_message).collect::<Vec<_>>();
                            let app = app.clone();
                            let executor = executor.clone();
                            let client = client.clone();
                            tauri::async_runtime::spawn(async move {
                                match persist_and_queue_whatsapp_batch(
                                    &executor,
                                    &client,
                                    Vec::new(),
                                    messages,
                                    None,
                                    service.clone(),
                                ).await {
                                    Ok((persisted, media_failures, _)) if persisted > 0 => {
                                        let _ = app.emit("whatsapp:messages-imported", serde_json::json!({ "persisted": persisted, "mediaFailures": media_failures, "source": "live" }));
                                    }
                                    Ok(_) => {}
                                    Err(_) => {
                                        let _ = app.emit("whatsapp:status", serde_json::json!({ "state": "error" }));
                                    }
                                }
                            });
                        }
                        _ => {}
                    }
                }
            })
            .build().await.map_err(|_| "Não foi possível preparar o cliente WhatsApp Web".to_string());

        let bot = match bot {
            Ok(bot) => bot,
            Err(error) => {
                self.connecting.store(false, Ordering::Release);
                let _ = self.transition(&app, &executor, "error").await;
                return Err(error);
            }
        };
        let handle = bot.spawn();
        let client = handle.client();
        let (finished_tx, finished_rx) = tokio::sync::watch::channel(false);
        *self.bot.lock().unwrap_or_else(|error| error.into_inner()) = Some(ActiveBot {
            client,
            finished: finished_rx,
        });
        let monitor_service = self.clone();
        let monitor_app = app.clone();
        let monitor_executor = executor.clone();
        tauri::async_runtime::spawn(async move {
            handle.await;
            let _ = finished_tx.send(true);
            let current_state = monitor_service.snapshot().state;
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] client task ended while session state was {current_state}"),
            );
            if is_stale_transient_session_state(Some(&current_state))
                && !monitor_service.connecting.load(Ordering::Acquire)
            {
                if let Err(error) = monitor_service
                    .transition(&monitor_app, &monitor_executor, "error")
                    .await
                {
                    crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] could not persist client task failure: {error}"),
                    );
                }
            }
        });
        self.connecting.store(false, Ordering::Release);
        Ok(self.snapshot())
    }

    async fn disconnect(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        self.connecting.store(true, Ordering::Release);
        let active_bot = self
            .bot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(active_bot) = active_bot {
            active_bot.shutdown().await;
        }
        let result = OntologyWhatsAppBackend::new(executor.clone())
            .clear_protocol_state()
            .await
            .map_err(|error| error.to_string());
        if let Err(error) = result {
            self.connecting.store(false, Ordering::Release);
            return Err(error);
        }
        let transition_result = self.transition(&app, &executor, "disconnected").await;
        self.connecting.store(false, Ordering::Release);
        transition_result?;
        Ok(self.snapshot())
    }

    async fn regenerate_qr(
        &self,
        app: AppHandle,
        executor: DbExecutor,
    ) -> Result<WhatsAppSessionSnapshot, String> {
        if self.snapshot().state != "awaiting_qr" {
            return self.connect(app, executor).await;
        }
        if self
            .connecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(self.snapshot());
        }
        let active_bot = self
            .bot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(active_bot) = active_bot {
            active_bot.shutdown().await;
        }
        self.transition(&app, &executor, "disconnected").await?;
        self.connecting.store(false, Ordering::Release);
        self.connect(app, executor).await
    }
}

fn spawn_whatsapp_history_recovery(
    service: WhatsAppService,
    app: AppHandle,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if service
        .history_recovery_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let _recovery_reset =
            WhatsAppHistoryRecoveryReset(service.history_recovery_running.clone());
        let result = async {
            let mut snapshot = service.snapshot().history_sync;
            if !should_resume_history_recovery(&snapshot) {
                return Ok::<(), String>(());
            }

            snapshot.state = "processing".into();
            snapshot.phase = "conversation_recovery".into();
            snapshot.active_conversation_label = None;
            snapshot.progress = Some(progress_percent(snapshot.imported_count, snapshot.total_count));
            service.set_history_sync(snapshot.clone());
            service.reset_history_rate_window(&app);
            snapshot = service.snapshot().history_sync;
            persist_history_sync(&executor, &snapshot).await?;
            let _ = app.emit("whatsapp:history-sync", snapshot);

            let mut points = whatsapp_history_recovery_points(&executor).await?;
            if points.is_empty() {
                let coverage = whatsapp_history_coverage_summary(&executor).await?;
                let mut snapshot = service.snapshot().history_sync;
                let recovery_complete = history_recovery_is_complete(&snapshot, coverage);
                snapshot.state = if recovery_complete {
                    "completed"
                } else {
                    "incomplete"
                }
                .into();
                snapshot.phase = if recovery_complete {
                    "idle".into()
                } else {
                    "conversation_recovery".into()
                };
                snapshot.progress = None;
                service.set_history_sync(snapshot.clone());
                persist_history_sync(&executor, &snapshot).await?;
                let _ = app.emit("whatsapp:history-sync", snapshot);
                crate::commands::log_backend(
                    if recovery_complete { "info" } else { "warn" },
                    &format!(
                        "[whatsapp] history recovery has no more requestable chats; coverage discovered={} exhausted={} no_access={} pending_with_anchor={} pending_without_anchor={} complete={}",
                        coverage.discovered,
                        coverage.exhausted,
                        coverage.no_access,
                        coverage.pending_with_anchor,
                        coverage.pending_without_anchor,
                        recovery_complete
                    ),
                );
                return Ok(());
            }

            let mut unanswered_history_page = false;
            for initial_point in points.drain(..) {
                loop {
                    let Some(point) = whatsapp_history_recovery_points(&executor)
                        .await?
                        .into_iter()
                        .find(|candidate| candidate.conversation_key == initial_point.conversation_key)
                    else {
                        break;
                    };
                    let mut progress = service.snapshot().history_sync;
                    progress.active_conversation_label = Some(point.conversation_name.clone());
                    service.set_history_sync(progress.clone());
                    let _ = app.emit("whatsapp:history-sync", progress);
                    let jid = Jid::from_str(&point.conversation_key)
                        .map_err(|error| format!("Identificador de conversa inválido: {error}"))?;
                    let mut responses = history_sync_events.subscribe();
                    let request_id = client
                        .fetch_message_history(
                            &jid,
                            &point.oldest_message_id,
                            point.oldest_message_from_me,
                            point.oldest_message_timestamp_ms,
                            HISTORY_RECOVERY_PAGE_SIZE,
                        )
                        .await
                        .map_err(|error| format!("Falha ao solicitar histórico anterior: {error}"))?;
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] history recovery phase=requested request_id={} conversation={} anchor_timestamp_ms={}",
                            request_id,
                            point.conversation_key,
                            point.oldest_message_timestamp_ms
                        ),
                    );

                    let response_received = tokio::time::timeout(
                        HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT,
                        async {
                            loop {
                                match responses.recv().await {
                                    Ok(response)
                                        if response.request_id.as_deref()
                                            == Some(request_id.as_str()) =>
                                    {
                                        break Ok(response);
                                    }
                                    Ok(response)
                                        if response.request_id.is_none() && !response.succeeded =>
                                    {
                                        break Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.to_string());
                                    }
                                    Ok(_) => {}
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                        break Err(format!(
                                            "A retomada perdeu {skipped} notificações de histórico"
                                        ));
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                        break Err("O canal de eventos do histórico foi encerrado".into());
                                    }
                                }
                            }
                        },
                    )
                    .await;
                    let response_received = match response_received {
                        Err(_) => {
                            unanswered_history_page = true;
                            crate::commands::log_backend(
                                "warn",
                                &format!(
                                    "[whatsapp] no history page response for conversation {}; continuing with other conversations",
                                    point.conversation_key
                                ),
                            );
                            break;
                        }
                        Ok(Err(error)) => return Err(error),
                        Ok(Ok(response)) => response,
                    };
                    let response = if response_received.processed {
                        response_received
                    } else {
                        loop {
                            match responses.recv().await {
                                Ok(response)
                                    if response.request_id.as_deref()
                                        == Some(request_id.as_str())
                                        && response.processed =>
                                {
                                    break response;
                                }
                                Ok(response)
                                    if response.request_id.is_none() && !response.succeeded =>
                                {
                                    return Err(HISTORY_RECOVERY_DISCONNECTED_ERROR.into());
                                }
                                Ok(_) => {}
                                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                    return Err(format!(
                                        "A retomada perdeu {skipped} notificações de histórico"
                                    ));
                                }
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                    return Err("O canal de eventos do histórico foi encerrado".into());
                                }
                            }
                        }
                    };
                    if !response.succeeded {
                        return Err("O WhatsApp não conseguiu fornecer a página de histórico solicitada".into());
                    }
                    crate::commands::log_backend(
                        "info",
                        &format!(
                            "[whatsapp] history recovery phase=page_received request_id={} messages={} inserted={}",
                            request_id,
                            response.message_count,
                            response.inserted_count
                        ),
                    );
                    if response.message_count == 0 {
                        break;
                    }
                    let next_point = whatsapp_history_recovery_points(&executor)
                        .await?
                        .into_iter()
                        .find(|candidate| candidate.conversation_key == point.conversation_key);
                    let Some(next_point) = next_point else {
                        break;
                    };
                    let advanced = next_point.oldest_message_timestamp_ms < point.oldest_message_timestamp_ms
                        || (next_point.oldest_message_timestamp_ms == point.oldest_message_timestamp_ms
                            && next_point.oldest_message_id != point.oldest_message_id);
                    if !advanced {
                        break;
                    }
                }
            }

            let mut final_snapshot = service.snapshot().history_sync;
            if unanswered_history_page {
                return Err(HISTORY_RECOVERY_NO_RESPONSE_ERROR.into());
            }
            let coverage = whatsapp_history_coverage_summary(&executor).await?;
            let recovery_complete = history_recovery_is_complete(&final_snapshot, coverage);
            final_snapshot.state = if recovery_complete {
                "completed"
            } else {
                "incomplete"
            }
            .into();
            final_snapshot.phase = if recovery_complete {
                "idle".into()
            } else {
                "conversation_recovery".into()
            };
            final_snapshot.progress = None;
            final_snapshot.active_conversation_label = None;
            service.set_history_sync(final_snapshot.clone());
            persist_history_sync(&executor, &final_snapshot).await?;
            let _ = app.emit("whatsapp:history-sync", final_snapshot.clone());
            crate::commands::log_backend(
                "info",
                &format!(
                    "[whatsapp] history recovery pass finished; {} unique messages are persisted; coverage discovered={} exhausted={} no_access={} pending_with_anchor={} pending_without_anchor={} complete={}",
                    final_snapshot.imported_count,
                    coverage.discovered,
                    coverage.exhausted,
                    coverage.no_access,
                    coverage.pending_with_anchor,
                    coverage.pending_without_anchor,
                    recovery_complete
                ),
            );
            Ok::<(), String>(())
        }
        .await;

        let error_text = result.as_ref().err().map(String::as_str);
        let retry_automatically =
            should_retry_history_recovery_after_error(error_text, &service.snapshot().state);
        let retry_after_no_response = error_text == Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR);
        if let Err(error) = result {
            let mut snapshot = service.snapshot().history_sync;
            snapshot.active_conversation_label = None;
            snapshot.state = if retry_automatically {
                "interrupted".into()
            } else {
                "error".into()
            };
            service.set_history_sync(snapshot.clone());
            let _ = persist_history_sync(&executor, &snapshot).await;
            let _ = app.emit("whatsapp:history-sync", snapshot);
            crate::commands::log_backend(
                if retry_automatically { "warn" } else { "error" },
                &format!("[whatsapp] automatic history recovery failed: {error}"),
            );
        }
        drop(_recovery_reset);

        // A reconnect can arrive while the failed recovery is still persisting its
        // terminal state. In that ordering the Connected handler sees the guard set
        // and skips recovery, so retry once the previous attempt has fully released it.
        if retry_automatically && service.snapshot().state == "connected" {
            if retry_after_no_response {
                tokio::time::sleep(HISTORY_RECOVERY_RETRY_DELAY).await;
            }
            if service.snapshot().state == "connected"
                && should_resume_history_recovery(&service.snapshot().history_sync)
            {
                spawn_whatsapp_history_recovery(
                    service,
                    app,
                    executor,
                    client,
                    history_sync_events,
                );
            }
        } else if service.snapshot().state == "connected" {
            spawn_whatsapp_reimport_worker(service, executor, client, history_sync_events);
        }
    });
}

fn spawn_whatsapp_reimport_worker(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if matches!(
        service.snapshot().history_sync.phase.as_str(),
        "initial_sync" | "conversation_recovery"
    ) {
        return;
    }
    if service
        .reimport_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let mut excluded_targets = std::collections::HashSet::new();
        loop {
            if !client.is_connected() {
                break;
            }
            let points =
                match whatsapp_reimport_points(&executor, excluded_targets.clone(), None).await {
                    Ok(points) => points,
                    Err(error) => {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] could not load durable reimport queue: {error}"),
                        );
                        break;
                    }
                };
            if points.is_empty() {
                break;
            }
            let mut transient_failure = false;
            for point in points {
                if point.media_pending {
                    match retry_stored_whatsapp_media(
                        &executor,
                        &client,
                        point.target_message_iri.clone(),
                    )
                    .await
                    {
                        Ok(true) => {
                            excluded_targets.insert(point.target_message_iri);
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            crate::commands::log_backend(
                                "warn",
                                &format!("[whatsapp] raw media retry failed; item remains queued: {error}"),
                            );
                            excluded_targets.insert(point.target_message_iri);
                            transient_failure = true;
                            break;
                        }
                    }
                }
                if point.anchor_message_id.is_none()
                    || point.anchor_from_me.is_none()
                    || point.anchor_timestamp_ms.is_none()
                {
                    if point.content_pending {
                        if let Err(error) = set_whatsapp_extraction_status(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_no_newer_anchor",
                        )
                        .await
                        {
                            crate::commands::log_backend(
                                "error",
                                &format!("[whatsapp] could not record unavailable message reimport: {error}"),
                            );
                        }
                    }
                    if point.media_pending {
                        let _ = set_whatsapp_media_status_by_iri(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_no_newer_anchor",
                        )
                        .await;
                    }
                    excluded_targets.insert(point.target_message_iri);
                    continue;
                }
                let jid = match Jid::from_str(&point.conversation_key) {
                    Ok(jid) => jid,
                    Err(error) => {
                        set_whatsapp_extraction_status(
                            &executor,
                            point.target_message_iri.clone(),
                            "unavailable_invalid_conversation",
                        )
                        .await
                        .ok();
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] invalid conversation in reimport queue: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        continue;
                    }
                };
                let mut responses = history_sync_events.subscribe();
                if point.media_pending {
                    if let Err(error) =
                        prepare_whatsapp_media_reimport(&executor, point.target_message_iri.clone())
                            .await
                    {
                        crate::commands::log_backend(
                            "error",
                            &format!("[whatsapp] could not mark media reimport attempt: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                }
                service.reimport_active.store(true, Ordering::Release);
                let request_id = client
                    .fetch_message_history(
                        &jid,
                        point.anchor_message_id.as_deref().unwrap_or_default(),
                        point.anchor_from_me.unwrap_or_default(),
                        point.anchor_timestamp_ms.unwrap_or_default(),
                        25,
                    )
                    .await;
                let request_id = match request_id {
                    Ok(request_id) => request_id,
                    Err(error) => {
                        service.reimport_active.store(false, Ordering::Release);
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] durable message reimport request failed: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                };
                crate::commands::log_backend(
                    "info",
                    &format!(
                        "[whatsapp] requested history page to repair incomplete message {}",
                        point.target_message_iri
                    ),
                );
                let page = tokio::time::timeout(HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT, async {
                    loop {
                        match responses.recv().await {
                            Ok(response)
                                if response.request_id.as_deref() == Some(request_id.as_str())
                                    && response.processed =>
                            {
                                break Ok(response);
                            }
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                break Err(format!(
                                    "reimport page stream lagged by {skipped} events"
                                ));
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                break Err("reimport page stream closed".into());
                            }
                        }
                    }
                })
                .await;
                service.reimport_active.store(false, Ordering::Release);
                match page {
                    Ok(Ok(response)) if response.succeeded => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        let (content_pending, media_pending) = whatsapp_reimport_target_state(
                            &executor,
                            point.target_message_iri.clone(),
                        )
                        .await
                        .unwrap_or((true, false));
                        if content_pending {
                            let _ = set_whatsapp_extraction_status(
                                &executor,
                                point.target_message_iri.clone(),
                                "unavailable_not_returned_by_history",
                            )
                            .await;
                        }
                        if content_pending || media_pending {
                            excluded_targets.insert(point.target_message_iri);
                        }
                    }
                    Ok(Ok(_)) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        excluded_targets.insert(point.target_message_iri);
                    }
                    Ok(Err(error)) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            &format!("[whatsapp] message reimport page failed: {error}"),
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                    Err(_) => {
                        if point.media_pending {
                            let _ = settle_whatsapp_media_reimport_page(
                                &executor,
                                point.target_message_iri.clone(),
                            )
                            .await;
                        }
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] no response to message reimport page; item remains queued",
                        );
                        excluded_targets.insert(point.target_message_iri);
                        transient_failure = true;
                        break;
                    }
                }
                tokio::task::yield_now().await;
            }
            if transient_failure {
                break;
            }
        }
        service.reimport_active.store(false, Ordering::Release);
        service.reimport_running.store(false, Ordering::Release);
        if service.snapshot().state == "connected" {
            crate::commands::log_backend(
                "info",
                "[whatsapp] reimport pass finished; retryable items wait for a new connection or targeted history page",
            );
            schedule_whatsapp_media_retry(service, executor, client, history_sync_events);
        }
    });
}

fn schedule_whatsapp_media_retry(
    service: WhatsAppService,
    executor: DbExecutor,
    client: Arc<whatsapp_rust::Client>,
    history_sync_events: tokio::sync::broadcast::Sender<HistorySyncPageResult>,
) {
    if matches!(
        service.snapshot().history_sync.phase.as_str(),
        "initial_sync" | "conversation_recovery"
    ) {
        return;
    }
    if service
        .media_retry_scheduler_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let delay = match whatsapp_next_media_retry_delay(&executor).await {
            Ok(Some(delay)) => delay,
            Ok(None) => {
                service
                    .media_retry_scheduler_running
                    .store(false, Ordering::Release);
                return;
            }
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!("[whatsapp] could not schedule durable media retry: {error}"),
                );
                service
                    .media_retry_scheduler_running
                    .store(false, Ordering::Release);
                return;
            }
        };
        tokio::time::sleep(delay).await;
        service
            .media_retry_scheduler_running
            .store(false, Ordering::Release);
        if service.snapshot().state == "connected"
            && client.is_connected()
            && !service.history_recovery_running.load(Ordering::Acquire)
            && !matches!(
                service.snapshot().history_sync.phase.as_str(),
                "initial_sync" | "conversation_recovery"
            )
        {
            spawn_whatsapp_reimport_worker(service, executor, client, history_sync_events);
        }
    });
}

fn progress_percent(imported: usize, total: usize) -> u32 {
    if total == 0 {
        0
    } else {
        ((imported.saturating_mul(100) / total).min(100)) as u32
    }
}

fn history_total_after_page(
    known_total: usize,
    imported_before_page: usize,
    newly_imported: usize,
) -> usize {
    known_total
        .max(imported_before_page)
        .saturating_add(newly_imported)
}

fn should_retry_history_recovery_after_error(error: Option<&str>, connection_state: &str) -> bool {
    matches!(
        error,
        Some(HISTORY_RECOVERY_DISCONNECTED_ERROR) | Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR)
    ) && connection_state == "connected"
}

fn should_resume_history_recovery(snapshot: &WhatsAppHistorySyncSnapshot) -> bool {
    (snapshot.phase == "conversation_recovery"
        && matches!(
            snapshot.state.as_str(),
            "processing" | "interrupted" | "error"
        ))
        || (snapshot.phase == "initial_sync" && snapshot.state == "interrupted")
}

fn history_recovery_is_complete(
    snapshot: &WhatsAppHistorySyncSnapshot,
    coverage: WhatsAppHistoryCoverageSummary,
) -> bool {
    coverage.is_complete()
        && (snapshot.total_count == 0 || snapshot.imported_count >= snapshot.total_count)
}

fn initial_sync_terminal(
    request_id: Option<&str>,
    provider_progress: Option<u32>,
    page_persisted: bool,
) -> bool {
    request_id.is_none()
        && provider_progress.is_some_and(|progress| progress >= 100)
        && page_persisted
}

fn is_history_rate_phase(phase: &str) -> bool {
    matches!(phase, "initial_sync" | "conversation_recovery")
}

fn confirmed_history_message_count<'a>(origins: impl Iterator<Item = &'a str>) -> usize {
    origins.filter(|origin| *origin == "history").count()
}

fn should_record_history_rate(phase: &str, confirmed_history_messages: usize) -> bool {
    is_history_rate_phase(phase) && confirmed_history_messages > 0
}

fn history_rate_reading(
    rate: &HistoryRateWindow,
    now: Instant,
    active: bool,
) -> (Option<u64>, &'static str) {
    if !active {
        return (None, "idle");
    }
    let Some(started_at) = rate.started_at else {
        return (None, "searching");
    };
    let has_recent_sample = rate.confirmed_history_messages.iter().any(|(at, _)| {
        now.checked_duration_since(*at)
            .is_some_and(|age| age < HISTORY_RATE_WINDOW)
    });
    if !has_recent_sample {
        return (None, "searching");
    }
    if now.duration_since(started_at) < HISTORY_RATE_WINDOW {
        return (None, "calculating");
    }
    let messages_per_minute = rate
        .confirmed_history_messages
        .iter()
        .filter_map(|(at, count)| {
            now.checked_duration_since(*at)
                .filter(|age| *age < HISTORY_RATE_WINDOW)
                .map(|_| *count as u64)
        })
        .sum();
    (Some(messages_per_minute), "available")
}

fn mark_history_sync_interrupted(snapshot: &mut WhatsAppHistorySyncSnapshot) -> bool {
    if snapshot.state != "processing" {
        return false;
    }
    snapshot.state = "interrupted".into();
    true
}

async fn interrupt_history_sync_after_disconnect(
    service: &WhatsAppService,
    app: &AppHandle,
    executor: &DbExecutor,
    detail: &str,
) {
    let mut snapshot = service.snapshot().history_sync;
    if !mark_history_sync_interrupted(&mut snapshot) {
        return;
    }
    service.set_history_sync(snapshot.clone());
    if let Err(error) = persist_history_sync(executor, &snapshot).await {
        crate::commands::log_backend(
            "error",
            &format!("[whatsapp] could not persist interrupted history state: {error}"),
        );
    }
    let _ = app.emit("whatsapp:history-sync", snapshot);
    crate::commands::log_backend("warn", &format!("[whatsapp] {detail}"));
}

async fn persist_history_sync(
    executor: &DbExecutor,
    snapshot: &WhatsAppHistorySyncSnapshot,
) -> Result<(), String> {
    let state = snapshot.state.clone();
    let phase = snapshot.phase.clone();
    let progress = snapshot.progress;
    let imported_count = snapshot.imported_count;
    let total_count = snapshot.total_count;
    let media_failures = snapshot.media_failures;
    executor
        .write(move |conn| {
            crate::core_ontology::whatsapp::set_history_sync_snapshot(
                conn,
                &state,
                &phase,
                progress,
                imported_count,
                total_count,
                media_failures,
            )?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[tauri::command]
pub async fn whatsapp__get_status(
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    service.refresh_history_rate();
    let service_snapshot = service.snapshot();
    let media_recovery = executor
        .read(|conn| {
            let statuses = crate::owl::count_literal_values_by_predicate(
                conn,
                "foundation:whatsappMessageMediaStatus",
            )
            .map_err(|error| error.to_string())?;
            let pending_count = statuses
                .iter()
                .filter(|(status, _)| {
                    *status == "pending_download" || status.starts_with("retry_pending")
                })
                .map(|(_, count)| count)
                .sum();
            let in_flight_count = statuses
                .get("media_attempting")
                .copied()
                .unwrap_or_default();
            let terminal_count = statuses
                .iter()
                .filter(|(status, _)| {
                    status.starts_with("unavailable") || status.starts_with("unsupported")
                })
                .map(|(_, count)| count)
                .sum();
            let downloaded_count = statuses.get("downloaded").copied().unwrap_or_default();
            let attempt_count = crate::owl::sum_integer_values_by_predicate(
                conn,
                "foundation:whatsappMessageMediaRetryAttempts",
            )
            .map_err(|error| error.to_string())?
            .max(0) as usize;
            Ok(WhatsAppMediaRecoverySnapshot {
                attempt_count,
                in_flight_count,
                pending_count,
                terminal_count,
                downloaded_count,
            })
        })
        .await?;
    let mut response = serde_json::to_value(service_snapshot).map_err(|error| error.to_string())?;
    response["mediaRecovery"] =
        serde_json::to_value(media_recovery).map_err(|error| error.to_string())?;
    serde_json::to_string(&response).map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__reimport_message(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
    message_iri: String,
) -> Result<String, String> {
    let service = service.inner().clone();
    if service.history_recovery_running.load(Ordering::Acquire) {
        return Err(
            "A recuperação do histórico está em andamento; a mensagem permanece na fila.".into(),
        );
    }
    if service
        .reimport_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("A recuperação de mensagens incompletas já está em andamento.".into());
    }
    let _reset = WhatsAppReimportReset {
        running: service.reimport_running.clone(),
        active: service.reimport_active.clone(),
    };
    let Some(client) = service.connected_client() else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("A sessão do WhatsApp não está conectada.".into());
    };
    let Some(history_sync_events) = service
        .history_sync_events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("O canal de histórico do WhatsApp ainda não está pronto.".into());
    };
    let executor = executor.inner().clone();
    let points = match whatsapp_reimport_points(
        &executor,
        std::collections::HashSet::new(),
        Some(message_iri.clone()),
    )
    .await
    {
        Ok(points) => points,
        Err(error) => {
            service.reimport_running.store(false, Ordering::Release);
            return Err(error);
        }
    };
    let Some(point) = points
        .into_iter()
        .find(|point| point.target_message_iri == message_iri)
    else {
        service.reimport_running.store(false, Ordering::Release);
        return Err("A mensagem não está pendente de reimportação.".into());
    };
    if point.anchor_message_id.is_none()
        || point.anchor_from_me.is_none()
        || point.anchor_timestamp_ms.is_none()
    {
        service.reimport_running.store(false, Ordering::Release);
        return Ok(serde_json::json!({
            "state": "pending_no_newer_anchor",
            "messageIri": point.target_message_iri,
            "detail": "O histórico por páginas só busca mensagens anteriores; ainda não existe uma âncora mais nova para esta mensagem."
        })
        .to_string());
    }
    let jid = Jid::from_str(&point.conversation_key).map_err(|error| error.to_string())?;
    let mut responses = history_sync_events.subscribe();
    if point.media_pending {
        prepare_whatsapp_media_reimport(&executor, point.target_message_iri.clone()).await?;
    }
    service.reimport_active.store(true, Ordering::Release);
    let request_id = match client
        .fetch_message_history(
            &jid,
            point.anchor_message_id.as_deref().unwrap_or_default(),
            point.anchor_from_me.unwrap_or_default(),
            point.anchor_timestamp_ms.unwrap_or_default(),
            25,
        )
        .await
    {
        Ok(request_id) => request_id,
        Err(error) => {
            service.reimport_active.store(false, Ordering::Release);
            service.reimport_running.store(false, Ordering::Release);
            if point.media_pending {
                let _ = settle_whatsapp_media_reimport_page(
                    &executor,
                    point.target_message_iri.clone(),
                )
                .await;
            }
            return Err(format!(
                "Não foi possível solicitar a página do histórico: {error}"
            ));
        }
    };
    let page = tokio::time::timeout(HISTORY_RECOVERY_PAGE_RESPONSE_TIMEOUT, async {
        loop {
            match responses.recv().await {
                Ok(response)
                    if response.request_id.as_deref() == Some(request_id.as_str())
                        && response.processed =>
                {
                    break Ok(response);
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    break Err(format!("o canal perdeu {skipped} eventos de histórico"));
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break Err("o canal de eventos do histórico foi encerrado".into());
                }
            }
        }
    })
    .await;
    service.reimport_active.store(false, Ordering::Release);
    service.reimport_running.store(false, Ordering::Release);
    if point.media_pending {
        settle_whatsapp_media_reimport_page(&executor, point.target_message_iri.clone()).await?;
    }
    let response = match page {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            return Ok(serde_json::json!({
                "state": "retry_pending_no_response",
                "messageIri": point.target_message_iri
            })
            .to_string())
        }
    };
    if !response.succeeded {
        return Ok(serde_json::json!({
            "state": "retry_pending_page_failed",
            "messageIri": point.target_message_iri
        })
        .to_string());
    }
    let (content_pending, media_pending) =
        whatsapp_reimport_target_state(&executor, point.target_message_iri.clone()).await?;
    if content_pending {
        set_whatsapp_extraction_status(
            &executor,
            point.target_message_iri.clone(),
            "unavailable_not_returned_by_history",
        )
        .await?;
    }
    let state = if content_pending {
        "unavailable_not_returned_by_history"
    } else if media_pending {
        "retry_pending_media"
    } else {
        "reimported"
    };
    let result = serde_json::json!({
        "state": state,
        "messageIri": point.target_message_iri,
        "messagesInPage": response.message_count,
        "newMessages": response.inserted_count
    });
    let _ = app;
    Ok(result.to_string())
}

#[tauri::command]
pub async fn whatsapp__get_saved_message_count(
    executor: State<'_, DbExecutor>,
) -> Result<usize, String> {
    executor
        .read(|conn| {
            crate::owl::Class::get_instances(conn, "foundation:WhatsAppMessage")
                .map(|messages| messages.len())
                .map_err(|error| error.to_string())
        })
        .await
}

/// Rechecks existing WhatsApp profile images using the already paired client.
/// It never creates a QR session and runs outside the UI request after returning.
#[tauri::command]
pub async fn whatsapp__repair_profile_images(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let service = service.inner().clone();
    let Some(client) = service.connected_client() else {
        return Err("Conecte o WhatsApp antes de reparar as fotos de perfil.".into());
    };
    if service
        .profile_images_syncing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return serde_json::to_string(&WhatsAppProfileImageBackfillEvent {
            state: "running".into(),
            candidate_groups: 0,
            candidate_identities: 0,
            result: None,
            detail: Some("A verificação das fotos já está em andamento.".into()),
        })
        .map_err(|error| error.to_string());
    }

    let executor = executor.inner().clone();
    let (identities, conversations) = match pending_whatsapp_profile_images(&executor).await {
        Ok(pending) => pending,
        Err(error) => {
            service
                .profile_images_syncing
                .store(false, Ordering::Release);
            return Err(error);
        }
    };
    let event = WhatsAppProfileImageBackfillEvent {
        state: "running".into(),
        candidate_groups: conversations.len(),
        candidate_identities: identities.len(),
        result: None,
        detail: Some("Verificando fotos de perfil já importadas.".into()),
    };
    let _ = app.emit("whatsapp:profile-image-backfill", &event);

    let task_app = app.clone();
    let reset = ProfileImageSyncReset(service.profile_images_syncing.clone());
    tauri::async_runtime::spawn(async move {
        let _reset = reset;
        let result =
            sync_whatsapp_profile_images(&executor, &client, conversations, identities, true).await;
        let event = match result {
            Ok(result) => WhatsAppProfileImageBackfillEvent {
                state: result.state.clone(),
                candidate_groups: result.groups_requested,
                candidate_identities: result.people_requested,
                result: Some(result),
                detail: Some("Verificação das fotos de perfil concluída.".into()),
            },
            Err(error) => WhatsAppProfileImageBackfillEvent {
                state: "failed".into(),
                candidate_groups: 0,
                candidate_identities: 0,
                result: None,
                detail: Some(error),
            },
        };
        let _ = task_app.emit("whatsapp:profile-image-backfill", &event);
    });

    serde_json::to_string(&event).map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__connect(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    serde_json::to_string(&service.connect(app, executor.inner().clone()).await?)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__regenerate_qr(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    serde_json::to_string(&service.regenerate_qr(app, executor.inner().clone()).await?)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn whatsapp__disconnect(
    app: AppHandle,
    service: State<'_, WhatsAppService>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    serde_json::to_string(&service.disconnect(app, executor.inner().clone()).await?)
        .map_err(|error| error.to_string())
}

fn normalize_live_message(
    inbound: &whatsapp_rust::wacore::types::events::InboundMessage,
) -> Option<IncomingWhatsAppMessage> {
    let chat = inbound.info.source.chat.to_string();
    let sender = inbound.info.source.sender.to_string();
    let sender_identity = inbound
        .info
        .source
        .sender_alt
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| sender.clone());
    let recipient_is_conversation = inbound.info.source.is_group || chat.ends_with("@g.us");
    let recipient_is_self = !recipient_is_conversation && !inbound.info.source.is_from_me;
    let recipient_identity = if recipient_is_conversation {
        chat.clone()
    } else if recipient_is_self {
        "self".to_string()
    } else {
        inbound
            .info
            .source
            .recipient
            .as_ref()
            .unwrap_or(&inbound.info.source.chat)
            .to_string()
    };
    let message_id = inbound.info.id.to_string();
    if message_id.is_empty() {
        return None;
    }
    let source_message = inbound.message.as_ref();
    let raw_payload = source_message.encode_to_vec();
    let payload_type = message_payload_type(source_message);
    let message = source_message.get_base_message();
    let media = media_source(message);
    let media_type = media_type(message, media.as_ref());
    let content = message
        .text_content()
        .or_else(|| message.get_caption())
        .map(str::to_string)
        .unwrap_or_else(|| structured_message_text(message));
    let extraction_status = message_extraction_status(&payload_type, &content, media.as_ref());
    let sender_name = (!inbound.info.push_name.trim().is_empty())
        .then(|| inbound.info.push_name.trim().to_string());
    let conversation_name = if !recipient_is_conversation && !inbound.info.source.is_from_me {
        sender_name.clone()
    } else {
        None
    };
    Some(IncomingWhatsAppMessage {
        conversation_key: chat.clone(),
        conversation_name,
        message_key: format!(
            "{}|{}|{}",
            message_id, sender, inbound.info.source.is_from_me
        ),
        sender,
        sender_identity,
        sender_name,
        sender_is_self: inbound.info.source.is_from_me,
        recipient_identity,
        recipient_name: None,
        recipient_is_self,
        recipient_is_conversation,
        content,
        payload_type,
        extraction_status,
        raw_payload: Some(raw_payload),
        timestamp_seconds: inbound.info.timestamp.timestamp(),
        media_type,
        media,
        origin: if inbound.info.is_offline {
            "history"
        } else {
            "live"
        },
    })
}

fn stream_history(
    history: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
    sender: tokio::sync::mpsc::Sender<(IncomingWhatsAppConversation, Vec<IncomingWhatsAppMessage>)>,
) -> Result<(), String> {
    let mut stream = history.stream();
    loop {
        let conversation = match stream.next_conversation() {
            Ok(Some(conversation)) => conversation,
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        };
        let key = conversation
            .new_jid
            .clone()
            .unwrap_or_else(|| conversation.id.clone());
        let name = conversation.name.clone();
        let conversation_record = IncomingWhatsAppConversation {
            key: key.clone(),
            name: name.clone(),
            history_end_type: conversation
                .end_of_history_transfer_type
                .map(|value| value as i32),
        };
        let mut messages = conversation
            .messages
            .into_iter()
            .filter_map(|history_message| {
                let info = history_message.message.as_option()?;
                let message = info.message.as_option()?;
                let key_info = info.key.as_option()?;
                let message_id = key_info.id.as_deref()?;
                let chat = key.clone();
                let sender_id = info
                    .participant
                    .as_deref()
                    .or(key_info.participant.as_deref())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if key_info.from_me == Some(true) {
                            "self".to_string()
                        } else {
                            format!("unidentified:{chat}:{message_id}")
                        }
                    });
                let sender_is_self = key_info.from_me == Some(true);
                let sender_identity = if sender_is_self {
                    "self".to_string()
                } else {
                    sender_id.clone()
                };
                let is_group = chat.ends_with("@g.us");
                let recipient_is_self = !is_group && !sender_is_self;
                let recipient_identity = if is_group {
                    chat.clone()
                } else if recipient_is_self {
                    "self".to_string()
                } else {
                    chat.clone()
                };
                let raw_payload = message.encode_to_vec();
                let payload_type = message_payload_type(message);
                let message = message.get_base_message();
                let media = media_source(message);
                let media_type = media_type(message, media.as_ref());
                let content = message
                    .text_content()
                    .or_else(|| message.get_caption())
                    .map(str::to_string)
                    .unwrap_or_else(|| structured_message_text(message));
                let extraction_status =
                    message_extraction_status(&payload_type, &content, media.as_ref());
                let sender_name = info
                    .push_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string);
                let conversation_name = if !is_group && !sender_is_self {
                    name.clone().or_else(|| sender_name.clone())
                } else {
                    name.clone()
                };
                Some(IncomingWhatsAppMessage {
                    conversation_key: chat,
                    conversation_name,
                    message_key: format!(
                        "{}|{}|{}",
                        message_id,
                        sender_id,
                        key_info.from_me == Some(true)
                    ),
                    sender: sender_id,
                    sender_identity,
                    sender_name,
                    sender_is_self,
                    recipient_identity,
                    recipient_name: name.clone(),
                    recipient_is_self,
                    recipient_is_conversation: is_group,
                    content,
                    payload_type,
                    extraction_status,
                    raw_payload: Some(raw_payload),
                    timestamp_seconds: info.message_timestamp.unwrap_or_default() as i64,
                    media_type,
                    media,
                    origin: "history",
                })
            })
            .collect::<Vec<_>>();
        // Persist each conversation in chronological order even if the wire
        // payload arrives newest-first. Stable message identities make replay
        // and re-pairing idempotent.
        messages.sort_by_key(|message| message.timestamp_seconds);
        for message_batch in messages.chunks(HISTORY_PERSIST_BATCH_SIZE) {
            sender
                .blocking_send((conversation_record.clone(), message_batch.to_vec()))
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn count_history_messages(
    history: Box<whatsapp_rust::wacore::types::events::LazyHistorySync>,
) -> Result<usize, String> {
    let mut stream = history.stream();
    let mut total = 0usize;
    loop {
        let conversation = match stream.next_conversation() {
            Ok(Some(conversation)) => conversation,
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        };
        total += conversation
            .messages
            .iter()
            .filter(|history_message| {
                let Some(info) = history_message.message.as_option() else {
                    return false;
                };
                let Some(_message) = info.message.as_option() else {
                    return false;
                };
                let Some(key) = info.key.as_option() else {
                    return false;
                };
                key.id.as_deref().is_some_and(|id| !id.is_empty())
            })
            .count();
    }
    Ok(total)
}

fn media_source(
    message: &whatsapp_rust::waproto::whatsapp::Message,
) -> Option<IncomingWhatsAppMedia> {
    message
        .image_message
        .as_option()
        .map(|media| IncomingWhatsAppMedia::Image(media.clone()))
        .or_else(|| {
            message
                .video_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Video(media.clone()))
        })
        .or_else(|| {
            message
                .audio_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Audio(media.clone()))
        })
        .or_else(|| {
            message
                .document_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Document(media.clone()))
        })
        .or_else(|| {
            message
                .sticker_message
                .as_option()
                .map(|media| IncomingWhatsAppMedia::Sticker(media.clone()))
        })
}

async fn persist_and_queue_whatsapp_batch(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    conversations: Vec<IncomingWhatsAppConversation>,
    messages: Vec<IncomingWhatsAppMessage>,
    history_progress: Option<(WhatsAppService, AppHandle)>,
    service: WhatsAppService,
) -> Result<(usize, usize, usize), String> {
    let profile_conversations = conversations.clone();
    let profile_messages = messages.clone();
    let confirmed_history_messages =
        confirmed_history_message_count(messages.iter().map(|message| message.origin));
    let media_messages = messages
        .iter()
        .filter(|message| message.media.is_some())
        .cloned()
        .collect::<Vec<_>>();
    let persisted = persist_whatsapp_batch(executor, conversations, messages.clone()).await?;
    let profile_executor = executor.clone();
    let profile_client = client.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = sync_whatsapp_profile_images(
            &profile_executor,
            &profile_client,
            profile_conversations,
            profile_messages
                .iter()
                .flat_map(|message| {
                    [
                        (!message.sender_is_self).then(|| message.sender_identity.clone()),
                        (!message.recipient_is_self && !message.recipient_is_conversation)
                            .then(|| message.recipient_identity.clone()),
                    ]
                    .into_iter()
                    .flatten()
                })
                .collect(),
            false,
        )
        .await
        {
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] profile image sync had errors: {error}"),
            );
        }
    });
    let text_messages = messages
        .iter()
        .filter(|message| message.media.is_none())
        .cloned()
        .collect::<Vec<_>>();
    enqueue_whatsapp_messages_async(executor.clone(), text_messages);
    if !media_messages.is_empty() {
        let media_executor = executor.clone();
        let media_client = client.clone();
        let history_progress = history_progress.filter(|_| {
            media_messages
                .iter()
                .any(|message| message.origin == "history")
        });
        tauri::async_runtime::spawn(async move {
            let mut media_ready = Vec::new();
            let mut media_failures = 0usize;
            for message in media_messages {
                let Some(media) = message.media.as_ref() else {
                    continue;
                };
                let message_iri = crate::whatsapp_store::stable_iri(
                    "WhatsAppMessage",
                    &format!("{}|{}", message.conversation_key, message.message_key),
                );
                let should_download =
                    match claim_whatsapp_media_download(&media_executor, message_iri).await {
                        Ok(should_download) => should_download,
                        Err(error) => {
                            media_failures += 1;
                            crate::commands::log_backend(
                                "error",
                                &format!(
                                    "[whatsapp] could not claim media download for {}: {error}",
                                    message.message_key
                                ),
                            );
                            continue;
                        }
                    };
                if !should_download {
                    continue;
                }
                match download_media_with_reupload(&media_client, &message, media).await {
                    Ok(bytes) => {
                        match persist_whatsapp_media_attachment(
                            &media_executor,
                            &message,
                            media,
                            bytes,
                        )
                        .await
                        {
                            Ok(_) => media_ready.push(message),
                            Err(error) => {
                                media_failures += 1;
                                let _ = set_whatsapp_media_status(
                                    &media_executor,
                                    &message,
                                    "retry_pending_persistence",
                                )
                                .await;
                                crate::commands::log_backend(
                                    "error",
                                    &format!(
                                "[whatsapp] failed to persist media for message {}: {error}",
                                message.message_key
                            ),
                                );
                            }
                        }
                    }
                    Err(error) => {
                        media_failures += 1;
                        let media_status = whatsapp_media_failure_status(&error);
                        if let Err(status_error) =
                            set_whatsapp_media_status(&media_executor, &message, media_status).await
                        {
                            crate::commands::log_backend(
                        "error",
                        &format!("[whatsapp] failed to mark media download status: {status_error}"),
                    );
                        }
                        crate::commands::log_backend(
                            "error",
                            &format!(
                                "[whatsapp] media download failed for message {}: {error}",
                                message.message_key
                            ),
                        );
                    }
                }
            }
            enqueue_whatsapp_messages_async(media_executor.clone(), media_ready);
            let history_failures = media_failures;
            if history_failures > 0 {
                if let Some((service, app)) = history_progress {
                    let _sync_guard = service.history_sync_lock.lock().await;
                    let mut snapshot = service.snapshot().history_sync;
                    snapshot.media_failures += history_failures;
                    service.set_history_sync(snapshot.clone());
                    if let Err(error) = persist_history_sync(&media_executor, &snapshot).await {
                        crate::commands::log_backend(
                            "error",
                            &format!(
                                "[whatsapp] could not persist async media failure count: {error}"
                            ),
                        );
                    }
                    let _ = app.emit("whatsapp:history-sync", snapshot);
                }
            }
            if media_failures > 0 {
                crate::commands::log_backend(
                    "info",
                    &format!("[whatsapp] async media phase completed with {media_failures} retryable failures"),
                );
                let history_sync_events = service
                    .history_sync_events
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                if let Some(history_sync_events) = history_sync_events {
                    schedule_whatsapp_media_retry(
                        service,
                        media_executor,
                        media_client,
                        history_sync_events,
                    );
                }
            }
        });
    }
    Ok((persisted, 0, confirmed_history_messages))
}

async fn download_media_with_reupload(
    client: &whatsapp_rust::Client,
    message: &IncomingWhatsAppMessage,
    media: &IncomingWhatsAppMedia,
) -> Result<Vec<u8>, String> {
    match media.download(client).await {
        Ok(bytes) => return Ok(bytes),
        Err(error) if !error.contains("403") => return Err(error),
        Err(original_error) => {
            let downloadable = media.downloadable();
            let Some(media_key) = downloadable.media_key() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let Some(file_sha256) = downloadable.file_sha256() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let Some(file_enc_sha256) = downloadable.file_enc_sha256() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let Some(file_length) = downloadable.file_length() else {
                return Err(format!("media_retry_key_missing: {original_error}"));
            };
            let mut key_parts = message.message_key.split('|');
            let message_id = key_parts.next().unwrap_or_default();
            let from_me = key_parts.nth(1).unwrap_or_default() == "true";
            if message_id.is_empty() {
                return Err(format!("media_retry_key_missing: {original_error}"));
            }
            let chat_jid = Jid::from_str(&message.conversation_key)
                .map_err(|error| format!("media_retry_key_missing: {error}"))?;
            let participant = if message.recipient_is_conversation && !message.sender_is_self {
                Some(
                    Jid::from_str(&message.sender_identity)
                        .map_err(|error| format!("media_retry_key_missing: {error}"))?,
                )
            } else {
                None
            };
            let reupload = client
                .media_reupload()
                .request(&MediaReuploadRequest {
                    msg_id: message_id,
                    chat_jid: &chat_jid,
                    media_key,
                    is_from_me: from_me,
                    participant: participant.as_ref(),
                })
                .await
                .map_err(|error| match error {
                    MediaReuploadError::InvalidRequest(message) => {
                        format!("media_retry_unsupported: {message}")
                    }
                    MediaReuploadError::Timeout => {
                        "media_retry_http_403: reupload request timed out".into()
                    }
                    MediaReuploadError::NotLoggedIn => {
                        "media_retry_pending: WhatsApp session is not logged in".into()
                    }
                    MediaReuploadError::Client(error) => {
                        format!("media_retry_pending: {error}")
                    }
                    MediaReuploadError::Internal(error) => {
                        format!("media_retry_pending: {error}")
                    }
                    _ => "media_retry_pending: reupload failed".into(),
                })?;
            let direct_path = match reupload {
                MediaRetryResult::Success { direct_path } => direct_path,
                MediaRetryResult::NotFound => {
                    return Err("media_retry_not_found: WhatsApp não encontrou a mídia".into());
                }
                MediaRetryResult::DecryptionError => {
                    return Err("media_retry_decryption_error: chave recusada pelo WhatsApp".into());
                }
                MediaRetryResult::GeneralError => {
                    return Err(format!("media_retry_http_403: {original_error}"));
                }
            };
            let params = DownloadParams::encrypted(
                direct_path,
                media_key,
                file_sha256,
                file_enc_sha256,
                file_length,
                downloadable.app_info(),
            );
            client
                .download_from_params(&params)
                .await
                .map_err(|error| format!("media_retry_http_403: {error}"))
        }
    }
}

async fn retry_stored_whatsapp_media(
    executor: &DbExecutor,
    client: &Arc<whatsapp_rust::Client>,
    message_iri: String,
) -> Result<bool, String> {
    let Some(mut message) =
        load_whatsapp_message_for_media_retry(executor, message_iri.clone()).await?
    else {
        return Ok(false);
    };
    let Some(raw_payload) = message.raw_payload.as_deref() else {
        return Ok(false);
    };
    let raw_message =
        match whatsapp_rust::waproto::whatsapp::Message::decode_from_slice(raw_payload) {
            Ok(raw_message) => raw_message,
            Err(_) => return Ok(false),
        };
    let Some(media) = media_source(raw_message.get_base_message()) else {
        return Ok(false);
    };
    message.media = Some(media.clone());
    if !claim_whatsapp_media_download(executor, message_iri.clone()).await? {
        return Ok(true);
    }
    match download_media_with_reupload(client, &message, &media).await {
        Ok(bytes) => {
            persist_whatsapp_media_attachment(executor, &message, &media, bytes).await?;
            enqueue_whatsapp_messages_async(executor.clone(), vec![message]);
        }
        Err(error) => {
            let status = whatsapp_media_failure_status(&error);
            set_whatsapp_media_status_by_iri(executor, message_iri, status).await?;
            crate::commands::log_backend(
                "warn",
                &format!("[whatsapp] stored media retry failed: {error}"),
            );
        }
    }
    Ok(true)
}

fn whatsapp_media_failure_status(error: &str) -> &'static str {
    if error.contains("media_retry_not_found") {
        "unavailable_not_found"
    } else if error.contains("media_retry_decryption_error") {
        "unavailable_decryption_error"
    } else if error.contains("media_retry_key_missing") {
        "unavailable_key_missing"
    } else if error.contains("media_retry_unsupported") {
        "unavailable_unsupported"
    } else if error.contains("media_retry_http_403") {
        "retry_pending_http_403"
    } else {
        "retry_pending"
    }
}

async fn sync_whatsapp_profile_images(
    executor: &DbExecutor,
    client: &whatsapp_rust::Client,
    conversations: Vec<IncomingWhatsAppConversation>,
    identities: Vec<String>,
    report_results: bool,
) -> Result<WhatsAppProfileImageBackfillResult, String> {
    let download_client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(3))
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|error| format!("Could not prepare profile image client: {error}"))?;

    let group_keys = conversations
        .iter()
        .filter(|conversation| conversation.key.ends_with("@g.us"))
        .map(|conversation| conversation.key.clone())
        .chain(std::iter::empty())
        .collect::<std::collections::BTreeSet<_>>();
    let group_targets = group_keys
        .into_iter()
        .filter_map(|key| Jid::from_str(&key).ok().map(|jid| (key, jid)))
        .collect::<Vec<_>>();
    let mut missing_group_targets = Vec::new();
    for (key, jid) in group_targets {
        let target_iri = crate::whatsapp_store::stable_iri("WhatsAppConversation", &key);
        if whatsapp_profile_image_needed(executor, target_iri).await? {
            missing_group_targets.push((key, jid));
        }
    }
    let group_targets = missing_group_targets;
    let mut group_requested = 0usize;
    let mut group_pictures_returned = 0usize;
    let mut group_images_saved = 0usize;
    let mut failures = 0usize;
    let mut disconnected = false;
    // Large history batches can contain many groups. Keep protocol requests
    // small because the server timed out on a 20-group IQ in the live session.
    // Stop promptly if a failed request leaves the client disconnected.
    for group_chunk in group_targets.chunks(5) {
        if !client.is_connected() {
            crate::commands::log_backend(
                "warn",
                "[whatsapp] profile image backfill paused because the client disconnected",
            );
            disconnected = true;
            break;
        }
        group_requested += group_chunk.len();
        let group_jids = group_chunk
            .iter()
            .map(|(_, jid)| jid.clone())
            .collect::<Vec<_>>();
        match client
            .groups()
            .get_profile_pictures(group_jids, PictureType::Image)
            .await
        {
            Ok(pictures) => {
                group_pictures_returned += pictures
                    .iter()
                    .filter(|picture| picture.url.is_some())
                    .count();
                for picture in pictures {
                    let Some(url) = picture.url else {
                        continue;
                    };
                    let target_iri = crate::whatsapp_store::stable_iri(
                        "WhatsAppConversation",
                        &picture.group_jid.to_string(),
                    );
                    if !whatsapp_profile_image_needed(executor, target_iri.clone()).await? {
                        continue;
                    }
                    match download_whatsapp_profile_image(&download_client, &url).await {
                        Ok((mime, bytes)) => {
                            persist_whatsapp_profile_image(
                                executor,
                                target_iri,
                                "Grupo do WhatsApp".into(),
                                mime,
                                bytes,
                            )
                            .await?;
                            group_images_saved += 1;
                        }
                        Err(error) => {
                            failures += 1;
                            crate::commands::log_backend(
                                "warn",
                                &format!(
                                    "[whatsapp] could not download group profile image: {error}"
                                ),
                            );
                        }
                    }
                }
            }
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!(
                        "[whatsapp] could not query profile images for a chunk of {} groups: {error}",
                        group_chunk.len()
                    ),
                );
                if !client.is_connected() {
                    break;
                }
            }
        }
    }

    if !client.is_connected() {
        if report_results {
            crate::commands::log_backend(
                "info",
                "[whatsapp] contact profile image backfill deferred until the next connection",
            );
        }
        return Ok(WhatsAppProfileImageBackfillResult {
            state: "interrupted".into(),
            groups_requested: group_requested,
            group_urls_returned: group_pictures_returned,
            group_images_saved,
            people_requested: 0,
            people_images_returned: 0,
            people_images_saved: 0,
            failures,
        });
    }

    let people = resolve_whatsapp_profile_targets(executor, identities).await?;
    let mut people_requested = 0usize;
    let mut people_pictures_returned = 0usize;
    let mut people_images_saved = 0usize;
    for person in people.into_iter().filter(|person| person.needs_image) {
        if !client.is_connected() {
            crate::commands::log_backend(
                "warn",
                "[whatsapp] contact profile image backfill paused because the client disconnected",
            );
            disconnected = true;
            break;
        }
        let Ok(jid) = Jid::from_str(&person.source_identity) else {
            continue;
        };
        people_requested += 1;
        let picture = match client.contacts().get_profile_picture(&jid, false).await {
            Ok(Some(picture)) => picture,
            Ok(None) => continue,
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!("[whatsapp] could not query a contact profile image: {error}"),
                );
                if !client.is_connected() {
                    break;
                }
                continue;
            }
        };
        match download_whatsapp_profile_image(&download_client, &picture.url).await {
            Ok((mime, bytes)) => {
                people_pictures_returned += 1;
                persist_whatsapp_profile_image(
                    executor,
                    person.iri,
                    person.display_name,
                    mime,
                    bytes,
                )
                .await?;
                people_images_saved += 1;
            }
            Err(error) => {
                failures += 1;
                crate::commands::log_backend(
                    "warn",
                    &format!("[whatsapp] could not download a contact profile image: {error}"),
                )
            }
        }
    }
    if report_results {
        crate::commands::log_backend(
            "info",
            &format!(
                "[whatsapp] existing profile image backfill: groups {group_requested} requested, {group_pictures_returned} URLs returned, {group_images_saved} saved; people {people_requested} requested, {people_pictures_returned} URLs returned, {people_images_saved} saved"
            ),
        );
    }
    Ok(WhatsAppProfileImageBackfillResult {
        state: if disconnected || !client.is_connected() {
            "interrupted".into()
        } else {
            "completed".into()
        },
        groups_requested: group_requested,
        group_urls_returned: group_pictures_returned,
        group_images_saved,
        people_requested,
        people_images_returned: people_pictures_returned,
        people_images_saved,
        failures,
    })
}

async fn download_whatsapp_profile_image(
    client: &reqwest::Client,
    url: &str,
) -> Result<(String, Vec<u8>), String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| format!("Invalid profile image URL: {error}"))?;
    if parsed.scheme() != "https" {
        return Err("WhatsApp profile image URL must use HTTPS".into());
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if !(host == "whatsapp.net"
        || host.ends_with(".whatsapp.net")
        || host == "fbcdn.net"
        || host.ends_with(".fbcdn.net"))
    {
        return Err("WhatsApp profile image URL is outside the expected media domains".into());
    }
    let mut response = client
        .get(parsed)
        .send()
        .await
        .map_err(|error| format!("Profile image request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("Profile image returned HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > 5 * 1024 * 1024)
    {
        return Err("Profile image exceeds 5 MB".into());
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|mime| {
            matches!(
                *mime,
                "image/jpeg" | "image/png" | "image/webp" | "image/gif"
            )
        })
        .ok_or_else(|| "WhatsApp profile image has an unsupported content type".to_string())?
        .to_string();
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Profile image download failed: {error}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > 5 * 1024 * 1024 {
            return Err("Profile image exceeds 5 MB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err("WhatsApp returned an empty profile image".into());
    }
    Ok((mime, bytes))
}

fn enqueue_whatsapp_messages_async(executor: DbExecutor, messages: Vec<IncomingWhatsAppMessage>) {
    if messages.is_empty() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if let Err(error) = enqueue_whatsapp_messages(&executor, messages).await {
            crate::commands::log_backend(
                "error",
                &format!("[whatsapp] failed to schedule persisted messages for ingestion: {error}"),
            );
        }
    });
}

fn message_payload_type(message: &whatsapp_rust::waproto::whatsapp::Message) -> String {
    let variants = [
        (message.conversation.is_some(), "conversation"),
        (
            message.sender_key_distribution_message.is_set(),
            "senderKeyDistributionMessage",
        ),
        (message.image_message.is_set(), "imageMessage"),
        (message.contact_message.is_set(), "contactMessage"),
        (message.location_message.is_set(), "locationMessage"),
        (
            message.extended_text_message.is_set(),
            "extendedTextMessage",
        ),
        (message.document_message.is_set(), "documentMessage"),
        (message.audio_message.is_set(), "audioMessage"),
        (message.video_message.is_set(), "videoMessage"),
        (message.call.is_set(), "call"),
        (message.chat.is_set(), "chat"),
        (message.protocol_message.is_set(), "protocolMessage"),
        (
            message.contacts_array_message.is_set(),
            "contactsArrayMessage",
        ),
        (
            message.highly_structured_message.is_set(),
            "highlyStructuredMessage",
        ),
        (
            message
                .fast_ratchet_key_sender_key_distribution_message
                .is_set(),
            "fastRatchetKeySenderKeyDistributionMessage",
        ),
        (message.send_payment_message.is_set(), "sendPaymentMessage"),
        (
            message.live_location_message.is_set(),
            "liveLocationMessage",
        ),
        (
            message.request_payment_message.is_set(),
            "requestPaymentMessage",
        ),
        (
            message.decline_payment_request_message.is_set(),
            "declinePaymentRequestMessage",
        ),
        (
            message.cancel_payment_request_message.is_set(),
            "cancelPaymentRequestMessage",
        ),
        (message.template_message.is_set(), "templateMessage"),
        (message.sticker_message.is_set(), "stickerMessage"),
        (message.group_invite_message.is_set(), "groupInviteMessage"),
        (
            message.template_button_reply_message.is_set(),
            "templateButtonReplyMessage",
        ),
        (message.product_message.is_set(), "productMessage"),
        (message.device_sent_message.is_set(), "deviceSentMessage"),
        (message.message_context_info.is_set(), "messageContextInfo"),
        (message.list_message.is_set(), "listMessage"),
        (message.view_once_message.is_set(), "viewOnceMessage"),
        (message.order_message.is_set(), "orderMessage"),
        (
            message.list_response_message.is_set(),
            "listResponseMessage",
        ),
        (message.ephemeral_message.is_set(), "ephemeralMessage"),
        (message.invoice_message.is_set(), "invoiceMessage"),
        (message.buttons_message.is_set(), "buttonsMessage"),
        (
            message.buttons_response_message.is_set(),
            "buttonsResponseMessage",
        ),
        (
            message.payment_invite_message.is_set(),
            "paymentInviteMessage",
        ),
        (message.interactive_message.is_set(), "interactiveMessage"),
        (message.reaction_message.is_set(), "reactionMessage"),
        (
            message.sticker_sync_rmr_message.is_set(),
            "stickerSyncRmrMessage",
        ),
        (
            message.interactive_response_message.is_set(),
            "interactiveResponseMessage",
        ),
        (
            message.poll_creation_message.is_set(),
            "pollCreationMessage",
        ),
        (message.poll_update_message.is_set(), "pollUpdateMessage"),
        (message.keep_in_chat_message.is_set(), "keepInChatMessage"),
        (
            message.document_with_caption_message.is_set(),
            "documentWithCaptionMessage",
        ),
        (
            message.request_phone_number_message.is_set(),
            "requestPhoneNumberMessage",
        ),
        (message.view_once_message_v2.is_set(), "viewOnceMessageV2"),
        (message.enc_reaction_message.is_set(), "encReactionMessage"),
        (message.edited_message.is_set(), "editedMessage"),
        (
            message.view_once_message_v2_extension.is_set(),
            "viewOnceMessageV2Extension",
        ),
        (
            message.poll_creation_message_v2.is_set(),
            "pollCreationMessageV2",
        ),
        (
            message.scheduled_call_creation_message.is_set(),
            "scheduledCallCreationMessage",
        ),
        (
            message.group_mentioned_message.is_set(),
            "groupMentionedMessage",
        ),
        (message.pin_in_chat_message.is_set(), "pinInChatMessage"),
        (
            message.poll_creation_message_v3.is_set(),
            "pollCreationMessageV3",
        ),
        (
            message.scheduled_call_edit_message.is_set(),
            "scheduledCallEditMessage",
        ),
        (message.ptv_message.is_set(), "ptvMessage"),
        (message.bot_invoke_message.is_set(), "botInvokeMessage"),
        (message.call_log_messsage.is_set(), "callLogMesssage"),
        (
            message.message_history_bundle.is_set(),
            "messageHistoryBundle",
        ),
        (message.enc_comment_message.is_set(), "encCommentMessage"),
        (message.bcall_message.is_set(), "bcallMessage"),
        (
            message.lottie_sticker_message.is_set(),
            "lottieStickerMessage",
        ),
        (message.event_message.is_set(), "eventMessage"),
        (
            message.enc_event_response_message.is_set(),
            "encEventResponseMessage",
        ),
        (message.comment_message.is_set(), "commentMessage"),
        (
            message.newsletter_admin_invite_message.is_set(),
            "newsletterAdminInviteMessage",
        ),
        (message.placeholder_message.is_set(), "placeholderMessage"),
        (
            message.secret_encrypted_message.is_set(),
            "secretEncryptedMessage",
        ),
        (message.album_message.is_set(), "albumMessage"),
        (message.event_cover_image.is_set(), "eventCoverImage"),
        (message.sticker_pack_message.is_set(), "stickerPackMessage"),
        (
            message.status_mention_message.is_set(),
            "statusMentionMessage",
        ),
        (
            message.poll_result_snapshot_message.is_set(),
            "pollResultSnapshotMessage",
        ),
        (
            message.poll_creation_option_image_message.is_set(),
            "pollCreationOptionImageMessage",
        ),
        (
            message.associated_child_message.is_set(),
            "associatedChildMessage",
        ),
        (
            message.group_status_mention_message.is_set(),
            "groupStatusMentionMessage",
        ),
        (
            message.poll_creation_message_v4.is_set(),
            "pollCreationMessageV4",
        ),
        (message.status_add_yours.is_set(), "statusAddYours"),
        (message.group_status_message.is_set(), "groupStatusMessage"),
        (
            message.rich_response_message.is_set(),
            "richResponseMessage",
        ),
        (
            message.status_notification_message.is_set(),
            "statusNotificationMessage",
        ),
        (
            message.limit_sharing_message.is_set(),
            "limitSharingMessage",
        ),
        (message.bot_task_message.is_set(), "botTaskMessage"),
        (message.question_message.is_set(), "questionMessage"),
        (
            message.message_history_notice.is_set(),
            "messageHistoryNotice",
        ),
        (
            message.group_status_message_v2.is_set(),
            "groupStatusMessageV2",
        ),
        (
            message.bot_forwarded_message.is_set(),
            "botForwardedMessage",
        ),
        (
            message.status_question_answer_message.is_set(),
            "statusQuestionAnswerMessage",
        ),
        (
            message.question_reply_message.is_set(),
            "questionReplyMessage",
        ),
        (
            message.question_response_message.is_set(),
            "questionResponseMessage",
        ),
        (
            message.status_quoted_message.is_set(),
            "statusQuotedMessage",
        ),
        (
            message.status_sticker_interaction_message.is_set(),
            "statusStickerInteractionMessage",
        ),
        (
            message.poll_creation_message_v5.is_set(),
            "pollCreationMessageV5",
        ),
        (
            message.newsletter_follower_invite_message_v2.is_set(),
            "newsletterFollowerInviteMessageV2",
        ),
        (
            message.poll_result_snapshot_message_v3.is_set(),
            "pollResultSnapshotMessageV3",
        ),
        (
            message.newsletter_admin_profile_message.is_set(),
            "newsletterAdminProfileMessage",
        ),
        (
            message.newsletter_admin_profile_message_v2.is_set(),
            "newsletterAdminProfileMessageV2",
        ),
        (message.spoiler_message.is_set(), "spoilerMessage"),
        (
            message.poll_creation_message_v6.is_set(),
            "pollCreationMessageV6",
        ),
        (
            message.conditional_reveal_message.is_set(),
            "conditionalRevealMessage",
        ),
        (
            message.poll_add_option_message.is_set(),
            "pollAddOptionMessage",
        ),
        (message.event_invite_message.is_set(), "eventInviteMessage"),
        (message.group_root_key_share.is_set(), "groupRootKeyShare"),
        (
            message.payment_reminder_message.is_set(),
            "paymentReminderMessage",
        ),
        (
            message.split_payment_message.is_set(),
            "splitPaymentMessage",
        ),
        (
            message.newsletter_admin_profile_status_message.is_set(),
            "newsletterAdminProfileStatusMessage",
        ),
        (
            message.root_secret_distribute_message.is_set(),
            "rootSecretDistributeMessage",
        ),
    ];
    variants
        .into_iter()
        .find_map(|(present, kind)| present.then(|| kind.to_string()))
        .unwrap_or_else(|| "unknown".to_string())
}

fn media_type(
    message: &whatsapp_rust::waproto::whatsapp::Message,
    media: Option<&IncomingWhatsAppMedia>,
) -> Option<String> {
    match media? {
        IncomingWhatsAppMedia::Image(_) => Some("image".into()),
        IncomingWhatsAppMedia::Video(video) if video.gif_playback == Some(true) => {
            Some("gif".into())
        }
        IncomingWhatsAppMedia::Video(_) if message.ptv_message.is_set() => {
            Some("video_note".into())
        }
        IncomingWhatsAppMedia::Video(_) => Some("video".into()),
        IncomingWhatsAppMedia::Audio(_) => Some("audio".into()),
        IncomingWhatsAppMedia::Document(_) => Some("document".into()),
        IncomingWhatsAppMedia::Sticker(_) => Some("sticker".into()),
    }
}

fn structured_message_text(message: &whatsapp_rust::waproto::whatsapp::Message) -> String {
    if let Some(location) = message.location_message.as_option() {
        let name = location.name.as_deref().unwrap_or_default();
        return match (location.degrees_latitude, location.degrees_longitude) {
            (Some(latitude), Some(longitude)) if name.is_empty() => {
                format!("Localização: {latitude}, {longitude}")
            }
            (Some(latitude), Some(longitude)) => format!("{name} · {latitude}, {longitude}"),
            _ if !name.is_empty() => name.to_string(),
            _ => String::new(),
        };
    }
    if let Some(contact) = message.contact_message.as_option() {
        return contact
            .display_name
            .clone()
            .or_else(|| contact.vcard.clone())
            .unwrap_or_default();
    }
    if let Some(reaction) = message.reaction_message.as_option() {
        return reaction.text.clone().unwrap_or_default();
    }
    if let Some(poll) = message
        .poll_creation_message
        .as_option()
        .or_else(|| message.poll_creation_message_v2.as_option())
        .or_else(|| message.poll_creation_message_v3.as_option())
        .or_else(|| message.poll_creation_message_v5.as_option())
        .or_else(|| message.poll_creation_message_v6.as_option())
    {
        return poll.name.clone().unwrap_or_default();
    }
    String::new()
}

fn message_extraction_status(
    payload_type: &str,
    content: &str,
    media: Option<&IncomingWhatsAppMedia>,
) -> String {
    if !content.trim().is_empty() {
        return "available".into();
    }
    if media.is_some() {
        return "pending_extraction".into();
    }
    if payload_type == "placeholderMessage" {
        return "unavailable".into();
    }
    if matches!(
        payload_type,
        "protocolMessage"
            | "call"
            | "chat"
            | "senderKeyDistributionMessage"
            | "fastRatchetKeySenderKeyDistributionMessage"
            | "messageContextInfo"
            | "keepInChatMessage"
            | "messageHistoryNotice"
    ) {
        return "control".into();
    }
    if payload_type == "unknown" {
        return "unsupported".into();
    }
    "unsupported".into()
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        time::{Duration, Instant},
    };

    use super::{
        confirmed_history_message_count, history_rate_reading, history_recovery_is_complete,
        history_total_after_page, initial_sync_terminal, is_history_rate_phase,
        is_stale_transient_session_state, mark_history_sync_interrupted, progress_percent,
        should_record_history_rate, should_resume_history_recovery,
        should_retry_history_recovery_after_error, whatsapp_media_failure_status,
        whatsapp_pairing_device_props, HistoryRateWindow, WhatsAppHistoryCoverageSummary,
        WhatsAppHistorySyncSnapshot, WhatsAppService, HISTORY_RATE_WINDOW,
        HISTORY_RECOVERY_DISCONNECTED_ERROR, HISTORY_RECOVERY_NO_RESPONSE_ERROR,
    };

    #[test]
    fn whatsapp_pairing_requests_foundation_identity_and_full_history() {
        let props = whatsapp_pairing_device_props();
        assert_eq!(props.os.as_deref(), Some("Foundation"));
        assert_eq!(
            props.platform_type,
            Some(whatsapp_rust::waproto::whatsapp::device_props::PlatformType::UWP)
        );
        assert_eq!(props.require_full_sync, Some(true));
        let history = props.history_sync_config.expect("history sync config");
        assert_eq!(history.full_sync_days_limit, Some(365));
        assert_eq!(history.on_demand_ready, Some(true));
        assert_eq!(history.complete_on_demand_ready, Some(true));
    }

    #[test]
    fn media_reupload_distinguishes_retryable_403_from_terminal_payload_failures() {
        assert_eq!(
            whatsapp_media_failure_status("media_retry_http_403: expired URL"),
            "retry_pending_http_403"
        );
        assert_eq!(
            whatsapp_media_failure_status("media_retry_not_found: missing"),
            "unavailable_not_found"
        );
        assert_eq!(
            whatsapp_media_failure_status("media_retry_key_missing: no key"),
            "unavailable_key_missing"
        );
    }

    #[test]
    fn transient_recovery_failure_retries_only_after_connection_is_restored() {
        assert!(should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_DISCONNECTED_ERROR),
            "connected"
        ));
        assert!(should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_NO_RESPONSE_ERROR),
            "connected"
        ));
        assert!(!should_retry_history_recovery_after_error(
            Some(HISTORY_RECOVERY_DISCONNECTED_ERROR),
            "reconnecting"
        ));
        assert!(!should_retry_history_recovery_after_error(
            Some("provider request failed"),
            "connected"
        ));
    }

    #[test]
    fn failed_incomplete_history_import_retries_on_existing_connection() {
        let failed = WhatsAppHistorySyncSnapshot {
            state: "error".into(),
            phase: "conversation_recovery".into(),
            progress: Some(67),
            imported_count: 3_327,
            total_count: 4_966,
            media_failures: 1,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        assert!(should_resume_history_recovery(&failed));

        let interrupted = WhatsAppHistorySyncSnapshot {
            state: "interrupted".into(),
            ..failed.clone()
        };
        assert!(should_resume_history_recovery(&interrupted));

        let completed = WhatsAppHistorySyncSnapshot {
            state: "completed".into(),
            phase: "idle".into(),
            imported_count: 4_966,
            ..failed
        };
        assert!(!should_resume_history_recovery(&completed));
    }

    #[test]
    fn socket_disconnect_marks_active_history_as_interrupted_and_preserves_progress() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "conversation_recovery".into(),
            progress: Some(95),
            imported_count: 7_653,
            total_count: 7_993,
            media_failures: 10,
            ..WhatsAppHistorySyncSnapshot::default()
        };

        assert!(mark_history_sync_interrupted(&mut snapshot));
        assert_eq!(snapshot.state, "interrupted");
        assert_eq!(snapshot.imported_count, 7_653);
        assert_eq!(snapshot.total_count, 7_993);
        assert_eq!(snapshot.progress, Some(95));
        assert!(should_resume_history_recovery(&snapshot));
        assert!(!mark_history_sync_interrupted(&mut snapshot));
    }

    #[test]
    fn initial_history_phase_blocks_recovery_until_confirmed_terminal_page() {
        let mut snapshot = WhatsAppHistorySyncSnapshot {
            state: "processing".into(),
            phase: "initial_sync".into(),
            imported_count: 25_505,
            total_count: 27_244,
            ..WhatsAppHistorySyncSnapshot::default()
        };

        assert!(!should_resume_history_recovery(&snapshot));
        snapshot.state = "interrupted".into();
        assert!(should_resume_history_recovery(&snapshot));
        assert_eq!(snapshot.imported_count, 25_505);
        assert_eq!(snapshot.total_count, 27_244);
        assert!(!initial_sync_terminal(None, Some(99), true));
        assert!(!initial_sync_terminal(
            Some("recovery-request"),
            Some(100),
            true
        ));
        assert!(!initial_sync_terminal(None, Some(100), false));
        assert!(should_resume_history_recovery(&snapshot));

        assert!(initial_sync_terminal(None, Some(100), true));
        snapshot.phase = "conversation_recovery".into();
        assert!(should_resume_history_recovery(&snapshot));
        assert!(snapshot.imported_count < snapshot.total_count);

        let exhausted_known_chats = WhatsAppHistoryCoverageSummary {
            discovered: 1,
            exhausted: 1,
            ..WhatsAppHistoryCoverageSummary::default()
        };
        assert!(!history_recovery_is_complete(
            &snapshot,
            exhausted_known_chats
        ));
        snapshot.imported_count = snapshot.total_count;
        assert!(history_recovery_is_complete(
            &snapshot,
            exhausted_known_chats
        ));
    }

    #[test]
    fn history_rate_counts_confirmed_history_upserts_and_expires_each_sample() {
        assert!(is_history_rate_phase("initial_sync"));
        assert!(is_history_rate_phase("conversation_recovery"));
        assert!(!is_history_rate_phase("idle"));
        assert!(should_record_history_rate("initial_sync", 12));
        assert!(should_record_history_rate("conversation_recovery", 12));
        assert!(!should_record_history_rate("idle", 12));
        assert!(!should_record_history_rate("conversation_recovery", 0));
        assert_eq!(
            confirmed_history_message_count(["history", "live", "history"].into_iter()),
            2
        );

        let start = Instant::now();
        let mut rate = HistoryRateWindow {
            started_at: Some(start),
            confirmed_history_messages: VecDeque::from([
                (start + Duration::from_secs(10), 12),
                (start + Duration::from_secs(30), 5),
            ]),
        };
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(45), true),
            (None, "calculating")
        );
        assert_eq!(
            history_rate_reading(&rate, start + HISTORY_RATE_WINDOW, true),
            (Some(17), "available")
        );
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(70), true),
            (Some(5), "available")
        );
        assert_eq!(
            history_rate_reading(&rate, start + Duration::from_secs(90), true),
            (None, "searching")
        );
        assert_eq!(history_rate_reading(&rate, start, false), (None, "idle"));

        rate = HistoryRateWindow::default();
        assert_eq!(
            history_rate_reading(&rate, Instant::now(), true),
            (None, "searching")
        );
    }

    #[test]
    fn recovery_progress_uses_persisted_messages_not_provider_sync_percent() {
        assert_eq!(progress_percent(0, 4_966), 0);
        assert_eq!(progress_percent(840, 4_966), 16);
        assert_eq!(progress_percent(4_966, 4_966), 100);
        assert_eq!(progress_percent(5_000, 4_966), 100);
        assert_eq!(progress_percent(10, 0), 0);
    }

    #[test]
    fn recovered_history_pages_extend_total_without_overcounting_duplicates() {
        assert_eq!(history_total_after_page(4_966, 5_025, 50), 5_075);
        assert_eq!(history_total_after_page(5_075, 5_075, 0), 5_075);
        assert_eq!(history_total_after_page(4_966, 4_950, 10), 4_976);
    }

    #[test]
    fn interrupted_recovery_resumes_regardless_of_dynamic_total() {
        let snapshot = WhatsAppHistorySyncSnapshot {
            state: "interrupted".into(),
            phase: "conversation_recovery".into(),
            progress: Some(100),
            imported_count: 5_025,
            total_count: 4_966,
            media_failures: 6,
            ..WhatsAppHistorySyncSnapshot::default()
        };
        assert!(should_resume_history_recovery(&snapshot));
    }

    #[test]
    fn initial_session_state_is_disconnected_without_qr() {
        let snapshot = WhatsAppService::default().snapshot();
        assert_eq!(snapshot.state, "disconnected");
        assert_eq!(snapshot.qr_code, None);
        assert_eq!(snapshot.qr_expires_at, None);
    }

    #[test]
    fn transient_pairing_states_are_cleared_after_process_restart() {
        for state in ["awaiting_qr", "connecting", "reconnecting"] {
            assert!(is_stale_transient_session_state(Some(state)));
        }
        for state in [
            None,
            Some("disconnected"),
            Some("connected"),
            Some("revoked"),
        ] {
            assert!(!is_stale_transient_session_state(state));
        }
    }
}
