use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio::sync::watch;

use super::setup_system_info::{get_cpu_info, get_locale_info, get_memory_info, get_os_info};

static APP_INITIALIZATION: OnceLock<tokio::sync::Mutex<bool>> = OnceLock::new();
static APP_INITIALIZATION_CALLS: AtomicU64 = AtomicU64::new(0);

const STARTUP_MAINTENANCE_EVENT: &str = "startup-maintenance-status-changed";
const LAST_RETRACTION_PURGE_SETTING: &str = "foundation:StartupRetractionPurgeSetting";
const LAST_RETRACTION_PURGE_KEY: &str = "startupRetractionPurgeLastSuccessAt";
const RETRACTION_PURGE_COOLDOWN_MS: i64 = 24 * 60 * 60 * 1000;
const RETRACTION_PURGE_BATCH_SIZE: usize = 500;

type DeferredStartupFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

#[derive(Clone, Default)]
pub struct StartupTasksState {
    task: Arc<tokio::sync::Mutex<Option<DeferredStartupFuture>>>,
    started: Arc<AtomicBool>,
}

impl StartupTasksState {
    async fn set(&self, task: DeferredStartupFuture) {
        *self.task.lock().await = Some(task);
    }

    async fn start(&self) -> Result<bool, String> {
        if self
            .started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(false);
        }
        let Some(task) = self.task.lock().await.take() else {
            self.started.store(false, Ordering::Release);
            return Err("Background startup task is not ready".to_string());
        };
        tauri::async_runtime::spawn(task);
        super::log_backend(
            "info",
            "[STARTUP] deferred background tasks started after UI release",
        );
        Ok(true)
    }
}

#[derive(Clone)]
pub struct StartupMaintenanceState {
    snapshot: Arc<Mutex<StartupMaintenanceSnapshot>>,
}

/// Register both materialization workers idempotently, keeping FormulaWorker available
/// before QueryWorker can enqueue formula work for query-derived updates.
pub(crate) fn ensure_materialization_workers_registered<R: Runtime + 'static>(
    app: &AppHandle<R>,
    executor: &DbExecutor,
) -> bool {
    if app
        .try_state::<crate::commands::formula_worker::FormulaWorker>()
        .is_none()
    {
        let worker =
            crate::commands::formula_worker::FormulaWorker::spawn(app.clone(), executor.clone());
        if !app.manage(worker)
            && app
                .try_state::<crate::commands::formula_worker::FormulaWorker>()
                .is_none()
        {
            return false;
        }
    }

    if app
        .try_state::<crate::commands::query_worker::QueryWorker>()
        .is_none()
    {
        let worker =
            crate::commands::query_worker::QueryWorker::spawn(app.clone(), executor.clone());
        if !app.manage(worker)
            && app
                .try_state::<crate::commands::query_worker::QueryWorker>()
                .is_none()
        {
            return false;
        }
        crate::commands::query_worker::register_listener(app.clone());
    }

    true
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupMaintenanceSnapshot {
    pub phase: String,
    pub stage: String,
    pub started_at_ms: Option<i64>,
    pub updated_at_ms: i64,
    pub error: Option<String>,
}

impl Default for StartupMaintenanceState {
    fn default() -> Self {
        Self {
            snapshot: Arc::new(Mutex::new(StartupMaintenanceSnapshot {
                phase: "idle".to_string(),
                stage: "awaiting_background_work".to_string(),
                started_at_ms: None,
                updated_at_ms: startup_now_ms(),
                error: None,
            })),
        }
    }
}

impl StartupMaintenanceState {
    pub fn snapshot(&self) -> Result<StartupMaintenanceSnapshot, String> {
        self.snapshot
            .lock()
            .map(|snapshot| snapshot.clone())
            .map_err(|_| "Startup maintenance status is unavailable".to_string())
    }

    pub fn publish<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        phase: &str,
        stage: &str,
        error: Option<String>,
    ) {
        let now = startup_now_ms();
        let Ok(mut snapshot) = self.snapshot.lock() else {
            return;
        };
        if snapshot.phase != "running" && phase == "running" {
            snapshot.started_at_ms = Some(now);
        }
        snapshot.phase = phase.to_string();
        snapshot.stage = stage.to_string();
        snapshot.updated_at_ms = now;
        snapshot.error = error;
        let value = snapshot.clone();
        drop(snapshot);
        let _ = app.emit(STARTUP_MAINTENANCE_EVENT, value);
    }
}

async fn run_retraction_purge(
    executor: &DbExecutor,
    status: &StartupMaintenanceState,
    app: &AppHandle,
) -> Result<(), String> {
    let (retention_days, last_success) = executor
        .read(|conn| {
            let retention_days = Individual::get(conn, "foundation:SoftwareSetting_1781110491934")
                .map_err(|error| error.to_string())?
                .and_then(|setting| {
                    setting
                        .properties
                        .iter()
                        .find(|(property, _)| property == "foundation:settingValue")
                        .and_then(|(_, value)| value.as_literal())
                        .and_then(|value| value.parse::<u64>().ok())
                })
                .unwrap_or(7);
            let last_success = Individual::get(conn, LAST_RETRACTION_PURGE_SETTING)
                .map_err(|error| error.to_string())?
                .and_then(|setting| {
                    setting
                        .properties
                        .iter()
                        .find(|(property, _)| property == "foundation:settingValue")
                        .and_then(|(_, value)| value.as_literal())
                });
            Ok((retention_days, last_success))
        })
        .await?;

    if retention_days == 0 {
        super::log_backend(
            "info",
            "[STARTUP_MAINTENANCE] retraction_purge=disabled retention_days=0",
        );
        status.publish(app, "disabled", "retention_disabled", None);
        return Ok(());
    }

    let now = chrono::Utc::now();
    let now_ms = now.timestamp_millis();
    if last_success
        .as_deref()
        .and_then(parse_retraction_purge_timestamp)
        .is_some_and(|last| retraction_purge_within_cooldown(last, now))
    {
        super::log_backend(
            "info",
            "[STARTUP_MAINTENANCE] retraction_purge=skipped reason=completed_within_24h",
        );
        status.publish(app, "skipped", "completed_within_24h", None);
        return Ok(());
    }

    let retention_ms = (retention_days as i64).saturating_mul(RETRACTION_PURGE_COOLDOWN_MS);
    let cutoff_ms = now_ms.saturating_sub(retention_ms);
    status.publish(app, "running", "building_index", None);
    let index_started = std::time::Instant::now();
    let index_created = executor
        .write_with_priority(crate::write_priority::BACKGROUND, |conn| {
            owl::maintenance::ensure_superseded_created_at_index(conn)
                .map(|created| created.to_string())
                .map_err(|error| error.to_string())
        })
        .await?
        .parse::<bool>()
        .map_err(|error| format!("Invalid retraction index result: {error}"))?;
    super::log_backend(
        "info",
        &format!(
            "[STARTUP_MAINTENANCE] retraction_index created={} duration_ms={}",
            index_created,
            index_started.elapsed().as_millis()
        ),
    );

    let replay_floors = executor
        .read(crate::core_ontology::calculated_checkpoint::replay_history_floors)
        .await?;
    super::log_backend(
        "info",
        &format!(
            "[STARTUP_MAINTENANCE] replay_history_predicates={}",
            replay_floors.len()
        ),
    );

    status.publish(app, "running", "purging_old_facts", None);
    let purge_started = std::time::Instant::now();
    let mut rows_deleted = 0usize;
    let mut batches = 0usize;
    loop {
        let cutoff = cutoff_ms;
        let purge_floors = replay_floors.clone();
        let batch_started = std::time::Instant::now();
        let deleted = executor
            .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
                owl::maintenance::purge_superseded_before(
                    conn,
                    cutoff,
                    RETRACTION_PURGE_BATCH_SIZE,
                    &purge_floors,
                )
                .map(|count| count.to_string())
            })
            .await?
            .parse::<usize>()
            .map_err(|error| format!("Invalid retraction purge batch result: {error}"))?;
        batches += 1;
        rows_deleted += deleted;
        super::log_backend(
            if batch_started.elapsed().as_millis() >= 1000 {
                "warn"
            } else {
                "debug"
            },
            &format!(
                "[STARTUP_MAINTENANCE] purge_batch={} deleted={} duration_ms={}",
                batches,
                deleted,
                batch_started.elapsed().as_millis()
            ),
        );

        if deleted > 0 {
            continue;
        }

        let completed_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let cutoff = cutoff_ms;
        let completion_floors = replay_floors.clone();
        let completion = executor
            .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
                let still_pending =
                    owl::maintenance::has_superseded_before(conn, cutoff, &completion_floors)
                        .map_err(|error| error.to_string())?;
                if still_pending {
                    return Ok("pending".to_string());
                }
                owl::with_transaction(conn, |conn| {
                    save_last_retraction_purge_success(conn, &completed_at)
                })?;
                Ok("complete".to_string())
            })
            .await?;
        if completion == "complete" {
            break;
        }
    }

    super::log_backend(
        "info",
        &format!(
            "[STARTUP_MAINTENANCE] retraction_purge=complete rows_deleted={} batches={} duration_ms={}",
            rows_deleted,
            batches,
            purge_started.elapsed().as_millis()
        ),
    );
    status.publish(app, "complete", "retraction_purge_complete", None);
    Ok(())
}

