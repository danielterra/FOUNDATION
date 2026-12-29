//! Durable capture adapters for the upstream whatsapp-rust hooks.
//!
//! @story foundation:UserStory_1796129943147
//! @ac foundation:AcceptanceCriterion_1796129963314

use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use whatsapp_rust::{
    types::{durability_hook::InboundMessage, history_sync_admission::HistorySyncMetadata},
    Client, HistorySyncDurabilityHook, HistorySyncKey, HookResult, InboundDurabilityHook,
};
use whatsapp_rust::waproto::{protobuf::Message as _, whatsapp as wa};

use crate::{
    data_sync::{
        checkpoint::{advance_checkpoint_after_staged_page, load_checkpoint},
        staging::{stage_structured_event, StructuredEventInput},
    },
    owl::DbExecutor,
};

pub(crate) mod recovery;
pub(crate) use recovery::{register_explicit_history_request, ExplicitHistoryDispatch, HistoryIdentity, RECOVERY_RAW_SOURCE};

/// Exercise the upstream builder's real durability probe without connecting.
#[cfg(feature = "synthetic-harness")]
pub async fn synthetic_sdk_durability_probe(
    executor: DbExecutor,
    scope: String,
) -> Result<(), String> {
    let backend = crate::whatsapp_store::OntologyWhatsAppBackend::new(executor.clone())
        .synthetic_with_journal_scope(scope)?;
    let hook = Arc::new(OfficialWhatsAppCapture::new(
        executor,
        Arc::new(tokio::sync::Notify::new()),
    ));
    let _bot = whatsapp_rust::prelude::Bot::builder()
        .with_backend_arc(Arc::new(backend))
        .with_inbound_durability_hook_arc(hook)
        .build()
        .await
        .map_err(|_| "synthetic SDK builder failed".to_string())?;
    Ok(())
}

#[derive(Clone)]
pub(crate) struct OfficialWhatsAppCapture {
    executor: DbExecutor,
    worker_wake: Arc<tokio::sync::Notify>,
    app_handle: Option<tauri::AppHandle>,
    history_sync_events: Option<tokio::sync::broadcast::Sender<crate::commands::whatsapp::HistorySyncPageResult>>,
    authenticated_account: Arc<std::sync::RwLock<Option<String>>>,
    authenticated_data_source: Arc<std::sync::RwLock<Option<(String, String)>>>,
    history_replay_gate: Arc<std::sync::Mutex<HistoryReplayGate>>,
    #[cfg(test)]
    stop_after_page_commit: bool,
    #[cfg(feature = "paired-journal-pilot")]
    pending_journal_scope: Option<crate::whatsapp_store::PendingJournalScope>,
}

impl OfficialWhatsAppCapture {
    pub(crate) fn new(executor: DbExecutor, worker_wake: Arc<tokio::sync::Notify>) -> Self {
        Self {
            executor,
            worker_wake,
            app_handle: None,
            history_sync_events: None,
            #[cfg(test)]
            stop_after_page_commit: false,
            authenticated_account: Arc::new(std::sync::RwLock::new(None)),
            authenticated_data_source: Arc::new(std::sync::RwLock::new(None)),
            history_replay_gate: Arc::new(std::sync::Mutex::new(HistoryReplayGate::default())),
            #[cfg(feature = "paired-journal-pilot")]
            pending_journal_scope: None,
        }
    }

    pub(crate) fn with_app_handle(mut self, app_handle: tauri::AppHandle) -> Self {
        self.app_handle = Some(app_handle);
        self
    }

    pub(crate) fn with_history_sync_events(
        mut self,
        events: tokio::sync::broadcast::Sender<crate::commands::whatsapp::HistorySyncPageResult>,
    ) -> Self {
        self.history_sync_events = Some(events);
        self
    }

    async fn trigger_after_staging(&self, data_source_iri: &str) {
        if let Some(app) = &self.app_handle {
            crate::ai::functions::data_sync::trigger_transform_after_event(
                app,
                data_source_iri,
            )
            .await;
        }
    }

    async fn trigger_selected_raws_after_staging(&self, data_source_iri: &str, raw_iris: Vec<String>) {
        // The transaction already owns this work. Do not wait for automation
        // lookup, another transform, or media before acknowledging capture.
        if let Some(app) = self.app_handle.clone() {
            let source = data_source_iri.to_owned();
            tauri::async_runtime::spawn(async move {
                crate::ai::functions::data_sync::trigger_transform_automation_for_raws(
                    &app, &source, raw_iris,
                ).await;
            });
        }
    }

    #[cfg(feature = "paired-journal-pilot")]
    pub(crate) fn with_pending_journal_scope(
        mut self,
        scope: crate::whatsapp_store::PendingJournalScope,
    ) -> Self {
        self.pending_journal_scope = Some(scope);
        self
    }

    // @story foundation:UserStory_1794857495179
    // @ac foundation:AcceptanceCriterion_1794898585915
    pub(crate) async fn observe_authenticated_client(&self, client: &Arc<Client>) -> Result<(), String> {
        if let Some(account) = client
            .pn()
            .and_then(crate::commands::whatsapp::normalized_phone_from_pn_jid)
        {
            let account_changed = self
                .authenticated_account
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .as_deref()
                != Some(account.as_str());
            #[cfg(feature = "paired-journal-pilot")]
            if account_changed {
                if let Some(scope) = &self.pending_journal_scope {
                    scope.bind_account(&account)?;
                }
            }
            let data_source_iri = self.data_source_for_account(&account).await?;
            let was_new_account = mark_authenticated_account(
                &self.authenticated_account,
                &account,
            );
            if reserve_history_replay(&self.history_replay_gate, &account, Instant::now()) {
                // A hook is created once for each Bot connection attempt. Replay
                // its durable history notifications only on the first confirmed
                // event for that account. If a notification fails, later SDK
                // events may retry after a cooldown; ordinary event bursts do
                // not rescan the entire Pending queue.
                let mut retryable = match replay_pending_history_notifications(
                    &self.executor,
                    client,
                    &data_source_iri,
                )
                .await
                {
                    Ok(retryable) => retryable,
                    Err(_error) => {
                        crate::commands::log_backend(
                            "warn",
                            "[whatsapp] staged history notification recovery deferred reason=adapter_or_storage_error",
                        );
                        true
                    }
                };
                match recovery::resume_pages(&self.executor, &data_source_iri).await {
                    Ok(pages) => {
                        for page in pages {
                            self.trigger_selected_raws_after_staging(&data_source_iri, page).await;
                        }
                    }
                    Err(error) => {
                        crate::commands::log_backend("warn", &format!("[whatsapp] scoped history dispatch replay deferred: {error}"));
                        retryable = true;
                    }
                }
                finish_history_replay(&self.history_replay_gate, &account, retryable);
            }
            if was_new_account {
                // Kick the configured DataSync Automation once per authenticated
                // account, after the durable source has been ensured.
                self.trigger_after_staging(&data_source_iri).await;
            }
        }
        Ok(())
    }

    async fn data_source_for_account(&self, account: &str) -> Result<String, String> {
        if let Some((cached_account, data_source_iri)) = self
            .authenticated_data_source
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            if cached_account == account {
                return Ok(data_source_iri);
            }
        }
        let data_source_iri = crate::data_sync::source::ensure_whatsapp_data_source(
            &self.executor,
            account,
        )
        .await?;
        *self
            .authenticated_data_source
            .write()
            .unwrap_or_else(|error| error.into_inner()) =
            Some((account.to_string(), data_source_iri.clone()));
        Ok(data_source_iri)
    }

    /// Provision the account-scoped DataSource as soon as the authenticated
    /// client exposes its paired account, without starting notification replay.
    pub(crate) async fn ensure_source_for_authenticated_client(
        &self,
        client: &Client,
    ) -> Result<String, String> {
        let account = client
            .pn()
            .and_then(crate::commands::whatsapp::normalized_phone_from_pn_jid)
            .ok_or_else(|| "Authenticated WhatsApp account unavailable".to_string())?;
        #[cfg(feature = "paired-journal-pilot")]
        if let Some(scope) = &self.pending_journal_scope {
            scope.bind_account(&account)?;
        }
        self.data_source_for_account(&account).await
    }

    // @story foundation:UserStory_1794857495179
    // @ac foundation:AcceptanceCriterion_1794898585915
    async fn account_scope(&self, client: &Client) -> HookResult<String> {
        let account = client
            .pn()
            .and_then(crate::commands::whatsapp::normalized_phone_from_pn_jid)
            .ok_or_else(|| std::io::Error::other("Authenticated WhatsApp account unavailable"))?;
        #[cfg(feature = "paired-journal-pilot")]
        if let Some(scope) = &self.pending_journal_scope {
            scope
                .bind_account(&account)
                .map_err(std::io::Error::other)?;
        }
        *self
            .authenticated_account
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(account.clone());
        self.data_source_for_account(&account)
            .await
            .map_err(std::io::Error::other)
            .map_err(Into::into)
    }

    async fn observed_account_scope(&self) -> HookResult<String> {
        let account = self
            .authenticated_account
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| std::io::Error::other("Authenticated WhatsApp account unavailable"))?;
        self.data_source_for_account(&account)
            .await
            .map_err(std::io::Error::other)
            .map_err(Into::into)
    }

    fn prepare_message<'a>(
        data_source_iri: &'a str,
        inbound: &InboundMessage,
    ) -> HookResult<StructuredEventInput<'a>> {
        let chat = inbound.info.source.chat.to_string();
        let sender = inbound.info.source.sender.to_string();
        let message_id = inbound.info.id.to_string();
        if chat.is_empty() || sender.is_empty() || message_id.is_empty() {
            return Err(std::io::Error::other("Inbound message identity is incomplete").into());
        }

        // InboundMessage is the official SDK's complete decrypted structured
        // projection. Persist its serialized fields, not re-encoded protobuf bytes.
        let structured_payload = serialize_inbound_event(inbound).map_err(std::io::Error::other)?;
        let revision = hex::encode(Sha256::digest(structured_payload.as_bytes()));
        Ok(StructuredEventInput {
            data_source_iri,
            structured_payload,
            external_id: Some(message_id),
            revision: Some(revision),
            source_ref: "whatsapp-live".to_string(),
        })
    }
}

fn mark_authenticated_account(
    authenticated_account: &std::sync::RwLock<Option<String>>,
    account: &str,
) -> bool {
    let mut known_account = authenticated_account
        .write()
        .unwrap_or_else(|error| error.into_inner());
    let changed = known_account.as_deref() != Some(account);
    if changed {
        *known_account = Some(account.to_string());
    }
    changed
}

const HISTORY_NOTIFICATION_REPLAY_RETRY_DELAY: Duration = Duration::from_secs(30);
const HISTORY_NOTIFICATION_SOURCE_REF: &str = "whatsapp-history-notification";

#[derive(Default)]
struct HistoryReplayGate {
    account: Option<String>,
    last_attempt: Option<Instant>,
    in_flight: bool,
    retryable: bool,
}

fn reserve_history_replay(
    gate: &std::sync::Mutex<HistoryReplayGate>,
    account: &str,
    now: Instant,
) -> bool {
    let mut gate = gate.lock().unwrap_or_else(|error| error.into_inner());
    let changed_account = gate.account.as_deref() != Some(account);
    if changed_account {
        gate.account = Some(account.to_string());
        gate.last_attempt = None;
        gate.in_flight = false;
        gate.retryable = false;
    }
    if gate.in_flight {
        return false;
    }
    let due = changed_account
        || (gate.retryable
            && gate
                .last_attempt
                .is_some_and(|last| now.duration_since(last) >= HISTORY_NOTIFICATION_REPLAY_RETRY_DELAY));
    if due {
        gate.last_attempt = Some(now);
        gate.in_flight = true;
    }
    due
}

fn finish_history_replay(
    gate: &std::sync::Mutex<HistoryReplayGate>,
    account: &str,
    retryable: bool,
) {
    let mut gate = gate.lock().unwrap_or_else(|error| error.into_inner());
    if gate.account.as_deref() == Some(account) {
        gate.in_flight = false;
        gate.retryable = retryable;
    }
}

fn serialize_inbound_event(inbound: &InboundMessage) -> Result<String, String> {
    serde_json::to_string(inbound)
        .map_err(|_| "Decoded WhatsApp event serialization failed".to_string())
}

/// Reconstruct the official replay input from the decoded notification that
/// was persisted as a structured DataSource event.
pub(crate) fn staged_history_notification_wire(
    payload: &str,
) -> Result<(HistorySyncKey, Vec<u8>), String> {
    let value: serde_json::Value = serde_json::from_str(payload)
        .map_err(|_| "Staged history notification JSON is invalid".to_string())?;
    if value["kind"] != "history_sync_notification" {
        return Err("Staged RAW is not a history notification".to_string());
    }
    let key = HistorySyncKey::new(
        value["key"]["chat"].as_str().filter(|value| !value.is_empty())
            .ok_or_else(|| "Staged history notification chat is missing".to_string())?,
        value["key"]["sender"].as_str().filter(|value| !value.is_empty())
            .ok_or_else(|| "Staged history notification sender is missing".to_string())?,
        value["key"]["id"].as_str().filter(|value| !value.is_empty())
            .ok_or_else(|| "Staged history notification id is missing".to_string())?,
    );
    let notification: wa::message::HistorySyncNotification =
        serde_json::from_value(value["notification"].clone())
            .map_err(|_| "Staged history notification cannot be decoded".to_string())?;
    Ok((key, notification.encode_to_vec()))
}

/// Replays notifications durably staged in the account's DataSource. The SDK
/// remains the only owner of history transport and chunk decoding; a successful
/// replay consumes the control RAW with no domain entity result.
pub(crate) async fn replay_pending_history_notifications(
    executor: &DbExecutor,
    client: &Arc<Client>,
    data_source_iri: &str,
) -> Result<bool, String> {
    let mut retryable = false;
    let source = data_source_iri.to_string();
    let records = executor
        .read(move |conn| pending_history_notification_records(conn, &source))
        .await?;
    for (raw_iri, payload) in records {
        let (key, wire) = staged_history_notification_wire(&payload)?;
        if client.replay_history_sync_notification(&key, &wire).await.is_err() {
            retryable = true;
            continue;
        }
        let source = data_source_iri.to_string();
        executor.write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_iri)?;
                if raw.data_source_iri.as_deref() != Some(source.as_str())
                    || raw.raw_source_ref.as_deref() != Some(HISTORY_NOTIFICATION_SOURCE_REF)
                {
                    return Err("staged history notification source changed".into());
                }
                if raw.transform_status.as_deref() == Some(crate::core_ontology::data_sync::STATUS_PENDING) {
                    crate::core_ontology::data_sync::mark_raw_transformed(conn, &raw_iri, &[])?;
                }
                Ok(String::new())
            })
        }).await?;
    }
    Ok(retryable)
}

fn pending_history_notification_records(
    conn: &crate::eavto::Connection,
    data_source_iri: &str,
) -> Result<Vec<(String, String)>, String> {
    let candidates = crate::owl::query_by_predicate_literal_value(
        conn,
        "foundation:rawSourceRef",
        HISTORY_NOTIFICATION_SOURCE_REF,
    )
    .map_err(|error| error.to_string())?
    .triples;
    let mut records = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for triple in candidates {
        if !seen.insert(triple.subject.clone()) {
            continue;
        }
        let detail = crate::core_ontology::data_sync::inspect_raw_record(conn, &triple.subject)?;
        if detail.data_source_iri.as_deref() != Some(data_source_iri)
            || detail.transform_status.as_deref()
                != Some(crate::core_ontology::data_sync::STATUS_PENDING)
        {
            continue;
        }
        if let Some(payload) = detail.raw_payload {
            records.push((detail.iri, payload));
        }
    }
    Ok(records)
}

async fn complete_staged_notifications_for_key(
    executor: &DbExecutor,
    data_source_iri: &str,
    key: &HistorySyncKey,
) -> Result<(), String> {
    let match_chat = key.chat.clone();
    let match_sender = key.sender.clone();
    let match_id = key.id.clone();
    let mut snapshot = None;
    let mut cursor = None;
    loop {
        let source = data_source_iri.to_string();
        let expected_chat = match_chat.clone();
        let expected_sender = match_sender.clone();
        let expected_id = match_id.clone();
        let (page_snapshot, next, matches) = executor.read(move |conn| {
            let page = crate::core_ontology::data_sync::list_raw_records(
                conn,
                &source,
                Some(crate::core_ontology::data_sync::STATUS_PENDING),
                100,
                snapshot,
                cursor,
            )?;
            let mut matches = Vec::new();
            for summary in page.records {
                let detail = crate::core_ontology::data_sync::inspect_raw_record(conn, &summary.iri)?;
                if detail.raw_source_ref.as_deref() != Some("whatsapp-history-notification") { continue; }
                let Some(payload) = detail.raw_payload else { continue; };
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&payload) else { continue; };
                if value["key"]["chat"].as_str() == Some(expected_chat.as_str())
                    && value["key"]["sender"].as_str() == Some(expected_sender.as_str())
                    && value["key"]["id"].as_str() == Some(expected_id.as_str())
                {
                    matches.push(detail.iri);
                }
            }
            Ok::<_, String>((page.snapshot_tx, page.next_cursor, matches))
        }).await?;
        snapshot = Some(page_snapshot);
        for raw_iri in matches {
            let source = data_source_iri.to_string();
            executor.write(move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_iri)?;
                    if raw.data_source_iri.as_deref() == Some(source.as_str())
                        && raw.raw_source_ref.as_deref() == Some("whatsapp-history-notification")
                        && raw.transform_status.as_deref() == Some(crate::core_ontology::data_sync::STATUS_PENDING)
                    {
                        crate::core_ontology::data_sync::mark_raw_transformed(conn, &raw_iri, &[])?;
                    }
                    Ok(String::new())
                })
            }).await?;
        }
        match next {
            Some(next_cursor) => cursor = Some(next_cursor),
            None => break,
        }
    }
    Ok(())
}

async fn stage_prepared_event(
    executor: &DbExecutor,
    input: StructuredEventInput<'_>,
) -> Result<String, String> {
    stage_structured_event(executor, input).await
}