fn save_last_retraction_purge_success(
    conn: &mut Connection,
    completed_at: &str,
) -> Result<(), String> {
    let setting = match Individual::get(conn, LAST_RETRACTION_PURGE_SETTING)
        .map_err(|error| error.to_string())?
    {
        Some(setting) => setting,
        None => {
            let setting = Individual::new(LAST_RETRACTION_PURGE_SETTING);
            setting
                .assert_without_icon(
                    conn,
                    "foundation:SoftwareSetting",
                    "Última limpeza de fatos antigos",
                    "startup_maintenance",
                )
                .map_err(|error| error.to_string())?;
            setting
                .add_property(
                    conn,
                    "foundation:settingKey",
                    vec![Object::Literal {
                        value: LAST_RETRACTION_PURGE_KEY.to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "startup_maintenance",
                )
                .map_err(|error| error.to_string())?;
            setting
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri("foundation:Completed".to_string())],
                    "startup_maintenance",
                )
                .map_err(|error| error.to_string())?;
            setting
        }
    };
    setting
        .add_property(
            conn,
            "foundation:settingValue",
            vec![Object::Literal {
                value: completed_at.to_string(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            }],
            "startup_maintenance",
        )
        .map_err(|error| error.to_string())
}

fn parse_retraction_purge_timestamp(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Ok(timestamp) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(timestamp.with_timezone(&chrono::Utc));
    }

    // Read the legacy millisecond value until the next successful purge rewrites it as RFC3339.
    let legacy_ms = value.parse::<i64>().ok()?;
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(legacy_ms)
}

fn retraction_purge_within_cooldown(
    last_success: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let elapsed = now.signed_duration_since(last_success);
    elapsed >= chrono::Duration::zero()
        && elapsed < chrono::Duration::milliseconds(RETRACTION_PURGE_COOLDOWN_MS)
}

fn startup_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Clone)]
pub struct StartupRetentionGate {
    sender: watch::Sender<bool>,
}

#[derive(Clone, Default)]
pub struct SetupEmailVerificationState {
    verifications: Arc<Mutex<HashMap<String, SetupEmailVerification>>>,
    sequence: Arc<AtomicU64>,
}

#[derive(Clone)]
struct SetupEmailVerification {
    email: String,
    account_fingerprint: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupEmailTestResult {
    pub message: String,
    pub verification_token: String,
}

pub fn setup_email_account_fingerprint(
    host: &str,
    port: u16,
    use_tls: bool,
    username: &str,
    password: &str,
) -> String {
    let mut digest = Sha256::new();
    let port_bytes = port.to_be_bytes();
    let tls_byte = [u8::from(use_tls)];
    for part in [
        host.as_bytes(),
        port_bytes.as_slice(),
        tls_byte.as_slice(),
        username.as_bytes(),
        password.as_bytes(),
    ] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    hex::encode(digest.finalize())
}

impl SetupEmailVerificationState {
    pub fn record_success(&self, email: &str, account_fingerprint: &str) -> Result<String, String> {
        let email = email.trim().to_ascii_lowercase();
        if email.is_empty() {
            return Err("Email is required to verify the account".to_string());
        }

        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let token_material = format!(
            "{}:{}:{}:{}",
            email,
            account_fingerprint,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|error| error.to_string())?
                .as_nanos(),
            sequence
        );
        let token = hex::encode(Sha256::digest(token_material.as_bytes()));
        let mut verifications = self
            .verifications
            .lock()
            .map_err(|_| "Email verification state is unavailable".to_string())?;
        verifications.retain(|_, verification| verification.email != email);
        verifications.insert(
            token.clone(),
            SetupEmailVerification {
                email,
                account_fingerprint: account_fingerprint.to_string(),
            },
        );
        Ok(token)
    }

    pub fn validate(
        &self,
        token: &str,
        email: &str,
        account_fingerprint: &str,
    ) -> Result<(), String> {
        let verifications = self
            .verifications
            .lock()
            .map_err(|_| "Email verification state is unavailable".to_string())?;
        match verifications.get(token) {
            Some(verification)
                if verification.email == email.trim().to_ascii_lowercase()
                    && verification.account_fingerprint == account_fingerprint =>
            {
                Ok(())
            }
            _ => Err(
                "A successful email account test matching the saved account is required"
                    .to_string(),
            ),
        }
    }

    pub fn consume(&self, token: &str) -> Result<(), String> {
        self.verifications
            .lock()
            .map_err(|_| "Email verification state is unavailable".to_string())?
            .remove(token);
        Ok(())
    }
}

impl Default for StartupRetentionGate {
    fn default() -> Self {
        let (sender, _) = watch::channel(false);
        Self { sender }
    }
}