#[async_trait::async_trait]
impl InboundDurabilityHook for OfficialWhatsAppCapture {
    async fn on_messages(
        &self,
        client: Arc<Client>,
        batch: &[InboundMessage],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use crate::commands::whatsapp::capture_metrics::{record, Stage};
        record(Stage::HookEntered);
        let data_source_iri = self.account_scope(&client).await.map_err(|error| {
            record(Stage::HookAccountFailed);
            error
        })?;
        // Commit each complete event independently. If a later item fails, the
        // SDK retries the batch; earlier items are idempotent by source/event/revision.
        for inbound in batch {
            let input = Self::prepare_message(&data_source_iri, inbound).map_err(|error| {
                record(Stage::HookPreparationFailed);
                error
            })?;
            stage_prepared_event(&self.executor, input)
                .await
                .map_err(|error| {
                    record(Stage::HookPersistenceFailed);
                    std::io::Error::other(error)
                })?;
            // Successful staging includes idempotent repeats, not distinct RAWs.
            record(Stage::HookItemPersisted);
        }
        if !batch.is_empty() {
            self.trigger_after_staging(&data_source_iri).await;
        }
        record(Stage::HookCompleted);
        Ok(())
    }
}

/// Invoke the production durability hook in an explicitly enabled synthetic harness.
#[cfg(feature = "synthetic-harness")]
pub async fn synthetic_inbound_hook(
    executor: DbExecutor,
    client: Arc<Client>,
    batch: &[InboundMessage],
) -> HookResult<()> {
    let hook = OfficialWhatsAppCapture::new(executor, Arc::new(tokio::sync::Notify::new()));
    hook.on_messages(client, batch).await
}

/// Resume the same live RAW processing boundary used by the production worker.
#[cfg(feature = "synthetic-harness")]
pub async fn synthetic_consume_pending(
    executor: DbExecutor,
    client: Arc<Client>,
) -> Result<usize, String> {
    let hook = OfficialWhatsAppCapture::new(executor.clone(), Arc::new(tokio::sync::Notify::new()));
    let _ = hook
        .account_scope(&client)
        .await
        .map_err(|error| error.to_string())?;
    let scope = hook
        .observed_account_scope()
        .await
        .map_err(|error| error.to_string())?;
    crate::commands::whatsapp::synthetic_consume_official_live(&executor, scope).await
}

#[cfg(feature = "synthetic-harness")]
pub async fn synthetic_wait_for_worker(
    finished: &mut tokio::sync::watch::Receiver<bool>,
    wake: &tokio::sync::Notify,
    idle: std::time::Duration,
) -> Option<bool> {
    crate::commands::whatsapp::history_transform::wait_for_next_cycle(finished, wake, idle).await
}

#[cfg(test)]
mod structured_event_tests {
    use super::{
        finish_history_replay, history_message_external_id, history_page_accounting,
        mark_authenticated_account, pending_history_notification_records, reserve_history_replay, serialize_inbound_event,
        stage_prepared_event, staged_history_notification_wire, load_checkpoint,
        HISTORY_NOTIFICATION_SOURCE_REF,
        OfficialWhatsAppCapture, HistoryReplayGate,
    };
    use crate::data_sync::staging::{stage_structured_event, StructuredEventInput};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use whatsapp_rust::{
        wacore::types::{
            events::InboundMessage,
            message::{MessageInfo, MessageSource},
        },
        waproto::whatsapp as wa,
    };
    use whatsapp_rust::{
        types::history_sync_admission::HistorySyncMetadata,
        HistorySyncDurabilityHook, HistorySyncKey,
    };
    use whatsapp_rust::waproto::protobuf::Message as _;