impl StartupRetentionGate {
    pub async fn wait(&self) {
        let mut receiver = self.sender.subscribe();
        while !*receiver.borrow_and_update() {
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }

    fn mark_complete(&self) {
        self.sender.send_replace(true);
    }
}
use crate::owl::{self, Connection, DbExecutor, Individual, Object};

fn current_relationship_projections_enabled(setting: Option<&std::ffi::OsStr>) -> bool {
    setting.is_none_or(|value| value == "1")
}

/// Initialize the application database
/// This MUST be called before any other commands that use the database
/// The frontend should call this on startup and handle permission requests
#[tauri::command]
#[allow(non_snake_case)]
pub async fn initialize_app(app: AppHandle) -> Result<(), String> {
    let invocation = APP_INITIALIZATION_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    super::log_backend(
        "info",
        &format!(
            "[STARTUP] initialize_app invocation={} pid={}",
            invocation,
            std::process::id()
        ),
    );
    let mut initialized = APP_INITIALIZATION
        .get_or_init(|| tokio::sync::Mutex::new(false))
        .lock()
        .await;
    if *initialized {
        super::log_backend(
            "info",
            &format!(
                "[STARTUP] initialize_app invocation={} skipped=already_initialized",
                invocation
            ),
        );
        return Ok(());
    }
    let startup_maintenance = if let Some(state) = app.try_state::<StartupMaintenanceState>() {
        state.inner().clone()
    } else {
        let state = StartupMaintenanceState::default();
        app.manage(state.clone());
        state
    };
    let startup_tasks = if let Some(state) = app.try_state::<StartupTasksState>() {
        state.inner().clone()
    } else {
        let state = StartupTasksState::default();
        app.manage(state.clone());
        state
    };
    let retention_gate = StartupRetentionGate::default();
    startup_maintenance.publish(&app, "running", "initializing_database", None);

    // Skip initialization during CI/CD — the runner doesn't have a real user DB
    if std::env::var("CI").is_ok() || std::env::var("GITHUB_ACTIONS").is_ok() {
        super::log_backend("info", "Skipping database initialization (build/CI mode)");
        let dummy_conn = Connection::open_in_memory()
            .map_err(|e| format!("Failed to create in-memory connection: {}", e))?;
        let executor = DbExecutor::new_in_memory(dummy_conn);
        app.manage(executor);
        retention_gate.mark_complete();
        app.manage(retention_gate);
        startup_maintenance.publish(&app, "disabled", "ci_mode", None);
        *initialized = true;
        let _ = app.emit("import-complete", ());
        return Ok(());
    }

    let (mut conn, db_path) = owl::initialize_with_progress(app.clone()).map_err(|e| {
        let error_msg = format!("Failed to initialize database: {:?}", e);
        super::log_backend("error", &error_msg);
        startup_maintenance.publish(
            &app,
            "failed",
            "initializing_database",
            Some(error_msg.clone()),
        );
        let _ = app.emit("import-error", error_msg.clone());
        error_msg
    })?;

    // Apply the rollback policy before the first foreground read can see the manifest.
    let projection_override = std::env::var_os("FOUNDATION_CURRENT_RELATIONSHIP_PROJECTIONS");
    let project_current_relationships =
        current_relationship_projections_enabled(projection_override.as_deref());
    super::log_backend("info", &format!(
        "[STARTUP] current_relationship_projections enabled={project_current_relationships} override_set={}",
        projection_override.is_some(),
    ));
    if !project_current_relationships {
        owl::disable_current_relationship_projections(&conn).map_err(|error| {
            let message = format!("Failed to disable current relationship projections: {error}");
            startup_maintenance.publish(
                &app,
                "failed",
                "initializing_database",
                Some(message.clone()),
            );
            let _ = app.emit("import-error", message.clone());
            message
        })?;
    }

    // Prepare the query/formula materialization schema before DbExecutor is exposed to MCP.
    // This keeps the UI startup gate limited to the small schema setup while allowing both
    // workers to be registered before any automation can reach its eager barrier.
    let materialization_schema_result =
        crate::core_ontology::calculated_checkpoint::sync_schema(&mut conn)
            .and_then(|_| crate::core_ontology::materialization::sync_schema(&mut conn));
    if let Err(error) = materialization_schema_result {
        let message = format!("Failed to initialize materialization worker schemas: {error}");
        startup_maintenance.publish(
            &app,
            "failed",
            "initializing_database",
            Some(message.clone()),
        );
        let _ = app.emit("import-error", message.clone());
        return Err(message);
    }

    // Capture foundation_dir for portable path resolution. Attachment helpers
    // store paths relative to this directory so the DB roams between machines.
    if let Some(dir) = db_path.parent() {
        crate::paths::set_foundation_dir(dir.to_path_buf());

        // Asset protocol scope (for `convertFileSrc`) and opener scope (for
        // `openPath`) are declared statically in tauri.conf.json /
        // capabilities/default.json with the default location, but
        // foundation_dir is user-configurable (iCloud, OneDrive, custom). Allow
        // the actual attachments dir at runtime so previews and the "open in
        // default app" button work from wherever the user picked. Without
        // this, paths under `iCloudDrive/...` etc. are blocked.
        let attachments = dir.join("attachments");
        let attachments_glob = format!(
            "{}/**",
            attachments.display().to_string().replace('\\', "/")
        );

        if let Err(e) = app
            .asset_protocol_scope()
            .allow_directory(&attachments, true)
        {
            super::log_backend(
                "warn",
                &format!(
                    "Failed to allow attachments dir in asset protocol scope ({}): {}",
                    attachments.display(),
                    e
                ),
            );
        }

        let cap = tauri::ipc::CapabilityBuilder::new("attachments-dir-runtime")
            .window("main")
            .permission_scoped(
                "opener:allow-open-path",
                vec![serde_json::json!({ "path": attachments_glob })],
                Vec::<serde_json::Value>::new(),
            );
        if let Err(e) = app.add_capability(cap) {
            super::log_backend(
                "warn",
                &format!(
                    "Failed to register runtime opener capability for {}: {}",
                    attachments.display(),
                    e
                ),
            );
        }
    }

    let t0 = std::time::Instant::now();

    let (notify_tx, mut notify_rx) = tokio::sync::mpsc::unbounded_channel::<(
        std::collections::HashMap<String, Vec<String>>,
        Vec<String>,
        Vec<crate::eavto::WrittenTriple>,
    )>();
    let executor = DbExecutor::new_with_notify(conn, db_path.clone(), Some(notify_tx));
    // @story foundation:UserStory_1773785292423
    // @ac foundation:AcceptanceCriterion_1797102313712
    // Register FormulaWorker before QueryWorker: the latter enqueues formula recalculation
    // after query-property updates, and the eager barrier waits for both stages.
    if !ensure_materialization_workers_registered(&app, &executor) {
        let error = "Failed to register query/formula materialization workers".to_string();
        startup_maintenance.publish(&app, "failed", "initializing_database", Some(error.clone()));
        let _ = app.emit("import-error", error.clone());
        return Err(error);
    }
    // Publish the database entry point only after both workers are registered. MCP and
    // automation callers can now observe either no database or a complete materialization
    // service pair, never the gap that caused the barrier failure.
    app.manage(executor.clone());
    // The retry scheduler uses AppHandle::state::<DbExecutor>(); start it only after
    // initialize_app has published the executor, not during the earlier Tauri setup hook.
    crate::ai::functions::data_sync::start_datasync_retry_scheduler(app.clone());
    crate::commands::whatsapp::start_outgoing_message_worker(app.clone());
    app.manage(retention_gate.clone());

    let startup_app = app.clone();
    let startup_status = startup_maintenance.clone();
    let startup_db_path = db_path.clone();
    startup_maintenance.publish(&app, "idle", "waiting_for_ui_release", None);
    *initialized = true;
    drop(initialized);
    let _ = app.emit("import-complete", ());

    let deferred_startup: DeferredStartupFuture = Box::pin(async move {
        startup_status.publish(&startup_app, "running", "deferred_startup", None);
        let status_app = startup_app.clone();
        let startup_result: Result<(), String> = async {
            let app = startup_app;
            let executor = app.state::<DbExecutor>().inner().clone();
            owl::start_background_search_init_after_ui(&startup_db_path);
            super::log_backend(
                "info",
                "[STARTUP] Search index initialization started asynchronously after UI release",
            );

            // Retention cleanup is independent startup maintenance. Run it
            // concurrently so it cannot postpone local RAW transformation
            // startup once the database executor and schemas are ready.
            let purge_executor = executor.clone();
            let purge_status = startup_status.clone();
            let purge_app = app.clone();
            let purge_task = tauri::async_runtime::spawn(async move {
                run_retraction_purge(&purge_executor, &purge_status, &purge_app).await
            });

            let _ = executor
                .write_with_priority(crate::write_priority::BACKGROUND, |conn| {
                    owl::seed_icon_library(conn);
                    Ok(String::new())
                })
                .await;

    let catalog_updates = executor
        .write(|conn| {
            let ai_services_created = crate::core_ontology::ai_services::sync(conn)?;
            crate::core_ontology::semantic_catalog::sync_schema(conn)?;
            let catalog_summary = crate::core_ontology::semantic_catalog::sync(conn)?;
            let migrated_specs = crate::core_ontology::semantic_catalog::sync_legacy_specs(conn)?;
            serde_json::to_string(&(
                ai_services_created,
                catalog_summary.contract_versions_created,
                catalog_summary.registry_links_added,
                catalog_summary.registry_contracts_verified,
                catalog_summary.specs_requiring_update,
                migrated_specs,
            ))
            .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| {
            let message = format!("Failed to synchronize semantic widget catalog: {error}");
            super::log_backend("error", &message);
            message
        })?;
    let (
        ai_services_created,
        contracts_created,
        links_added,
        contracts_verified,
        specs_requiring_update,
        migrated_specs,
    ): (usize, usize, usize, usize, Vec<String>, usize) = serde_json::from_str(&catalog_updates)
        .map_err(|error| format!("Invalid semantic catalog sync summary: {error}"))?;
    super::log_backend(
        "info",
        &format!(
            "Core ontology startup sync: {ai_services_created} OpenAI service(s) created; semantic catalog: {} contract version(s) created, {} registry link(s) added, {} versioned contract(s) verified in CoreOntologyRegistry, {migrated_specs} widget specification(s) migrated, {} spec(s) require agent update: {:?}",
            contracts_created,
            links_added,
            contracts_verified,
            specs_requiring_update.len(),
            specs_requiring_update,
        ),
    );
    let migrated_conversation_widgets = executor
        .write(|conn| {
            crate::core_ontology::ingestion::sync_schema(conn)?;
            crate::core_ontology::data_sync::sync_schema(conn)?;
            crate::core_ontology::file_protection::sync_schema(conn)?;
            crate::core_ontology::whatsapp::sync_schema(conn)?;
            let width_roles_migrated = crate::commands::widget::migrate_widget_width_roles(conn)?;
            if width_roles_migrated > 0 {
                super::log_backend(
                    "info",
                    &format!("[widgets] migrated default width roles for {width_roles_migrated} WidgetType(s)"),
                );
            }
            let migrated_conversation_widgets = crate::commands::widget::migrate_whatsapp_conversation_widget_types(conn)?;
            serde_json::to_string(&(width_roles_migrated, migrated_conversation_widgets))
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| {
            let message = format!("Failed to synchronize asynchronous ingestion schema: {error}");
            super::log_backend("error", &message);
            message
        })?;
    let (width_roles_migrated, migrated_conversation_widgets): (usize, Vec<crate::commands::widget::Widget>) =
        serde_json::from_str(&migrated_conversation_widgets)
            .map_err(|error| format!("Invalid WhatsApp conversation widget migration summary: {error}"))?;
    if width_roles_migrated > 0 {
        app.emit("widget-width-roles-migrated", ()).ok();
    }
    for widget in &migrated_conversation_widgets {
        let mut payload = serde_json::to_value(widget).unwrap_or_default();
        if let Some(object) = payload.as_object_mut() {
            object.insert("migration_refresh".into(), serde_json::Value::Bool(true));
        }
        app.emit("widget-added", payload).ok();
    }
    if !migrated_conversation_widgets.is_empty() {
        super::log_backend(
            "info",
            &format!("[widgets] migrated WhatsApp conversation widget types={}", migrated_conversation_widgets.len()),
        );
    }
    match crate::whatsapp_store::recover_interrupted_outgoing_whatsapp_messages(&executor).await {
        Ok(0) => {}
        Ok(recovered) => super::log_backend(
            "info",
            &format!("[whatsapp] outgoing recovery marked unconfirmed={recovered}"),
        ),
        Err(error) => super::log_backend(
            "warn",
            &format!("[whatsapp] outgoing recovery deferred error={error}"),
        ),
    }
    executor
        .write(|conn| {
            crate::commands::migrate_legacy_active_ai_model(conn)?;
            Ok(String::new())
        })
        .await
        .map_err(|error| format!("Failed to migrate active AI model configuration: {}", error))?;
    crate::core_ontology::file_protection::start_reconciliation(executor.clone());
    let reindex_executor = app.state::<DbExecutor>().inner().clone();
    if let Err(error) = reindex_executor
        .write(|conn| {
            crate::search::ensure_access_table(conn).map_err(|error| error.to_string())?;
            Ok("search access table ready".to_string())
        })
        .await
    {
        super::log_backend(
            "warn",
            &format!("[SEARCH] Access tracking setup failed: {error}"),
        );
    }
    crate::search::start_reindex_worker(reindex_executor);
    if project_current_relationships {
        super::log_backend("info", "[EAVTO] Scheduling current relationship projection maintenance");
        owl::start_current_relationship_projection_worker(
            executor.clone(),
            crate::core_ontology::whatsapp::hub_ordered_relationships(),
        );
    }
    let whatsapp_service = app.state::<super::WhatsAppService>().inner().clone();
    let whatsapp_app = app.clone();
    let whatsapp_executor = app.state::<DbExecutor>().inner().clone();
    tauri::async_runtime::spawn(async move {
        match whatsapp_service
            .restore_if_paired(whatsapp_app.clone(), whatsapp_executor)
            .await
        {
            Ok(true) => super::log_backend("info", "Restoring the persisted WhatsApp Web session"),
            Ok(false) => {}
            Err(error) => super::log_backend(
                "warn",
                &format!("Unable to restore the persisted WhatsApp Web session: {error}"),
            ),
        }
    });
    super::openai_model_catalog::start_daily_sync(
        app.clone(),
        app.state::<DbExecutor>().inner().clone(),
    );
    super::log_backend(
        "debug",
        &format!("[STARTUP] executor_ready={}ms", t0.elapsed().as_millis()),
    );

    let app_for_notify = app.clone();
    let predicate_invalidation = crate::realtime::start_predicate_invalidation_worker(app.clone());
    let executor_for_type_resolve = app.state::<DbExecutor>().inner().clone();
    tauri::async_runtime::spawn(async move {
        while let Some((subject_predicates, iri_objects, written_triples)) = notify_rx.recv().await
        {
            // Derive the max tx from this batch for the ring and event payloads.
            let batch_tx = written_triples.iter().map(|t| t.tx).max().unwrap_or(0);
            let first_tx = written_triples.iter().map(|t| t.tx).filter(|tx| *tx > 0).min();

            let mut seen_subjects: Vec<String> = Vec::new();
            for (iri, predicates) in &subject_predicates {
                crate::realtime::emit_entity_updated_with_tx(
                    &app_for_notify,
                    iri,
                    predicates,
                    batch_tx,
                );
                // Non-gated backend signal: task execution / recurrence / scheduler must react
                // to every write, independent of whether the frontend is displaying the entity.
                let entity_tx = written_triples
                    .iter()
                    .filter(|triple| triple.subject.as_str() == iri)
                    .map(|triple| triple.tx)
                    .max()
                    .unwrap_or(batch_tx);
                crate::realtime::emit_internal_write_update(
                    &app_for_notify,
                    iri,
                    predicates,
                    entity_tx,
                );
                predicate_invalidation.enqueue(predicates, entity_tx);
                seen_subjects.push(iri.clone());
            }

            // @story foundation:UserStory_1776116459755
            // @ac foundation:AcceptanceCriterion_1796435303978
            // Every committed DB write emits the predicates it actually changed.
            // Use that central notification to discover calculated-property
            // dependencies, including filters, regardless of which subsystem wrote.
            if let Some(first_tx) = first_tx.filter(|first_tx| batch_tx >= *first_tx) {
                let app_for_formula = app_for_notify.clone();
                let executor_for_formula = executor_for_type_resolve.clone();
                let changed_subjects = subject_predicates.clone();
                let before_tx = first_tx.saturating_sub(1);
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = crate::commands::formula_worker::enqueue_recalcs_for_committed_write(
                        &app_for_formula,
                        &executor_for_formula,
                        changed_subjects,
                        before_tx,
                        batch_tx,
                    )
                    .await
                    {
                        crate::commands::log_backend(
                            "error",
                            &format!("Committed-write formula scheduling failed: {error}"),
                        );
                    }
                });
            }

            let mut seen_objects = std::collections::HashSet::new();
            for iri in &iri_objects {
                if seen_objects.insert(iri.clone()) {
                    crate::realtime::emit_entity_referenced_with_tx(&app_for_notify, iri, batch_tx);
                }
            }

            // Match creation-queries against the written triples in memory.
            // For each written triple that matches (predicate, object_value), check whether
            // the subject has the required rdf:type. The type check goes to the DB only when
            // there is at least one creation-query registered — avoiding unnecessary reads.
            if let Some(registry) =
                app_for_notify.try_state::<crate::realtime::SubscriptionRegistry>()
            {
                let queries = registry.creation_queries();
                if !queries.is_empty() {
                    // Collect candidate (subject, predicate, object_value, tx) tuples whose
                    // predicate+object matches at least one creation-query.
                    let candidates: Vec<(String, String, String, i64)> = written_triples
                        .iter()
                        .filter_map(|t| {
                            let obj = t.object_iri.as_deref().or(t.object_value.as_deref())?;
                            if queries
                                .iter()
                                .any(|q| q.predicate == t.predicate && q.object_value == obj)
                            {
                                Some((t.subject.clone(), t.predicate.clone(), obj.to_owned(), t.tx))
                            } else {
                                None
                            }
                        })
                        .collect();

                    if !candidates.is_empty() {
                        // Resolve rdf:type for candidate subjects via a single read.
                        let app_for_join = app_for_notify.clone();
                        let executor_for_join = executor_for_type_resolve.clone();
                        let queries_for_join = queries.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = executor_for_join
                                .read(move |conn| {
                                    for (subject, predicate, object_value, tx) in &candidates {
                                        // Resolve the current rdf:type of the subject.
                                        let subject_type: Option<String> = conn
                                            .query_row(
                                                "SELECT object FROM triples
                                         WHERE subject = ?1 AND predicate = 'rdf:type'
                                           AND retracted = 0 AND is_current = 1",
                                                rusqlite::params![subject],
                                                |row| row.get(0),
                                            )
                                            .ok();

                                        if let Some(ref stype) = subject_type {
                                            for query in &queries_for_join {
                                                if query.class_iri == *stype
                                                    && query.predicate == *predicate
                                                    && query.object_value == *object_value
                                                {
                                                    crate::realtime::emit_entity_joined_set(
                                                        &app_for_join,
                                                        subject,
                                                        &query.class_iri,
                                                        predicate,
                                                        object_value,
                                                        *tx,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    Ok(String::new())
                                })
                                .await;
                        });
                    }
                }
            }

            // Reindexing is unconditional, but coalesced and deferred so a write
            // batch never waits for search indexing and the worker stays singular.
            if !seen_subjects.is_empty() {
                crate::search::enqueue_reindex_subjects(&seen_subjects);
            }
            crate::search::note_committed_tx(batch_tx);
        }
    });

    let purge_ready = match purge_task.await {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            super::log_backend(
                "error",
                &format!("[STARTUP_MAINTENANCE] retraction_purge=failed error={error}"),
            );
            startup_status.publish(
                &app,
                "failed",
                "purging_old_facts",
                Some(error),
            );
            false
        }
        Err(_) => {
            super::log_backend(
                "error",
                "[STARTUP_MAINTENANCE] retraction_purge=failed reason=worker_join_failed",
            );
            false
        }
    };
    if purge_ready {
        crate::commands::formula_worker::spawn_startup_recovery(
            app.clone(),
            app.state::<DbExecutor>().inner().clone(),
        );
    } else {
        super::log_backend(
            "warn",
            "[FORMULA_WORKER] startup recalculation deferred because retention purge did not complete",
        );
    }

    // Values built on TODAY()/NOW() have no write to react to — they go stale when
    // the date changes. Refresh them at startup and once a day.
    crate::commands::formula_worker::spawn_daily_clock_refresh(
        app.clone(),
        app.state::<DbExecutor>().inner().clone(),
    );

    app.manage(crate::process_automation::executor::ActiveExecutions::new());

    let app_for_executions = app.clone();
    tauri::async_runtime::spawn(async move {
        crate::process_automation::executor::recover_interrupted_executions(&app_for_executions)
            .await;
    });
    super::log_backend("debug", "[STARTUP] recover_executions=spawned (background)");

    let app_watchdog = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs(600)).await;
            crate::process_automation::executor::recover_interrupted_executions(&app_watchdog)
                .await;
            crate::data_sync::request_worker::resume_pending_finalizations(&app_watchdog).await;
        }
    });
    super::log_backend(
        "debug",
        "[STARTUP] execution_watchdog=spawned (10min interval)",
    );

    tauri::async_runtime::spawn(crate::process_automation::scheduler::reload(app.clone()));
    tauri::async_runtime::spawn(crate::process_automation::task_scheduler::start(
        app.clone(),
    ));
    tauri::async_runtime::spawn(crate::imap::sync_worker::start_data_source_workers(app.clone()));
    crate::ingestion::start(app.clone());
    crate::data_sync::request_worker::start_request_worker(app.clone());
    super::log_backend(
        "debug",
        &format!("[STARTUP] total_before_emit={}ms", t0.elapsed().as_millis()),
    );

    let retention_executor = app.state::<DbExecutor>().inner().clone();
    app.emit("retention-started", ()).ok();
    crate::commands::chat::retention::run_retention_policy(&retention_executor).await;
    retention_gate.mark_complete();
    app.emit("retention-complete", ()).ok();

    let _ = app.emit("import-complete", ());

            Ok(())
        }
        .await;
        match startup_result {
            Ok(()) => {}
            Err(error) => {
                super::log_backend(
                    "error",
                    &format!("[STARTUP] Deferred background setup failed: {error}"),
                );
                let _ = status_app.emit("import-error", error.clone());
                if startup_status
                    .snapshot()
                    .map(|snapshot| snapshot.phase != "complete")
                    .unwrap_or(true)
                {
                    startup_status.publish(&status_app, "failed", "background_setup", Some(error));
                }
            }
        }
    });
    startup_tasks.set(deferred_startup).await;
    // Start the existing background setup future as soon as the database and
    // its executor are ready. `start` only schedules the task and returns;
    // cleanup, search setup, session restoration, and the RAW worker all run
    // asynchronously while the UI continues initializing. The UI's later
    // start request remains safe because StartupTasksState is idempotent.
    startup_tasks.start().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn current_relationship_projections_default_on_and_accept_explicit_rollback() {
        use std::ffi::OsStr;

        let enabled = super::current_relationship_projections_enabled;
        assert!(enabled(None));
        assert!(enabled(Some(OsStr::new("1"))));
        assert!(!enabled(Some(OsStr::new("0"))));
    }

    use super::{
        parse_retraction_purge_timestamp, retraction_purge_within_cooldown, StartupRetentionGate,
        RETRACTION_PURGE_COOLDOWN_MS,
    };

    #[test]
    fn retraction_purge_cooldown_reads_rfc3339_and_legacy_milliseconds() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-02T12:00:00.000Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let recent = parse_retraction_purge_timestamp("2026-12-01T13:00:00.000Z").unwrap();
        let expired = parse_retraction_purge_timestamp("2026-12-01T12:00:00.000Z").unwrap();
        let legacy_ms = now.timestamp_millis() - 23 * 60 * 60 * 1000;
        let legacy = parse_retraction_purge_timestamp(&legacy_ms.to_string()).unwrap();

        assert!(retraction_purge_within_cooldown(recent, now));
        assert!(!retraction_purge_within_cooldown(expired, now));
        assert!(retraction_purge_within_cooldown(legacy, now));
        assert_eq!(
            chrono::Duration::milliseconds(RETRACTION_PURGE_COOLDOWN_MS),
            chrono::Duration::hours(24)
        );
    }

    #[test]
    fn retraction_purge_cooldown_does_not_skip_for_future_or_invalid_timestamp() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-02T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let future = parse_retraction_purge_timestamp("2026-12-03T12:00:00Z").unwrap();

        assert!(!retraction_purge_within_cooldown(future, now));
        assert!(parse_retraction_purge_timestamp("not-a-date").is_none());
    }

    #[tokio::test]
    async fn retention_gate_releases_recovery_only_after_completion() {
        let gate = StartupRetentionGate::default();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), gate.wait())
                .await
                .is_err()
        );

        gate.mark_complete();

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), gate.wait())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn query_worker_registration_is_idempotent_and_serves_a_barrier() {
        use tauri::Manager;

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("query-worker-registration-test.db");
        let mut conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let control_class = "foundation:SyntheticControl_query_worker_registration_test";
        let target_class = "foundation:SyntheticTarget_query_worker_registration_test";
        let control = "foundation:SyntheticControl_query_worker_registration_test_one";
        let target = "foundation:SyntheticTarget_query_worker_registration_test_one";
        let query_property = "foundation:syntheticTargets_query_worker_registration_test";
        let formula_property = "foundation:syntheticTargetCount_query_worker_registration_test";
        let literal = |value: String| crate::eavto::Object::Literal {
            value,
            datatype: Some("xsd:string".into()),
            language: None,
        };
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                crate::eavto::Triple::new(
                    control_class,
                    "rdf:type",
                    crate::eavto::Object::Iri("owl:Class".into()),
                ),
                crate::eavto::Triple::new(
                    target_class,
                    "rdf:type",
                    crate::eavto::Object::Iri("owl:Class".into()),
                ),
                crate::eavto::Triple::new(
                    control,
                    "rdf:type",
                    crate::eavto::Object::Iri(control_class.into()),
                ),
                crate::eavto::Triple::new(
                    target,
                    "rdf:type",
                    crate::eavto::Object::Iri(target_class.into()),
                ),
                crate::eavto::Triple::new(
                    query_property,
                    "rdf:type",
                    crate::eavto::Object::Iri("owl:ObjectProperty".into()),
                ),
                crate::eavto::Triple::new(
                    query_property,
                    "rdfs:domain",
                    crate::eavto::Object::Iri(control_class.into()),
                ),
                crate::eavto::Triple::new(
                    query_property,
                    "rdfs:range",
                    crate::eavto::Object::Iri(target_class.into()),
                ),
                crate::eavto::Triple::new(
                    query_property,
                    "foundation:queryConfig",
                    literal(format!(
                        r#"{{"targetClass":"{target_class}","filters":[]}}"#
                    )),
                ),
                crate::eavto::Triple::new(
                    formula_property,
                    "rdf:type",
                    crate::eavto::Object::Iri("owl:DatatypeProperty".into()),
                ),
                crate::eavto::Triple::new(
                    formula_property,
                    "rdfs:domain",
                    crate::eavto::Object::Iri(control_class.into()),
                ),
                crate::eavto::Triple::new(
                    formula_property,
                    "rdfs:range",
                    crate::eavto::Object::Iri("xsd:integer".into()),
                ),
                crate::eavto::Triple::new(
                    formula_property,
                    "foundation:aggregation",
                    literal(["CONTAR({{", query_property, "}})"].concat()),
                ),
            ],
            "synthetic_query_formula_worker_registration_test",
        )
        .unwrap();
        crate::core_ontology::calculated_checkpoint::sync_schema(&mut conn).unwrap();
        crate::core_ontology::materialization::sync_schema(&mut conn).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, db_path);
        let app = tauri::test::mock_app();
        let app_handle = app.handle().clone();

        assert!(super::ensure_materialization_workers_registered(
            &app_handle,
            &executor,
        ));
        assert!(super::ensure_materialization_workers_registered(
            &app_handle,
            &executor,
        ));

        assert!(app_handle
            .try_state::<crate::commands::formula_worker::FormulaWorker>()
            .is_some());
        app.manage(executor.clone());

        let query_worker = app_handle.state::<crate::commands::query_worker::QueryWorker>();
        query_worker
            .await_drained(
                &executor,
                control,
                "foundation:WorkflowExecution_query_worker_registration_test",
                "foundation:StepExecution_query_worker_registration_test",
                "foundation:CodeTask_query_worker_registration_test",
                None,
                None,
            )
            .await
            .expect("registered worker should serve a synthetic materialization barrier");

        crate::commands::formula_worker::FormulaWorker::await_drained(
            &app_handle,
            &executor,
            control,
            crate::owl::materialization::MaterializationCorrelation {
                execution_iri: "foundation:WorkflowExecution_query_worker_registration_test".into(),
                step_iri: "foundation:StepExecution_query_worker_registration_test".into(),
                node_iri: "foundation:CodeTask_query_worker_registration_test".into(),
                source_entity_iri: Some(control.into()),
                source_update_id: None,
                source_tx: None,
            },
        )
        .await
        .expect("formula work enqueued by the query worker should drain");

        let query_property = query_property.to_string();
        let formula_property = formula_property.to_string();
        let control = control.to_string();
        let materialized = executor
            .read(move |conn| {
                let query_values =
                    crate::owl::get_all_property_values(conn, &control, &query_property)
                        .map_err(|error| error.to_string())?;
                let formula_value =
                    crate::owl::get_all_property_values(conn, &control, &formula_property)
                        .map_err(|error| error.to_string())?;
                Ok((query_values, formula_value))
            })
            .await
            .expect("synthetic query and formula values should be readable");
        assert_eq!(materialized.0, vec![target]);
        assert_eq!(materialized.1, vec!["1"]);
    }
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupResult {
    pub already_setup: bool,
    pub user: UserInfo,
    pub computer: ComputerInfo,
    pub foundation: FoundationInfo,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    pub iri: String,
    pub name: String,
    pub email: Option<String>,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessorInfo {
    pub iri: String,
    pub model: String,
    pub cores: Option<i64>,
    pub architecture: String,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryInfo {
    pub iri: String,
    pub capacity_gb: i64,
    pub memory_type: String,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatingSystemInfo {
    pub iri: String,
    pub name: String,
    pub version: String,
    pub kernel: String,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerInfo {
    pub iri: String,
    pub hostname: String,
    pub operating_system: OperatingSystemInfo,
    pub processor: ProcessorInfo,
    pub memory: MemoryInfo,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoftwareReleaseInfo {
    pub iri: String,
    pub version_number: String,
    pub license_type: Option<String>,
}

#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundationInfo {
    pub iri: String,
    pub release: SoftwareReleaseInfo,
}

/// Check if setup has been completed
fn setup_check_operation(conn: &mut crate::owl::Connection) -> Result<String, String> {
    match crate::core_ontology::setup::ensure_setup_complete(conn) {
        Ok(is_complete) => Ok(is_complete.to_string()),
        Err(error) => Err(format!("Failed to check setup status: {}", error)),
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__check(executor: State<'_, DbExecutor>) -> Result<bool, String> {
    // The normal startup path is read-only. Do not put the home screen behind the
    // serialized writer queue, which can be busy with background ingestion.
    let is_complete = executor
        .read(|conn| {
            crate::core_ontology::setup::is_setup_complete(conn)
                .map_err(|error| format!("Failed to check setup status: {error}"))
        })
        .await?;
    if is_complete {
        return Ok(true);
    }

    // Preserve the existing recovery behavior only for an incomplete profile.
    let result = executor.write(setup_check_operation).await?;
    result
        .parse::<bool>()
        .map_err(|error| format!("Failed to parse setup status: {error}"))
}

#[tauri::command]
#[allow(non_snake_case)]
pub fn setup__get_startup_maintenance_status(
    status: State<'_, StartupMaintenanceState>,
) -> Result<StartupMaintenanceSnapshot, String> {
    status.snapshot()
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__start_startup_tasks(
    tasks: State<'_, StartupTasksState>,
) -> Result<bool, String> {
    tasks.start().await
}

/// Deletes foundation:ThisFoundationInstance to force the setup wizard on next launch.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__reset(
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(|conn| {
            Individual::retract(conn, "foundation:ThisFoundationInstance", "setup")
                .map_err(|e| format!("Failed to retract setup: {}", e))
                .map(|_| String::new())
        })
        .await?;
    app.restart();
}

/// Initialize setup: detect system, create instances, establish relationships
/// Should only be called when setup__check returns false
#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1775262469636
// @ac foundation:AcceptanceCriterion_1780780159065
// @ac foundation:AcceptanceCriterion_1780780159108
// @ac foundation:AcceptanceCriterion_1780780159145
// @ac foundation:AcceptanceCriterion_1780780159181
// @ac foundation:AcceptanceCriterion_1780780159219
pub async fn setup__init(
    user_name: String,
    email: Option<String>,
    email_account_iri: String,
    email_test_token: String,
    ai_integration_mode: String,
    ai_service_iri: Option<String>,
    ai_model_iri: Option<String>,
    app: tauri::AppHandle,
    verification_state: State<'_, SetupEmailVerificationState>,
    executor: State<'_, DbExecutor>,
) -> Result<SetupResult, String> {
    let email = email
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Email is required to complete setup".to_string())?;
    if user_name.trim().is_empty() {
        return Err("Name is required to complete setup".to_string());
    }
    let ai_mode = crate::commands::SetupAIIntegrationMode::parse(&ai_integration_mode)?;
    let verification_state = verification_state.inner().clone();
    let verification_state_for_write = verification_state.clone();
    let token_to_consume = email_test_token.clone();
    let app_for_ai_validation = app.clone();

    // Setup involves writes, so we use the write executor
    let result_json = executor
        .write(move |conn| {
            // Don't check again - assume caller used setup__check first

            crate::commands::validate_setup_ai_selection(
                conn,
                ai_mode,
                ai_service_iri.as_deref(),
                ai_model_iri.as_deref(),
                &app_for_ai_validation,
            )?;
            let email_account = Individual::get(conn, &email_account_iri)
                .map_err(|error| format!("Failed to load tested email account: {}", error))?
                .ok_or_else(|| format!("Tested email account '{}' not found", email_account_iri))?;
            let account_class_iris =
                owl::find_entities_with_property(conn, "rdf:type", "foundation:IMAPAccount")
                    .map_err(|error| {
                        format!("Failed to validate tested email account: {}", error)
                    })?;
            if !account_class_iris
                .iter()
                .any(|iri| iri == &email_account_iri)
            {
                return Err(format!(
                    "Entity '{}' is not an IMAP account",
                    email_account_iri
                ));
            }
            let account_string = |property: &str| {
                email_account
                    .properties
                    .iter()
                    .find(|(key, _)| key == property)
                    .and_then(|(_, value)| value.as_literal())
            };
            let account_host = account_string("foundation:imapHost")
                .ok_or_else(|| "Tested email account has no IMAP host".to_string())?;
            let account_port = account_string("foundation:imapPort")
                .and_then(|value| value.parse::<u16>().ok())
                .ok_or_else(|| "Tested email account has no valid IMAP port".to_string())?;
            let account_tls = account_string("foundation:imapUseTLS")
                .and_then(|value| value.parse::<bool>().ok())
                .ok_or_else(|| "Tested email account has no valid TLS setting".to_string())?;
            let account_username = account_string("foundation:imapUsername")
                .ok_or_else(|| "Tested email account has no IMAP username".to_string())?;
            let account_credential_iri = email_account
                .properties
                .iter()
                .find(|(key, _)| key == "foundation:hasCredential")
                .and_then(|(_, value)| value.as_iri())
                .ok_or_else(|| "Tested email account has no password credential".to_string())?;
            let account_password = owl::get_literal_property(
                conn,
                account_credential_iri,
                "foundation:credentialValue",
            )
            .map_err(|error| format!("Failed to read email account credential: {}", error))?
            .ok_or_else(|| "Tested email account password is missing".to_string())?;
            if account_username.trim().to_ascii_lowercase() != email.to_ascii_lowercase() {
                return Err(
                    "The tested email login must match the person's canonical email".to_string(),
                );
            }
            let account_fingerprint = setup_email_account_fingerprint(
                &account_host,
                account_port,
                account_tls,
                &account_username,
                &account_password,
            );
            verification_state_for_write.validate(
                &email_test_token,
                &email,
                &account_fingerprint,
            )?;

            let hostname = hostname::get()
                .map_err(|e| format!("Failed to get hostname: {}", e))?
                .to_string_lossy()
                .to_string();

            let os_info = get_os_info();
            let cpu_info = get_cpu_info();
            let memory_info = get_memory_info();

            let processor = Individual::new("foundation:ThisProcessor");
            processor
                .assert(
                    conn,
                    "foundation:Processor",
                    &cpu_info.model,
                    "computer",
                    "setup",
                )
                .map_err(|e| format!("Failed to create Processor: {}", e))?;

            let model_obj = Object::Literal {
                value: cpu_info.model.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            };
            processor
                .add_property(conn, "foundation:processorModel", vec![model_obj], "setup")
                .map_err(|e| format!("Failed to add processor model: {}", e))?;

            if let Some(cores) = cpu_info.cores {
                processor
                    .add_property(
                        conn,
                        "foundation:coreCount",
                        vec![Object::Integer(cores)],
                        "setup",
                    )
                    .map_err(|e| format!("Failed to add core count: {}", e))?;
            }

            let arch_obj = Object::Literal {
                value: cpu_info.architecture.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            };
            processor
                .add_property(conn, "foundation:architecture", vec![arch_obj], "setup")
                .map_err(|e| format!("Failed to add architecture: {}", e))?;

            let memory = Individual::new("foundation:ThisMemory");
            let memory_label = format!("{}GB RAM", memory_info.capacity_gb);
            memory
                .assert(
                    conn,
                    "foundation:Memory",
                    &memory_label,
                    "computer",
                    "setup",
                )
                .map_err(|e| format!("Failed to create Memory: {}", e))?;

            memory
                .add_property(
                    conn,
                    "foundation:memoryCapacity",
                    vec![Object::Integer(memory_info.capacity_gb)],
                    "setup",
                )
                .map_err(|e| format!("Failed to add memory capacity: {}", e))?;

            let mem_type_obj = Object::Literal {
                value: memory_info.memory_type.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            };
            memory
                .add_property(conn, "foundation:memoryType", vec![mem_type_obj], "setup")
                .map_err(|e| format!("Failed to add memory type: {}", e))?;

            let os = Individual::new("foundation:ThisOperatingSystem");
            let os_label = format!("{} {}", os_info.name, os_info.version);
            os.assert(
                conn,
                "foundation:OperatingSystem",
                &os_label,
                "computer",
                "setup",
            )
            .map_err(|e| format!("Failed to create OperatingSystem: {}", e))?;

            let os_name_obj = Object::Literal {
                value: os_info.name.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            };
            os.add_property(conn, "foundation:osName", vec![os_name_obj], "setup")
                .map_err(|e| format!("Failed to add OS name: {}", e))?;

            let os_version_obj = Object::Literal {
                value: os_info.version.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            };
            os.add_property(conn, "foundation:osVersion", vec![os_version_obj], "setup")
                .map_err(|e| format!("Failed to add OS version: {}", e))?;

            let os_kernel_obj = Object::Literal {
                value: os_info.kernel.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            };
            os.add_property(conn, "foundation:osKernel", vec![os_kernel_obj], "setup")
                .map_err(|e| format!("Failed to add OS kernel: {}", e))?;

            let computer = Individual::new("foundation:ThisComputer");
            computer
                .assert(conn, "foundation:Computer", &hostname, "computer", "setup")
                .map_err(|e| format!("Failed to create Computer: {}", e))?;

            let hostname_obj = Object::Literal {
                value: hostname.clone(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            };
            computer
                .add_property(conn, "foundation:hostname", vec![hostname_obj], "setup")
                .map_err(|e| format!("Failed to add hostname: {}", e))?;

            computer
                .add_property(
                    conn,
                    "foundation:hasProcessor",
                    vec![Object::Iri("foundation:ThisProcessor".to_string())],
                    "setup",
                )
                .map_err(|e| format!("Failed to link Computer -> Processor: {}", e))?;

            computer
                .add_property(
                    conn,
                    "foundation:hasMemory",
                    vec![Object::Iri("foundation:ThisMemory".to_string())],
                    "setup",
                )
                .map_err(|e| format!("Failed to link Computer -> Memory: {}", e))?;

            computer
                .add_property(
                    conn,
                    "foundation:hasOperatingSystem",
                    vec![Object::Iri("foundation:ThisOperatingSystem".to_string())],
                    "setup",
                )
                .map_err(|e| format!("Failed to link Computer -> OperatingSystem: {}", e))?;

            let version = env!("CARGO_PKG_VERSION").to_string();

            let releases = Individual::find_by_class_and_properties(
                conn,
                "foundation:SoftwareRelease",
                &[
                    ("foundation:versionNumber", &version),
                    ("foundation:releaseOf", "foundation:FoundationProduct"),
                ],
            )
            .map_err(|e| format!("Failed to query for release: {}", e))?;

            let release_iri = releases
                .first()
                .ok_or_else(|| {
                    format!(
                        "SoftwareRelease for FOUNDATION version {} not found in ontology. \
             Please create it via MCP tools before releasing.",
                        version
                    )
                })?
                .clone();

            let foundation_label = format!("FOUNDATION v{}", version);
            let foundation = Individual::new("foundation:ThisFoundationInstance");
            foundation
                .assert(
                    conn,
                    "foundation:Application",
                    &foundation_label,
                    "apps",
                    "setup",
                )
                .map_err(|e| format!("Failed to create Application instance: {}", e))?;

            foundation
                .add_property(
                    conn,
                    "foundation:installedFrom",
                    vec![Object::Iri(release_iri.clone())],
                    "setup",
                )
                .map_err(|e| format!("Failed to link to SoftwareRelease: {}", e))?;

            let imap_data_source_iri = crate::data_sync::integrated_library::data_source_iri(
                "imap",
                &email_account_iri,
            );
            crate::core_ontology::data_sync::link_data_source_to_application_instance(
                conn,
                &imap_data_source_iri,
            )
            .map_err(|error| {
                format!(
                    "Failed to link IMAP DataSource to Foundation instance: {}",
                    error
                )
            })?;

            let ai_assistant = Individual::new("foundation:LocalAIAssistant");
            ai_assistant
                .assert(
                    conn,
                    "foundation:SoftwareAgent",
                    "FOUNDATION AI Assistant",
                    "smart_toy",
                    "setup",
                )
                .map_err(|e| format!("Failed to create AI assistant: {}", e))?;

            crate::commands::persist_setup_ai_mode(conn, ai_mode)?;
            if ai_mode == crate::commands::SetupAIIntegrationMode::Chat {
                let service_iri = ai_service_iri
                    .as_deref()
                    .ok_or_else(|| "Chat mode requires an AI service".to_string())?;
                let model_iri = ai_model_iri
                    .as_deref()
                    .ok_or_else(|| "Chat mode requires an AI model".to_string())?;
                let ai_description = Object::Literal {
                    value: format!("AI assistant powered by {}", service_iri),
                    datatype: Some("xsd:string".to_string()),
                    language: Some("en".to_string()),
                };
                ai_assistant
                    .add_property(conn, "rdfs:comment", vec![ai_description], "setup")
                    .map_err(|e| format!("Failed to add AI description: {}", e))?;
                ai_assistant
                    .add_property(
                        conn,
                        "foundation:usesService",
                        vec![Object::Iri(service_iri.to_string())],
                        "setup",
                    )
                    .map_err(|e| format!("Failed to link AI to service: {}", e))?;
                ai_assistant
                    .add_property(
                        conn,
                        "foundation:usesModel",
                        vec![Object::Iri(model_iri.to_string())],
                        "setup",
                    )
                    .map_err(|e| format!("Failed to link AI to model: {}", e))?;
                crate::commands::persist_setup_ai_service(conn, service_iri)?;
                crate::commands::set_setup_ai_model_for_service(conn, service_iri, model_iri)?;
                let model_setting = Individual::get(conn, "foundation:DefaultAIModelSetting")
                    .map_err(|e| format!("Failed to get DefaultAIModelSetting: {}", e))?
                    .ok_or_else(|| "DefaultAIModelSetting not found".to_string())?;
                model_setting
                    .add_property(
                        conn,
                        "foundation:settingValue",
                        vec![Object::Literal {
                            value: model_iri.to_string(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        }],
                        "setup",
                    )
                    .map_err(|e| format!("Failed to set selected AI model: {}", e))?;
                model_setting
                    .add_property(
                        conn,
                        "foundation:appliedTo",
                        vec![Object::Iri(service_iri.to_string())],
                        "setup",
                    )
                    .map_err(|e| format!("Failed to set AI model service: {}", e))?;
            }

            // retraction is automatic when setting the same property, so this is idempotent
            let locale_info = get_locale_info();

            let language_setting = Individual::get(conn, "foundation:DefaultLanguageSetting")
                .map_err(|e| format!("Failed to get DefaultLanguageSetting: {}", e))?
                .ok_or_else(|| "DefaultLanguageSetting not found".to_string())?;
            language_setting
                .add_property(
                    conn,
                    "foundation:settingValue",
                    vec![Object::Literal {
                        value: locale_info.language.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "setup",
                )
                .map_err(|e| format!("Failed to update language setting: {}", e))?;

            let locale_setting = Individual::get(conn, "foundation:DefaultLocaleSetting")
                .map_err(|e| format!("Failed to get DefaultLocaleSetting: {}", e))?
                .ok_or_else(|| "DefaultLocaleSetting not found".to_string())?;
            locale_setting
                .add_property(
                    conn,
                    "foundation:settingValue",
                    vec![Object::Literal {
                        value: locale_info.locale.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "setup",
                )
                .map_err(|e| format!("Failed to update locale setting: {}", e))?;

            let country_setting = Individual::get(conn, "foundation:DefaultCountrySetting")
                .map_err(|e| format!("Failed to get DefaultCountrySetting: {}", e))?
                .ok_or_else(|| "DefaultCountrySetting not found".to_string())?;
            country_setting
                .add_property(
                    conn,
                    "foundation:settingValue",
                    vec![Object::Literal {
                        value: locale_info.country.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "setup",
                )
                .map_err(|e| format!("Failed to update country setting: {}", e))?;

            let user = Individual::new("foundation:ThisUser");
            user.assert(conn, "foundation:Person", &user_name, "person", "setup")
                .map_err(|e| format!("Failed to create Person: {}", e))?;
            user.add_property(
                conn,
                "foundation:name",
                vec![Object::Literal {
                    value: user_name.clone(),
                    datatype: Some("xsd:string".to_string()),
                    language: Some("en".to_string()),
                }],
                "setup",
            )
            .map_err(|e| format!("Failed to add user name: {}", e))?;
            user.add_property(
                conn,
                "foundation:email",
                vec![Object::Literal {
                    value: email.clone(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                }],
                "setup",
            )
            .map_err(|e| format!("Failed to add user email: {}", e))?;

            foundation
                .add_property(
                    conn,
                    "foundation:runsOn",
                    vec![Object::Iri("foundation:ThisComputer".to_string())],
                    "setup",
                )
                .map_err(|e| format!("Failed to link FOUNDATION -> Computer: {}", e))?;

            let result = SetupResult {
                already_setup: false,
                user: UserInfo {
                    iri: "foundation:ThisUser".to_string(),
                    name: user_name,
                    email: Some(email),
                },
                computer: ComputerInfo {
                    iri: "foundation:ThisComputer".to_string(),
                    hostname,
                    operating_system: OperatingSystemInfo {
                        iri: "foundation:ThisOperatingSystem".to_string(),
                        name: os_info.name,
                        version: os_info.version,
                        kernel: os_info.kernel,
                    },
                    processor: ProcessorInfo {
                        iri: "foundation:ThisProcessor".to_string(),
                        model: cpu_info.model,
                        cores: cpu_info.cores,
                        architecture: cpu_info.architecture,
                    },
                    memory: MemoryInfo {
                        iri: "foundation:ThisMemory".to_string(),
                        capacity_gb: memory_info.capacity_gb,
                        memory_type: memory_info.memory_type,
                    },
                },
                foundation: FoundationInfo {
                    iri: "foundation:ThisFoundationInstance".to_string(),
                    release: SoftwareReleaseInfo {
                        iri: release_iri,
                        version_number: version,
                        license_type: Some("MIT".to_string()),
                    },
                },
            };

            let result_json = serde_json::to_string(&result).map_err(|e| e.to_string())?;
            computer
                .add_property(
                    conn,
                    "foundation:hasUser",
                    vec![Object::Iri("foundation:ThisUser".to_string())],
                    "setup",
                )
                .map_err(|e| format!("Failed to link Computer -> User: {}", e))?;

            Ok(result_json)
        })
        .await?;

    verification_state.consume(&token_to_consume)?;

    serde_json::from_str(&result_json).map_err(|e| e.to_string())
}

#[cfg(test)]
mod setup_email_verification_tests {
    use super::{setup_email_account_fingerprint, SetupEmailVerificationState};

    #[test]
    fn setup_email_test_is_bound_to_email_and_saved_credentials() {
        let state = SetupEmailVerificationState::default();
        let fingerprint = setup_email_account_fingerprint(
            "imap.example.test",
            993,
            true,
            "person@example.test",
            "password-one",
        );
        let token = state
            .record_success("person@example.test", &fingerprint)
            .unwrap();

        assert!(state
            .validate(&token, "PERSON@example.test", &fingerprint)
            .is_ok());
        assert!(state
            .validate(&token, "other@example.test", &fingerprint)
            .is_err());
        assert!(state
            .validate(
                &token,
                "person@example.test",
                &setup_email_account_fingerprint(
                    "imap.example.test",
                    993,
                    true,
                    "person@example.test",
                    "password-two",
                ),
            )
            .is_err());
    }

    #[test]
    fn newer_email_test_replaces_previous_token_for_same_identity() {
        let state = SetupEmailVerificationState::default();
        let first_fingerprint = setup_email_account_fingerprint(
            "imap.example.test",
            993,
            true,
            "person@example.test",
            "password-one",
        );
        let second_fingerprint = setup_email_account_fingerprint(
            "imap.example.test",
            993,
            true,
            "person@example.test",
            "password-two",
        );
        let first_token = state
            .record_success("person@example.test", &first_fingerprint)
            .unwrap();
        let second_token = state
            .record_success("person@example.test", &second_fingerprint)
            .unwrap();

        assert!(state
            .validate(&first_token, "person@example.test", &first_fingerprint)
            .is_err());
        assert!(state
            .validate(&second_token, "person@example.test", &second_fingerprint)
            .is_ok());
    }
}