    fn temp_executor() -> (tempfile::TempDir, crate::owl::DbExecutor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("official-ingress-test.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        crate::owl::Individual::new("foundation:Status_1773183515321")
            .assert_without_icon(&mut conn, "foundation:Status", "Active", "test")
            .expect("seed active BPMN status for DataSource Automation fixture");
        crate::owl::Individual::new("foundation:Automation_1797780812472")
            .assert_without_icon(
                &mut conn,
                "foundation:Automation",
                "WhatsApp Data Sync Transform fixture",
                "test",
            )
            .expect("seed the known MCP-created Automation identity for the isolated fixture");
        let checkpoint_class = "foundation:DataSyncCheckpoint";
        let mut schema = vec![
            crate::eavto::Triple::new(
                checkpoint_class,
                "rdf:type",
                crate::eavto::Object::Iri("owl:Class".into()),
            ),
            crate::eavto::Triple::new(
                checkpoint_class,
                "rdfs:label",
                crate::eavto::Object::Literal {
                    value: "Data Sync checkpoint".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ),
            crate::eavto::Triple::new(
                checkpoint_class,
                "rdfs:subClassOf",
                crate::eavto::Object::Iri("owl:Thing".into()),
            ),
        ];
        for property in ["foundation:hasStatus", "foundation:belongsToDataSource"] {
            let domains = crate::owl::query_by_entity_predicate(&conn, property, "rdfs:domain")
                .unwrap()
                .triples
                .into_iter()
                .filter_map(|triple| triple.object.as_iri().map(str::to_string))
                .collect::<Vec<_>>();
            for domain in domains.into_iter().chain([checkpoint_class.to_string()]) {
                schema.push(crate::eavto::Triple::new(
                    property,
                    "rdfs:domain",
                    crate::eavto::Object::Iri(domain),
                ));
            }
        }
        for property in ["checkpointPartitionKey", "checkpointCursor"] {
            let iri = format!("foundation:{property}");
            schema.extend([
                crate::eavto::Triple::new(
                    &iri,
                    "rdf:type",
                    crate::eavto::Object::Iri("owl:DatatypeProperty".into()),
                ),
                crate::eavto::Triple::new(
                    &iri,
                    "rdfs:label",
                    crate::eavto::Object::Literal {
                        value: property.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                crate::eavto::Triple::new(
                    &iri,
                    "rdfs:range",
                    crate::eavto::Object::Iri("xsd:string".into()),
                ),
                crate::eavto::Triple::new(
                    &iri,
                    "rdfs:domain",
                    crate::eavto::Object::Iri(checkpoint_class.into()),
                ),
            ]);
        }
        crate::eavto::store::assert_triples(&mut conn, &schema, "fixture").unwrap();
        (dir, crate::owl::DbExecutor::new(conn, path))
    }

    #[test]
    fn authenticated_history_replay_is_coalesced_and_retries_after_cooldown() {
        let authenticated_account = Arc::new(std::sync::RwLock::new(None));
        assert!(mark_authenticated_account(&authenticated_account, "acct-a"));
        assert!(!mark_authenticated_account(&authenticated_account, "acct-a"));
        assert!(mark_authenticated_account(&authenticated_account, "acct-b"));

        let gate = Arc::new(std::sync::Mutex::new(HistoryReplayGate::default()));
        let now = Instant::now();
        let workers: Vec<_> = (0..16)
            .map(|_| {
                let gate = gate.clone();
                std::thread::spawn(move || reserve_history_replay(&gate, "acct-a", now))
            })
            .collect();
        let first_replay_runs = workers
            .into_iter()
            .map(|worker| worker.join().expect("worker joins"))
            .filter(|ran| *ran)
            .count();

        assert_eq!(first_replay_runs, 1, "concurrent events coalesce to one scan");
        finish_history_replay(&gate, "acct-a", true);
        assert!(!reserve_history_replay(
            &gate,
            "acct-a",
            now + Duration::from_secs(29)
        ));
        assert!(reserve_history_replay(
            &gate,
            "acct-a",
            now + Duration::from_secs(30)
        ));
        finish_history_replay(&gate, "acct-a", false);
        assert!(!reserve_history_replay(
            &gate,
            "acct-a",
            now + Duration::from_secs(300)
        ));
        assert!(reserve_history_replay(
            &gate,
            "acct-b",
            now + Duration::from_secs(300)
        ));
    }

    #[tokio::test]
    async fn pending_history_replay_query_filters_source_and_account() {
        let (_dir, executor) = temp_executor();
        let first_source = crate::data_sync::source::ensure_whatsapp_data_source(
            &executor,
            "synthetic-account-a",
        )
            .await
            .unwrap();
        let second_source = crate::data_sync::source::ensure_whatsapp_data_source(
            &executor,
            "synthetic-account-b",
        )
            .await
            .unwrap();
        let first_notification = stage_structured_event(
            &executor,
            StructuredEventInput {
                data_source_iri: &first_source,
                structured_payload: r#"{"kind":"history_notification","key":{"id":"a"}}"#.into(),
                external_id: Some("history-a".into()),
                revision: None,
                source_ref: HISTORY_NOTIFICATION_SOURCE_REF.into(),
            },
        )
        .await
        .unwrap();
        let second_notification = stage_structured_event(
            &executor,
            StructuredEventInput {
                data_source_iri: &second_source,
                structured_payload: r#"{"kind":"history_notification","key":{"id":"b"}}"#.into(),
                external_id: Some("history-b".into()),
                revision: None,
                source_ref: HISTORY_NOTIFICATION_SOURCE_REF.into(),
            },
        )
        .await
        .unwrap();
        stage_structured_event(
            &executor,
            StructuredEventInput {
                data_source_iri: &first_source,
                structured_payload: r#"{"kind":"message"}"#.into(),
                external_id: Some("message-a".into()),
                revision: None,
                source_ref: "whatsapp-live".into(),
            },
        )
        .await
        .unwrap();

        let records = executor
            .read(move |conn| pending_history_notification_records(conn, &first_source))
            .await
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].0, first_notification);
        assert_ne!(records[0].0, second_notification);
        assert!(records[0].1.contains("history_notification"));
    }

    fn inbound_fixture() -> InboundMessage {
        let mut message = wa::Message::default();
        message.conversation = Some("synthetic structured content".to_string());
        let info = MessageInfo {
            id: "fixture-event-id".into(),
            source: MessageSource {
                chat: "100@g.us".parse().unwrap(),
                sender: "200@s.whatsapp.net".parse().unwrap(),
                is_group: true,
                ..Default::default()
            },
            ..Default::default()
        };
        InboundMessage::builder()
            .message(Arc::new(message))
            .info(Arc::new(info))
            .ephemeral_expiration(3600)
            .build()
    }

    #[test]
    fn structured_payload_keeps_sdk_message_and_envelope_metadata() {
        let payload = serialize_inbound_event(&inbound_fixture()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();

        assert_eq!(
            value["message"]["conversation"],
            "synthetic structured content"
        );
        assert_eq!(value["info"]["id"], "fixture-event-id");
        assert_eq!(value["info"]["source"]["chat"]["user"], "100");
        assert_eq!(value["info"]["source"]["chat"]["server"], "g.us");
        assert_eq!(value["info"]["source"]["sender"]["user"], "200");
        assert_eq!(
            value["info"]["source"]["sender"]["server"],
            "s.whatsapp.net"
        );
        assert_eq!(value["info"]["source"]["is_group"], true);
        assert_eq!(value["ephemeral_expiration"], 3600);
    }

    #[tokio::test]
    async fn authenticated_account_data_source_is_reused_before_first_message() {
        let (_dir, executor) = temp_executor();
        let capture = OfficialWhatsAppCapture::new(executor, Arc::new(tokio::sync::Notify::new()));
        let first = capture
            .data_source_for_account("synthetic-account-a")
            .await
            .unwrap();
        let repeated = capture
            .data_source_for_account("synthetic-account-a")
            .await
            .unwrap();
        let changed = capture
            .data_source_for_account("synthetic-account-b")
            .await
            .unwrap();
        assert_eq!(first, repeated);
        assert_ne!(first, changed);
        assert!(!first.contains("synthetic-account"));
        assert!(!changed.contains("synthetic-account"));
    }

    #[tokio::test]
    async fn failed_later_batch_item_returns_error_and_retry_of_prior_commit_deduplicates() {
        let (_dir, executor) = temp_executor();
        let capture = OfficialWhatsAppCapture::new(executor.clone(), Arc::new(tokio::sync::Notify::new()));
        let source = capture
            .data_source_for_account("synthetic-account-a")
            .await
            .unwrap();
        let first_input = StructuredEventInput {
            data_source_iri: &source,
            structured_payload: r#"{"event":"first"}"#.to_string(),
            external_id: Some("fixture-1".to_string()),
            revision: Some("rev-1".to_string()),
            source_ref: "whatsapp-live".to_string(),
        };
        let first_iri = stage_prepared_event(&executor, first_input).await.unwrap();
        let failed_second = stage_prepared_event(
            &executor,
            StructuredEventInput {
                data_source_iri: "foundation:DataSource_missing_fixture",
                structured_payload: r#"{"event":"second"}"#.to_string(),
                external_id: Some("fixture-2".to_string()),
                revision: Some("rev-1".to_string()),
                source_ref: "whatsapp-live".to_string(),
            },
        )
        .await;
        assert!(failed_second.is_err());

        let replayed_first = stage_prepared_event(
            &executor,
            StructuredEventInput {
                data_source_iri: &source,
                structured_payload: r#"{"event":"first"}"#.to_string(),
                external_id: Some("fixture-1".to_string()),
                revision: Some("rev-1".to_string()),
                source_ref: "whatsapp-live".to_string(),
            },
        )
        .await
        .unwrap();
        assert_eq!(first_iri, replayed_first);
    }

    #[tokio::test]
    async fn history_hook_stages_decoded_notification_and_each_message_idempotently() {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hook-correlated-recovery.db");
        let executor = crate::whatsapp_store::synthetic_whatsapp_executor(&path);
        let capture = OfficialWhatsAppCapture::new(executor.clone(), Arc::new(tokio::sync::Notify::new()));
        let account = "synthetic-history-account";
        let data_source_iri = capture.data_source_for_account(account).await.unwrap();
        *capture
            .authenticated_account
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(account.to_string());

        let key = HistorySyncKey::new(
            "synthetic-chat@s.whatsapp.net",
            "synthetic-sender@s.whatsapp.net",
            "history-notification-1",
        );
        let baseline_key = key.chat.clone();
        crate::whatsapp_store::persist_received_messages(&executor, vec![
            crate::whatsapp_store::IncomingWhatsAppMessage {
                conversation_key: baseline_key.clone(),
                conversation_name: None,
                message_key: "anchor-message|synthetic-sender|false".into(),
                sender: "synthetic-sender@s.whatsapp.net".into(),
                sender_identity: "synthetic-sender@s.whatsapp.net".into(),
                sender_name: None,
                sender_is_self: false,
                direction_observed: Some(false),
                recipient_identity: "synthetic-self".into(),
                recipient_name: None,
                recipient_is_self: true,
                recipient_is_conversation: false,
                content: "synthetic baseline".into(),
                payload_type: "conversation".into(),
                extraction_status: "available".into(),
                raw_payload: None,
                timestamp_seconds: 200,
                media_type: None,
                media: None,
                origin: "history",
            }
        ]).await.unwrap();
        let baseline = crate::whatsapp_store::WhatsAppRecoveryCheckpoint {
            message_id: "anchor-message".into(),
            timestamp_ms: 200_000,
            from_me: false,
            state: crate::whatsapp_store::WhatsAppRecoveryCheckpointState::LegacyRevalidation,
        };
        let conversation_iri = crate::whatsapp_store::stable_iri("WhatsAppConversation", &baseline_key);
        executor.write(move |conn| {
            crate::core_ontology::status::transition_entity_status(
                conn,
                &conversation_iri,
                crate::core_ontology::whatsapp::CONVERSATION_RECOVERING_MESSAGES_STATUS,
                "test",
            ).map(|_| String::new())
        }).await.unwrap();
        assert!(crate::whatsapp_store::begin_legacy_revalidation(
            &executor, baseline_key.clone(), baseline.clone(),
        ).await.unwrap());
        let request = crate::whatsapp_store::prepare_history_request(
            &executor, baseline_key.clone(), "history-request-1".into(), baseline.clone(),
        ).await.unwrap();
        crate::whatsapp_store::mark_history_request_sending(
            &executor, request.clone(), "history-request-1".into(),
        ).await.unwrap();
        super::register_explicit_history_request(
            &executor, &data_source_iri, "history-request-1", &baseline_key,
        ).await.unwrap();
        let expired_deadline_request = request.clone();
        executor.write(move |conn| {
            crate::owl::Individual::new(&expired_deadline_request)
                .replace_property_literals(
                    conn,
                    "foundation:whatsappRecoveryRequestResponseWaitUntil",
                    vec![crate::owl::Object::Literal {
                        value: "2000-01-01T00:00:00Z".into(),
                        datatype: Some("xsd:dateTime".into()),
                        language: None,
                    }],
                    "test",
                )
                .map(|_| String::new())
                .map_err(|error| error.to_string())
        }).await.unwrap();
        assert!(crate::whatsapp_store::history_response_is_candidate(
            &executor,
            "history-request-1".into(),
            baseline_key.clone(),
        ).await.unwrap(), "expired response deadline does not discard a correlated late page");
        let mut metadata = HistorySyncMetadata::default();
        metadata.sync_type = Some(3);
        metadata.chunk_order = Some(1);
        metadata.progress = Some(50);
        metadata.peer_data_request_session_id = Some("history-request-1");
        let mut notification = wa::message::HistorySyncNotification::default();
        notification.file_length = Some(7);
        notification.sync_type = Some(wa::message::HistorySyncType::RECENT);
        let notification_bytes = notification.encode_to_vec();
        capture
            .on_notification(&key, &metadata, &notification_bytes)
            .await
            .unwrap();

        let mut history = wa::HistorySync::default();
        history.sync_type = wa::history_sync::HistorySyncType::RECENT;
        let mut conversation = wa::Conversation::default();
        conversation.id = "synthetic-chat@s.whatsapp.net".to_string();
        let mut event = wa::WebMessageInfo::default();
        let mut message_key = wa::MessageKey::default();
        message_key.remote_jid = Some("synthetic-chat@s.whatsapp.net".to_string());
        message_key.id = Some("history-message-1".to_string());
        message_key.from_me = Some(false);
        event.key = whatsapp_rust::waproto::protobuf::MessageField::some(message_key);
        event.message_timestamp = Some(123);
        let mut history_message = wa::HistorySyncMsg::default();
        history_message.message =
            whatsapp_rust::waproto::protobuf::MessageField::some(event);
        conversation.messages.push(history_message);
        history.conversations.push(conversation);
        let mut repeated_conversation = wa::Conversation::default();
        repeated_conversation.id = "synthetic-chat@s.whatsapp.net".to_string();
        let mut repeated_event = wa::WebMessageInfo::default();
        let mut repeated_key = wa::MessageKey::default();
        repeated_key.remote_jid = Some("synthetic-chat@s.whatsapp.net".to_string());
        repeated_key.id = Some("history-message-2".to_string());
        repeated_key.from_me = Some(false);
        repeated_event.key = whatsapp_rust::waproto::protobuf::MessageField::some(repeated_key);
        repeated_event.message_timestamp = Some(124);
        let mut repeated_message = wa::HistorySyncMsg::default();
        repeated_message.message = whatsapp_rust::waproto::protobuf::MessageField::some(repeated_event);
        repeated_conversation.messages.push(repeated_message);
        history.conversations.push(repeated_conversation);
        let wire = history.encode_to_vec();
        let mut encoder = flate2::write::ZlibEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        );
        encoder.write_all(&wire).unwrap();
        let compressed = encoder.finish().unwrap();

        // A durable RAW alone is not authority to dispatch. Simulate a crash
        // after staging but before reservation confirmation.
        let early_raw = stage_structured_event(&executor, StructuredEventInput {
            data_source_iri: &data_source_iri,
            structured_payload: serde_json::json!({
                "conversation": {"id": baseline_key},
                "recovery_request_id": "history-request-1",
            }).to_string(),
            external_id: Some("uncommitted-scoped-raw".into()),
            revision: None,
            source_ref: super::recovery::RECOVERY_RAW_SOURCE.into(),
        }).await.unwrap();
        let unrelated_raw = stage_structured_event(&executor, StructuredEventInput {
            data_source_iri: &data_source_iri,
            structured_payload: r#"{"conversation":{"id":"other-conversation"}}"#.to_string(),
            external_id: Some("unrelated-normal-raw".into()),
            revision: None,
            source_ref: "whatsapp-live".into(),
        }).await.unwrap();
        let reopened = crate::whatsapp_store::synthetic_whatsapp_executor(&path);
        assert!(super::recovery::resume_pages(&reopened, &data_source_iri)
            .await.unwrap().is_empty());

        drop(capture);
        let recovered_capture = OfficialWhatsAppCapture::new(reopened.clone(), Arc::new(tokio::sync::Notify::new()));
        *recovered_capture.authenticated_account.write().unwrap() = Some(account.to_string());
        recovered_capture.on_compressed_chunk(&key, &metadata, &compressed).await.unwrap();
        drop(recovered_capture);

        let partition_key = "whatsapp-recovery-dispatch:history-request-1";
        let saved_cursor = load_checkpoint(&executor, &data_source_iri, partition_key)
            .await.unwrap().expect("hook persists the exact dispatch before releasing the reservation");
        let after_restart = super::recovery::resume_pages(&reopened, &data_source_iri)
            .await.unwrap();
        assert_eq!(after_restart.len(), 1);
        assert_eq!(after_restart[0].len(), 2);
        assert!(!after_restart[0].contains(&early_raw));
        assert!(!after_restart[0].contains(&unrelated_raw));
        let source_for_read = data_source_iri.clone();
        let unrelated_for_read = unrelated_raw.clone();
        let early_for_read = early_raw.clone();
        reopened.read(move |conn| {
            let (eligible, _) = crate::core_ontology::data_sync::list_eligible_raw_iris(
                conn, &source_for_read, 100, chrono::Utc::now(), &std::collections::HashSet::new(),
            )?;
            assert!(eligible.contains(&unrelated_for_read));
            assert!(!eligible.contains(&early_for_read));
            let status = crate::core_ontology::data_sync::inspect_raw_record(conn, &unrelated_for_read)?.transform_status;
            assert_eq!(status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
            Ok(())
        }).await.unwrap();
        let confirmed = crate::whatsapp_store::load_recovery_checkpoint(
            &executor, baseline_key.clone(),
        ).await.unwrap().unwrap();
        assert_eq!(confirmed.message_id, "history-message-1");
        assert_eq!(confirmed.timestamp_ms, 123_000);
        assert_eq!(confirmed.state, crate::whatsapp_store::WhatsAppRecoveryCheckpointState::LegacyRevalidation);
        let restarted_capture = OfficialWhatsAppCapture::new(
            reopened.clone(),
            Arc::new(tokio::sync::Notify::new()),
        );
        *restarted_capture
            .authenticated_account
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(account.to_string());
        restarted_capture
            .on_compressed_chunk(&key, &metadata, &compressed)
            .await
            .unwrap();
        assert_eq!(
            load_checkpoint(&executor, &data_source_iri, partition_key)
                .await
                .unwrap()
                .as_deref(),
            Some(saved_cursor.as_str()),
            "a new hook instance resumes from the persisted cursor idempotently"
        );
        let confirmed_before_bad_pages = crate::whatsapp_store::load_recovery_checkpoint(
            &executor, baseline_key.clone(),
        ).await.unwrap().unwrap();
        let mut uncorrelated = HistorySyncMetadata::default();
        uncorrelated.peer_data_request_session_id = Some("not-the-reserved-request");
        restarted_capture.on_compressed_chunk(&key, &uncorrelated, &compressed).await.unwrap();
        assert_eq!(
            crate::whatsapp_store::load_recovery_checkpoint(&executor, baseline_key.clone())
                .await.unwrap().unwrap(),
            confirmed_before_bad_pages,
            "an uncertain request with a different ID cannot advance the anchor",
        );

        let divergent_request = "history-request-divergent";
        let divergent_reservation = crate::whatsapp_store::prepare_history_request(
            &executor,
            baseline_key.clone(),
            divergent_request.into(),
            confirmed_before_bad_pages.clone(),
        ).await.unwrap();
        crate::whatsapp_store::mark_history_request_sending(
            &executor, divergent_reservation, divergent_request.into(),
        ).await.unwrap();
        super::register_explicit_history_request(
            &executor, &data_source_iri, divergent_request, &baseline_key,
        ).await.unwrap();
        let mut divergent_history = history.clone();
        for conversation in &mut divergent_history.conversations {
            conversation.id = "different-chat@s.whatsapp.net".into();
        }
        let divergent_wire = divergent_history.encode_to_vec();
        let mut divergent_encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        divergent_encoder.write_all(&divergent_wire).unwrap();
        let divergent_compressed = divergent_encoder.finish().unwrap();
        let mut divergent_metadata = HistorySyncMetadata::default();
        divergent_metadata.peer_data_request_session_id = Some(divergent_request);
        restarted_capture.on_compressed_chunk(&key, &divergent_metadata, &divergent_compressed).await.unwrap();
        assert_eq!(
            crate::whatsapp_store::load_recovery_checkpoint(&executor, baseline_key.clone())
                .await.unwrap().unwrap(),
            confirmed_before_bad_pages,
            "a response for another conversation cannot advance the selected conversation",
        );
        let conversation_iri = crate::whatsapp_store::stable_iri("WhatsAppConversation", &baseline_key);
        assert_eq!(executor.read(move |conn| {
            crate::owl::get_iri_property(conn, &conversation_iri, "foundation:hasStatus")
                .map_err(|error| error.to_string())
        }).await.unwrap().as_deref(), Some(crate::core_ontology::whatsapp::CONVERSATION_RECOVERING_MESSAGES_STATUS));

        let staged = executor
            .read(|conn| {
                crate::owl::query_by_predicate_literal_value(
                    conn,
                    "foundation:rawSourceRef",
                    super::recovery::RECOVERY_RAW_SOURCE,
                )
                .map(|result| result.triples)
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(staged.len(), 3, "two accepted messages and the pre-confirmation fixture stay durable, without new RAWs for wrong IDs or conversations");
        let payload = executor.read(move |conn| {
            for record in staged {
                let payload = crate::owl::query_by_entity_predicate(
                    conn, &record.subject, "foundation:rawPayload",
                ).map_err(|error| error.to_string())?
                    .triples.into_iter().find_map(|triple| triple.object.as_literal());
                if payload.as_deref().is_some_and(|payload| {
                    serde_json::from_str::<serde_json::Value>(payload).ok()
                        .and_then(|value| value["conversation"]["id"].as_str().map(str::to_string))
                        .as_deref() == Some("synthetic-chat@s.whatsapp.net")
                }) {
                    return Ok(payload);
                }
            }
            Ok(None)
        }).await.unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(value["kind"], "history_message");
        assert_eq!(value["conversation"]["id"], "synthetic-chat@s.whatsapp.net");
        assert_eq!(value["conversation"]["messages"].as_array().unwrap().len(), 0,
            "each RAW has only its individual message, not the page's sibling messages");
        assert!(
            ["history-message-1", "history-message-2"].contains(
                &value["history_message"]["message"]["key"]["id"]
                    .as_str()
                    .unwrap_or_default()
            ),
            "one item is stored in each history RAW"
        );

        let notifications = executor
            .read(|conn| {
                crate::owl::query_by_predicate_literal_value(
                    conn,
                    "foundation:rawSourceRef",
                    "whatsapp-history-notification",
                )
                .map(|result| result.triples)
                .map_err(|error| error.to_string())
            })
            .await
            .unwrap();
        assert_eq!(notifications.len(), 1);
        let notification_payload = executor
            .read({
                let event_iri = notifications[0].subject.clone();
                move |conn| {
                    crate::owl::query_by_entity_predicate(conn, &event_iri, "foundation:rawPayload")
                        .map(|result| result.triples.into_iter().find_map(|triple| triple.object.as_literal()))
                        .map_err(|error| error.to_string())
                }
            })
            .await
            .unwrap()
            .unwrap();
        let (replayed_key, replayed_wire) = staged_history_notification_wire(&notification_payload).unwrap();
        assert_eq!(replayed_key.id, key.id);
        assert_eq!(replayed_wire, notification_bytes, "protobuf wire bytes reconstruct exactly for the full fixture");
        let notification_iri = notifications[0].subject.clone();
        let notification_status = executor.read(move |conn| {
            crate::core_ontology::data_sync::inspect_raw_record(conn, &notification_iri)
                .map(|detail| detail.transform_status)
        }).await.unwrap();
        assert_eq!(notification_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));

        // The divergent response did not consume the reservation. A later
        // explicit end for its actual conversation may transition to Active.
        let mut terminal = wa::HistorySync::default();
        let mut terminal_conversation = wa::Conversation::default();
        terminal_conversation.id = baseline_key.clone();
        terminal_conversation.end_of_history_transfer_type = Some(
            wa::conversation::EndOfHistoryTransferType::COMPLETE_AND_NO_MORE_MESSAGE_REMAIN_ON_PRIMARY,
        );
        terminal.conversations.push(terminal_conversation);
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&terminal.encode_to_vec()).unwrap();
        let terminal_chunk = encoder.finish().unwrap();
        restarted_capture.on_compressed_chunk(&key, &divergent_metadata, &terminal_chunk).await.unwrap();
        let selected_iri = crate::whatsapp_store::stable_iri("WhatsAppConversation", &baseline_key);
        assert!(executor.read(move |conn| {
            let current = crate::owl::get_iri_property(conn, &selected_iri, "foundation:hasStatus")
                .map_err(|error| error.to_string())?;
            Ok(current.as_deref() == Some(crate::core_ontology::status::resolve_active_status(conn)?.as_str()))
        }).await.unwrap());
        assert_eq!(super::recovery::resume_pages(&executor, &data_source_iri).await.unwrap(), after_restart);

        // Ordinary manual peer requests still stage through Data Sync and wake
        // their original subscriber. They never widen the explicit allowlist.
        let (legacy_events, mut legacy_rx) = tokio::sync::broadcast::channel(2);
        let legacy_capture = restarted_capture.with_history_sync_events(legacy_events);
        let mut legacy_metadata = HistorySyncMetadata::default();
        legacy_metadata.peer_data_request_session_id = Some("fixture-manual-peer");
        legacy_capture.on_compressed_chunk(&key, &legacy_metadata, &compressed).await.unwrap();
        let notice = legacy_rx.try_recv().unwrap();
        assert_eq!(notice.request_id.as_deref(), Some("fixture-manual-peer"));
        assert!(notice.processed);
        assert_eq!(notice.message_count, 2);
        assert_eq!(super::recovery::resume_pages(&executor, &data_source_iri).await.unwrap(), after_restart);

        // Simulate a committed transform: a restart dispatches only the
        // remaining allowlisted RAW, never one already consumed.
        let consumed = after_restart[0][0].clone();
        executor.write(move |conn| {
            crate::core_ontology::data_sync::mark_raw_transformed(conn, &consumed, &[])?;
            Ok(String::new())
        }).await.unwrap();
        assert_eq!(
            super::recovery::resume_pages(&reopened, &data_source_iri).await.unwrap(),
            vec![vec![after_restart[0][1].clone()]],
        );


    }

    #[tokio::test]
    async fn malformed_history_chunk_propagates_failure_for_sdk_to_withhold_receipt() {
        let (_dir, executor) = temp_executor();
        let (history_events, mut history_events_rx) = tokio::sync::broadcast::channel(4);
        let capture = OfficialWhatsAppCapture::new(executor, Arc::new(tokio::sync::Notify::new()))
            .with_history_sync_events(history_events);
        let account = "synthetic-history-account";
        let data_source_iri = capture.data_source_for_account(account).await.unwrap();
        *capture
            .authenticated_account
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(account.to_string());
        let key = HistorySyncKey::new("chat", "sender", "bad-chunk");
        let error = capture
            .on_compressed_chunk(&key, &HistorySyncMetadata::default(), b"not-zlib")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("History chunk decompression failed"));
        assert!(matches!(
            history_events_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert_eq!(
            load_checkpoint(&capture.executor, &data_source_iri, "history-unclassified:0")
                .await
                .unwrap(),
            None,
            "decode failure cannot advance a history checkpoint"
        );
    }

    #[tokio::test]
    async fn history_hook_does_not_advance_partition_when_one_staged_item_fails() {
        use std::io::Write as _;

        let (_dir, executor) = temp_executor();
        let (history_events, mut history_events_rx) = tokio::sync::broadcast::channel(4);
        let capture = OfficialWhatsAppCapture::new(executor.clone(), Arc::new(tokio::sync::Notify::new()))
            .with_history_sync_events(history_events);
        let account = "synthetic-history-account";
        let data_source_iri = capture.data_source_for_account(account).await.unwrap();
        *capture
            .authenticated_account
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(account.to_string());
        let key = HistorySyncKey::new("synthetic-chat@s.whatsapp.net", "sender", "partial-page");
        let metadata = HistorySyncMetadata::default();

        let mut history = wa::HistorySync::default();
        history.sync_type = wa::history_sync::HistorySyncType::RECENT;
        let mut conversation = wa::Conversation::default();
        conversation.id = "synthetic-chat@s.whatsapp.net".to_string();
        let mut messages = Vec::new();
        for id in ["page-first", "page-conflict"] {
            let mut event = wa::WebMessageInfo::default();
            let mut message_key = wa::MessageKey::default();
            message_key.remote_jid = Some(conversation.id.clone());
            message_key.id = Some(id.to_string());
            message_key.from_me = Some(false);
            event.key = whatsapp_rust::waproto::protobuf::MessageField::some(message_key);
            event.message_timestamp = Some(123);
            let mut history_message = wa::HistorySyncMsg::default();
            history_message.message = whatsapp_rust::waproto::protobuf::MessageField::some(event);
            messages.push(history_message);
        }
        conversation.messages = messages;
        history.conversations.push(conversation.clone());

        // Pre-create a deterministic identity for the second item with a
        // conflicting payload. The hook must fail on that item after staging
        // the first one, without committing a page checkpoint or success event.
        let mut conversation_metadata = conversation.clone();
        conversation_metadata.messages.clear();
        let conflict_payload = serde_json::to_string(&serde_json::json!({
            "kind": "history_message",
            "sync_type": metadata.sync_type,
            "chunk_order": metadata.chunk_order,
            "progress": metadata.progress,
            "conversation": conversation_metadata,
            "history_message": history.conversations[0].messages[1],
        })).unwrap();
        let conflict_revision = hex::encode(Sha256::digest(conflict_payload.as_bytes()));
        let conflict_event_id = history_message_external_id(
            &conversation.id,
            &history.conversations[0].messages[1],
            &key,
            &metadata,
            0,
            1,
        );
        stage_structured_event(
            &executor,
            StructuredEventInput {
                data_source_iri: &data_source_iri,
                structured_payload: "synthetic conflicting payload".into(),
                external_id: Some(conflict_event_id),
                revision: Some(conflict_revision),
                source_ref: "whatsapp-history-message".into(),
            },
        )
        .await
        .unwrap();

        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&history.encode_to_vec()).unwrap();
        let compressed = encoder.finish().unwrap();
        let error = capture.on_compressed_chunk(&key, &metadata, &compressed).await.unwrap_err();
        assert!(error.to_string().contains("identity conflict"), "{error}");
        let partition = format!("history-conversation:{}", key.chat);
        assert_eq!(load_checkpoint(&executor, &data_source_iri, &partition).await.unwrap(), None);
        assert!(matches!(
            history_events_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        let staged_first = executor.read(|conn| {
            crate::owl::query_by_predicate_literal_value(conn, "foundation:rawSourceRef", "whatsapp-history-message")
                .map(|result| result.triples).map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(staged_first.len(), 2, "first item plus the pre-existing conflict remain durable");
    }

    #[test]
    fn history_page_accounting_does_not_claim_single_conversation_for_mixed_chunk() {
        let mut history = wa::HistorySync::default();
        let mut first = wa::Conversation::default();
        first.id = "first@s.whatsapp.net".to_string();
        let mut message = wa::WebMessageInfo::default();
        let mut key = wa::MessageKey::default();
        key.remote_jid = Some(first.id.clone());
        key.id = Some("message-1".to_string());
        key.from_me = Some(false);
        message.key = whatsapp_rust::waproto::protobuf::MessageField::some(key);
        message.message_timestamp = Some(123);
        let mut history_message = wa::HistorySyncMsg::default();
        history_message.message = whatsapp_rust::waproto::protobuf::MessageField::some(message);
        first.messages.push(history_message);
        history.conversations.push(first);
        let mut second = wa::Conversation::default();
        second.id = "second@g.us".to_string();
        second.messages.push(wa::HistorySyncMsg::default());
        history.conversations.push(second);

        let (count, anchor, conversation, multiple) = history_page_accounting(&history);
        assert_eq!(count, 1);
        assert!(anchor.is_none());
        assert!(conversation.is_none());
        assert!(multiple);

        let empty = wa::HistorySync::default();
        assert_eq!(history_page_accounting(&empty), (0, None, None, false));
    }

    #[test]
    fn explicit_end_type_is_scoped_to_one_named_conversation() {
        let mut history = wa::HistorySync::default();
        let mut conversation = wa::Conversation::default();
        conversation.id = "fixture@s.whatsapp.net".into();
        conversation.end_of_history_transfer_type = Some(
            wa::conversation::EndOfHistoryTransferType::COMPLETE_AND_NO_MORE_MESSAGE_REMAIN_ON_PRIMARY,
        );
        history.conversations.push(conversation);
        assert_eq!(
            super::history_page_terminal_record(&history),
            Some(("fixture@s.whatsapp.net".into(), Some(1)))
        );
        history.conversations.push(wa::Conversation::default());
        assert_eq!(super::history_page_terminal_record(&history), None);
    }

    #[test]
    fn history_message_identity_is_scoped_by_conversation_and_sender_direction() {
        let notification_key = HistorySyncKey::new("chat", "sender", "notification");
        let metadata = HistorySyncMetadata::default();
        let mut message = wa::WebMessageInfo::default();
        let mut key = wa::MessageKey::default();
        key.remote_jid = Some("chat-a@s.whatsapp.net".to_string());
        key.id = Some("same-provider-id".to_string());
        key.from_me = Some(false);
        message.key = whatsapp_rust::waproto::protobuf::MessageField::some(key.clone());
        let mut history_message = wa::HistorySyncMsg::default();
        history_message.message = whatsapp_rust::waproto::protobuf::MessageField::some(message.clone());
        let first = history_message_external_id(
            "chat-a@s.whatsapp.net", &history_message, &notification_key, &metadata, 0, 0,
        );
        assert_eq!(first, history_message_external_id(
            "chat-a@s.whatsapp.net", &history_message, &notification_key, &metadata, 7, 9,
        ), "stable message identity is independent of page position when provider key exists");
        assert_ne!(first, history_message_external_id(
            "chat-b@s.whatsapp.net", &history_message, &notification_key, &metadata, 0, 0,
        ));
        key.from_me = Some(true);
        message.key = whatsapp_rust::waproto::protobuf::MessageField::some(key);
        history_message.message = whatsapp_rust::waproto::protobuf::MessageField::some(message);
        assert_ne!(first, history_message_external_id(
            "chat-a@s.whatsapp.net", &history_message, &notification_key, &metadata, 0, 0,
        ));
    }
}

#[async_trait::async_trait]
impl HistorySyncDurabilityHook for OfficialWhatsAppCapture {
    async fn on_notification(
        &self,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        notification: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let scope = self.observed_account_scope().await?;
        let decoded = wa::message::HistorySyncNotification::decode_from_slice(notification)
            .map_err(|_| std::io::Error::other("History notification protobuf decode failed"))?;
        let structured_payload = serde_json::to_string(&serde_json::json!({
            "kind": "history_sync_notification",
            "account_source": scope,
            "key": { "chat": key.chat, "sender": key.sender, "id": key.id },
            "metadata": {
                "sync_type": metadata.sync_type,
                "chunk_order": metadata.chunk_order,
                "progress": metadata.progress,
                "file_length": metadata.file_length,
                "inline_payload_len": metadata.inline_payload_len,
                "peer_data_request_session_id": metadata.peer_data_request_session_id,
            },
            "notification": decoded,
        }))
        .map_err(|_| std::io::Error::other("History notification serialization failed"))?;
        let external_id = format!(
            "history-notification:{}:{}:{}:{:?}",
            key.chat, key.sender, key.id, metadata.sync_type
        );
        let revision = hex::encode(Sha256::digest(structured_payload.as_bytes()));
        stage_structured_event(
            &self.executor,
            StructuredEventInput {
                data_source_iri: &scope,
                structured_payload,
                external_id: Some(external_id),
                revision: Some(revision),
                source_ref: "whatsapp-history-notification".to_string(),
            },
        )
        .await
        .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> {
            Box::new(std::io::Error::other(error))
        })?;
        self.worker_wake.notify_one();
        Ok(())
    }

    async fn on_compressed_chunk(
        &self,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        compressed: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let scope = self.observed_account_scope().await?;
        let history = decode_history_chunk(compressed)
            .map_err(|message| std::io::Error::other(message))?;
        if let Some(request_id) = metadata.peer_data_request_session_id {
            let (owner, uncorrelated) = self.classify_recovery_response(&scope, request_id, &history)
                .await.map_err(std::io::Error::other)?;
            if let Some(owner) = owner {
                self.confirm_explicit_history_chunk(&scope, key, metadata, request_id, &owner, &history)
                    .await.map_err(std::io::Error::other)?;
                self.worker_wake.notify_one();
                return Ok(());
            }
            if uncorrelated {
                complete_staged_notifications_for_key(&self.executor, &scope, key)
                    .await.map_err(std::io::Error::other)?;
                return Ok(());
            }
        }
        let mut staged = 0usize;
        let mut staged_by_partition: std::collections::BTreeMap<
            String,
            (String, Option<(i64, String, bool)>, Vec<String>),
        > = std::collections::BTreeMap::new();
        for (conversation_index, conversation) in history.conversations.iter().enumerate() {
            let partition_key = if conversation.id.is_empty() {
                format!("history-unclassified:{}", metadata.chunk_order.unwrap_or_default())
            } else {
                format!("history-conversation:{}", conversation.id)
            };
            let mut conversation_raw_iris = Vec::new();
            let mut conversation_metadata = conversation.clone();
            conversation_metadata.messages.clear();
            for (message_index, history_message) in conversation.messages.iter().enumerate() {
                let payload = serde_json::to_string(&serde_json::json!({
                    "kind": "history_message",
                    "sync_type": metadata.sync_type,
                    "chunk_order": metadata.chunk_order,
                    "progress": metadata.progress,
                    // Persist one event per RAW. Conversation metadata remains
                    // available to the transformer without embedding every
                    // sibling message in each payload.
                    "conversation": conversation_metadata,
                    "history_message": history_message,
                }))
                .map_err(|_| std::io::Error::other("History message serialization failed"))?;
                let event_id = history_message_external_id(
                    &conversation.id,
                    history_message,
                    key,
                    metadata,
                    conversation_index,
                    message_index,
                );
                let revision = hex::encode(Sha256::digest(payload.as_bytes()));
                let raw_iri = stage_structured_event(
                    &self.executor,
                    StructuredEventInput {
                        data_source_iri: &scope,
                        structured_payload: payload,
                        external_id: Some(event_id),
                        revision: Some(revision),
                        source_ref: "whatsapp-history-message".to_string(),
                    },
                )
                .await
                .map_err(std::io::Error::other)?;
                conversation_raw_iris.push(raw_iri);
                staged += 1;
            }
            if !conversation_raw_iris.is_empty() {
                let anchor = conversation_anchor(conversation);
                let entry = staged_by_partition.entry(partition_key).or_insert_with(|| {
                    ("message-page".to_string(), anchor.clone(), Vec::new())
                });
                if anchor.as_ref().is_some_and(|candidate| {
                    entry.1.as_ref().is_none_or(|current| candidate.0 < current.0)
                }) {
                    entry.1 = anchor;
                }
                entry.2.extend(conversation_raw_iris);
            }
        }
        let mut status_raw_iris = Vec::new();
        for (status_index, status) in history.status_v3_messages.iter().enumerate() {
            let payload = serde_json::to_string(&serde_json::json!({
                "kind": "history_status",
                "sync_type": metadata.sync_type,
                "chunk_order": metadata.chunk_order,
                "progress": metadata.progress,
                "status": status,
            }))
            .map_err(|_| std::io::Error::other("History status serialization failed"))?;
            let event_id = status
                .key
                .as_option()
                .and_then(|key| key.id.as_deref())
                .filter(|id| !id.is_empty())
                .map(|id| format!("history-status:{id}"))
                .unwrap_or_else(|| {
                    format!("history-status-chunk:{}:{}", key.id, status_index)
                });
            let revision = hex::encode(Sha256::digest(payload.as_bytes()));
            let raw_iri = stage_structured_event(
                &self.executor,
                StructuredEventInput {
                    data_source_iri: &scope,
                    structured_payload: payload,
                    external_id: Some(event_id),
                    revision: Some(revision),
                    source_ref: "whatsapp-history-status".to_string(),
                },
            )
            .await
            .map_err(std::io::Error::other)?;
            status_raw_iris.push(raw_iri);
            staged += 1;
        }
        if !status_raw_iris.is_empty() {
            staged_by_partition.insert(
                "history-statuses".to_string(),
                ("status-page".to_string(), None, status_raw_iris),
            );
        }
        if staged == 0 {
            let payload = serde_json::to_string(&serde_json::json!({
                "kind": "history_sync_chunk",
                "sync_type": metadata.sync_type,
                "chunk_order": metadata.chunk_order,
                "progress": metadata.progress,
                "message_count": 0,
                "status_count": 0,
            }))
            .map_err(|_| std::io::Error::other("History chunk summary serialization failed"))?;
            let revision = hex::encode(Sha256::digest(payload.as_bytes()));
            let raw_iri = stage_structured_event(
                &self.executor,
                StructuredEventInput {
                    data_source_iri: &scope,
                    structured_payload: payload,
                    external_id: Some(format!(
                        "history-empty-chunk:{}:{}",
                        key.id,
                        metadata.chunk_order.unwrap_or_default()
                    )),
                    revision: Some(revision),
                    source_ref: "whatsapp-history-chunk".to_string(),
                },
            )
            .await
            .map_err(std::io::Error::other)?;
            staged_by_partition.insert(
                format!("history-empty:{}", key.id),
                (
                    "empty-page".to_string(),
                    None,
                    vec![raw_iri],
                ),
            );
        }
        // Every page item is durably staged before any continuation is advanced.
        // If a crash occurs before a checkpoint write, SDK notification replay
        // re-enters this hook and deterministic event identities make staging safe.
        for (partition_key, (page_kind, anchor, raw_iris)) in &staged_by_partition {
            let next_cursor = history_checkpoint_cursor(page_kind, key, metadata, anchor.clone());
            let expected_cursor = load_checkpoint(&self.executor, &scope, &partition_key)
                .await
                .map_err(std::io::Error::other)?;
            advance_checkpoint_after_staged_page(
                &self.executor,
                &scope,
                partition_key,
                expected_cursor.as_deref(),
                &next_cursor,
                raw_iris,
            )
            .await
            .map_err(std::io::Error::other)?;
        }
        complete_staged_notifications_for_key(&self.executor, &scope, key)
            .await
            .map_err(std::io::Error::other)?;
        // Ordinary peer requests retain their existing delivery for reimport/media subscribers.
        if let (Some(request_id), Some(events)) = (metadata.peer_data_request_session_id, &self.history_sync_events) {
            let (message_count, oldest_message_anchor, anchor_conversation, multiple_conversations) =
                history_page_accounting(&history);
            let _ = events.send(crate::commands::whatsapp::HistorySyncPageResult {
                request_id: Some(request_id.to_string()),
                processed: true,
                message_count,
                inserted_count: 0,
                succeeded: true,
                oldest_message_anchor,
                anchor_conversation,
                multiple_conversations,
                end_of_history_transfer_type: history_page_terminal_record(&history).and_then(|(_, end)| end),
            });
        }
        if staged > 0 {
            self.trigger_after_staging(&scope).await;
        }
        self.worker_wake.notify_one();
        Ok(())
    }
}

fn decode_history_chunk(compressed: &[u8]) -> Result<wa::HistorySync, String> {
    use std::io::Read as _;

    const MAX_DECOMPRESSED_HISTORY_BYTES: u64 = 64 * 1024 * 1024;
    let decoder = flate2::read::ZlibDecoder::new(compressed);
    let mut decompressed = Vec::new();
    decoder
        .take(MAX_DECOMPRESSED_HISTORY_BYTES + 1)
        .read_to_end(&mut decompressed)
        .map_err(|_| "History chunk decompression failed".to_string())?;
    if decompressed.is_empty() {
        return Err("History chunk is empty".to_string());
    }
    if decompressed.len() as u64 > MAX_DECOMPRESSED_HISTORY_BYTES {
        return Err("History chunk exceeds decompression limit".to_string());
    }
    wa::HistorySync::decode_from_slice(&decompressed)
        .map_err(|_| "History chunk protobuf decode failed".to_string())
}

fn history_page_accounting(
    history: &wa::HistorySync,
) -> (usize, Option<(i64, String, bool)>, Option<String>, bool) {
    let mut message_count = 0usize;
    let mut oldest_message_anchor: Option<(i64, String, bool)> = None;
    let mut anchor_conversation: Option<String> = None;
    let mut envelope_conversations = Vec::new();
    for conversation in &history.conversations {
        if !conversation.id.is_empty() && !envelope_conversations.contains(&conversation.id) {
            envelope_conversations.push(conversation.id.clone());
        }
    }
    let mut multiple_conversations = envelope_conversations.len() > 1;

    for conversation in &history.conversations {
        for history_message in &conversation.messages {
            let Some(message) = history_message.message.as_option() else { continue };
            let Some(key) = message.key.as_option() else { continue };
            let Some(message_id) = key.id.as_deref().filter(|id| !id.is_empty()) else { continue };
            let Some(timestamp_seconds) = message.message_timestamp else { continue };
            let chat = key.remote_jid.as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or(conversation.id.as_str());
            if chat.is_empty() || timestamp_seconds == 0 { continue; }

            if let Some(existing) = anchor_conversation.as_deref() {
                if existing != chat { multiple_conversations = true; }
            } else {
                anchor_conversation = Some(chat.to_string());
            }
            message_count += 1;
            let candidate = (
                i64::try_from(timestamp_seconds).unwrap_or(i64::MAX).saturating_mul(1000),
                message_id.to_string(),
                key.from_me.unwrap_or(false),
            );
            if oldest_message_anchor.as_ref().is_none_or(|current| candidate.0 < current.0) {
                oldest_message_anchor = Some(candidate);
            }
        }
    }

    if multiple_conversations {
        (message_count, None, None, true)
    } else {
        (message_count, oldest_message_anchor, anchor_conversation, false)
    }
}

fn history_page_terminal_record(history: &wa::HistorySync) -> Option<(String, Option<i32>)> {
    let [conversation] = history.conversations.as_slice() else {
        return None;
    };
    (!conversation.id.is_empty()).then(|| {
        (
            conversation.id.clone(),
            conversation.end_of_history_transfer_type.map(|value| value as i32),
        )
    })
}

fn conversation_anchor(
    conversation: &wa::Conversation,
) -> Option<(i64, String, bool)> {
    let mut oldest: Option<(i64, String, bool)> = None;
    for history_message in &conversation.messages {
        let Some(message) = history_message.message.as_option() else { continue };
        let Some(key) = message.key.as_option() else { continue };
        let Some(message_id) = key.id.as_deref().filter(|id| !id.is_empty()) else { continue };
        let Some(timestamp_seconds) = message.message_timestamp else { continue };
        if timestamp_seconds == 0 {
            continue;
        }
        let candidate = (
            i64::try_from(timestamp_seconds)
                .unwrap_or(i64::MAX)
                .saturating_mul(1000),
            message_id.to_string(),
            key.from_me.unwrap_or(false),
        );
        if oldest.as_ref().is_none_or(|current| candidate.0 < current.0) {
            oldest = Some(candidate);
        }
    }
    oldest
}

fn history_message_external_id(
    conversation_id: &str,
    history_message: &wa::HistorySyncMsg,
    notification_key: &HistorySyncKey,
    metadata: &HistorySyncMetadata<'_>,
    conversation_index: usize,
    message_index: usize,
) -> String {
    if let Some(message_key) = history_message
        .message
        .as_option()
        .and_then(|message| message.key.as_option())
        .filter(|message_key| message_key.id.as_deref().is_some_and(|id| !id.is_empty()))
    {
        // JSON tuple encoding avoids delimiter ambiguity while scoping an
        // external message ID by conversation, sender/participant and direction.
        let identity = serde_json::to_string(&(
            conversation_id,
            message_key.remote_jid.as_deref(),
            message_key.participant.as_deref(),
            message_key.from_me.unwrap_or(false),
            message_key.id.as_deref(),
        ))
        .unwrap_or_default();
        return format!("history-message:{identity}");
    }
    format!(
        "history-chunk:{}:{}:{}:{}",
        notification_key.id,
        metadata.chunk_order.unwrap_or_default(),
        conversation_index,
        message_index
    )
}

/// Serialized opaque provider continuation. Data Sync stores/compares the
/// cursor but does not interpret its JSON fields.
fn history_checkpoint_cursor(
    page_kind: &str,
    key: &HistorySyncKey,
    metadata: &HistorySyncMetadata<'_>,
    anchor: Option<(i64, String, bool)>,
) -> String {
    serde_json::json!({
        "provider": "whatsapp",
        "page_kind": page_kind,
        "notification_id": key.id,
        "request_id": metadata.peer_data_request_session_id,
        "sync_type": metadata.sync_type,
        "chunk_order": metadata.chunk_order,
        "progress": metadata.progress,
        "anchor": anchor.map(|(timestamp_ms, message_id, from_me)| {
            serde_json::json!({
                "timestamp_ms": timestamp_ms,
                "message_id": message_id,
                "from_me": from_me,
            })
        }),
    })
    .to_string()
}
