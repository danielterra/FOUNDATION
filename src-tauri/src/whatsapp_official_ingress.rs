//! Durable capture adapters for the upstream whatsapp-rust hooks.
//!
//! @story foundation:UserStory_1796129943147
//! @ac foundation:AcceptanceCriterion_1796129963314

use std::sync::Arc;

use bytes::Bytes;
use whatsapp_rust::{
    types::{durability_hook::InboundMessage, history_sync_admission::HistorySyncMetadata},
    Client, HistorySyncDurabilityHook, HistorySyncKey, HookResult, InboundDurabilityHook,
};

use crate::{owl::DbExecutor, whatsapp_store::RawHistoryHeader};

/// Exercise the upstream builder's real durability probe without connecting.
#[cfg(feature = "synthetic-harness")]
pub async fn synthetic_sdk_durability_probe(executor: DbExecutor, scope: String) -> Result<(), String> {
    let backend = crate::whatsapp_store::OntologyWhatsAppBackend::new(executor.clone())
        .synthetic_with_journal_scope(scope)?;
    let hook = Arc::new(OfficialWhatsAppCapture::new(executor, Arc::new(tokio::sync::Notify::new())));
    let _bot = whatsapp_rust::prelude::Bot::builder()
        .with_backend_arc(Arc::new(backend))
        .with_inbound_durability_hook_arc(hook)
        .build().await.map_err(|_| "synthetic SDK builder failed".to_string())?;
    Ok(())
}

#[derive(Clone)]
pub(crate) struct OfficialWhatsAppCapture {
    executor: DbExecutor,
    worker_wake: Arc<tokio::sync::Notify>,
    authenticated_account: Arc<std::sync::RwLock<Option<String>>>,
    #[cfg(feature = "paired-journal-pilot")]
    pending_journal_scope: Option<crate::whatsapp_store::PendingJournalScope>,
}

impl OfficialWhatsAppCapture {
    pub(crate) fn new(executor: DbExecutor, worker_wake: Arc<tokio::sync::Notify>) -> Self {
        Self {
            executor,
            worker_wake,
            authenticated_account: Arc::new(std::sync::RwLock::new(None)),
            #[cfg(feature = "paired-journal-pilot")]
            pending_journal_scope: None,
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
    pub(crate) fn observe_authenticated_client(&self, client: &Client) -> Result<(), String> {
        if let Some(account) = client
            .pn()
            .and_then(crate::commands::whatsapp::normalized_phone_from_pn_jid)
        {
            #[cfg(feature = "paired-journal-pilot")]
            if let Some(scope) = &self.pending_journal_scope {
                scope.bind_account(&account)?;
            }
            *self
                .authenticated_account
                .write()
                .unwrap_or_else(|error| error.into_inner()) = Some(account);
        }
        Ok(())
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
            scope.bind_account(&account).map_err(std::io::Error::other)?;
        }
        *self
            .authenticated_account
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(account.clone());
        crate::whatsapp_store::ensure_whatsapp_import_scope(&self.executor, &account)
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
        crate::whatsapp_store::ensure_whatsapp_import_scope(&self.executor, &account)
            .await
            .map_err(std::io::Error::other)
            .map_err(Into::into)
    }

    fn prepare_message(scope: &str, inbound: &InboundMessage) -> HookResult<crate::whatsapp_store::OfficialRawCaptureInput> {
        use whatsapp_rust::waproto::protobuf::Message as _;

        let chat = inbound.info.source.chat.to_string();
        let sender = inbound.info.source.sender.to_string();
        let message_id = inbound.info.id.to_string();
        if chat.is_empty() || sender.is_empty() || message_id.is_empty() {
            return Err(std::io::Error::other("Inbound message identity is incomplete").into());
        }

        // This is the decrypted protobuf projection supplied by the official SDK hook.
        // The SDK sends its positive ACK only after this durable capture succeeds.
        let payload = Bytes::from(inbound.message.encode_to_vec());
        let identity = format!("official-live-v1\0{scope}\0{chat}\0{sender}\0{message_id}");
        let header = RawHistoryHeader {
            chat_key: Some(chat),
            message_id: Some(message_id),
            from_me: Some(inbound.info.source.is_from_me),
            timestamp_ms: Some(inbound.info.timestamp.as_millis()),
            participant: Some(sender),
            sender_alt: inbound
                .info
                .source
                .sender_alt
                .as_ref()
                .map(ToString::to_string),
            recipient: inbound
                .info
                .source
                .recipient
                .as_ref()
                .map(ToString::to_string),
            is_group: Some(inbound.info.source.is_group),
            push_name: (!inbound.info.push_name.trim().is_empty())
                .then(|| inbound.info.push_name.to_string()),
            is_status_stanza: Some(inbound.info.is_status_stanza),
            ephemeral_expiration_seconds: inbound.ephemeral_expiration,
            ..RawHistoryHeader::default()
        };
        let kind = if inbound.info.is_status_stanza
            || inbound.info.source.chat.to_string() == "status@broadcast"
        {
            "official_status_capture"
        } else {
            "official_inbound_capture"
        };
        Ok(crate::whatsapp_store::OfficialRawCaptureInput {
            identity, kind, payload, format: "inbound-message-v1", extension: "pb", header,
        })
    }
}

#[async_trait::async_trait]
impl InboundDurabilityHook for OfficialWhatsAppCapture {
    async fn on_messages(
        &self,
        client: Arc<Client>,
        batch: &[InboundMessage],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let scope = self.account_scope(&client).await?;
        let captures = batch.iter().map(|inbound| Self::prepare_message(&scope, inbound))
            .collect::<HookResult<Vec<_>>>()?;
        crate::whatsapp_store::persist_official_raw_batch(&self.executor, scope, captures)
            .await.map_err(std::io::Error::other)?;
        // The durable row is the worker's source of truth. Wake only after the
        // whole SDK batch has committed so a crash/retry cannot make the worker
        // observe an incomplete batch as accepted.
        self.worker_wake.notify_one();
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
    let scope = hook.account_scope(&client).await.map_err(|error| error.to_string())?;
    crate::commands::whatsapp::synthetic_consume_official_live(&executor, scope).await
}

#[cfg(feature = "synthetic-harness")]
pub async fn synthetic_scan_page(
    executor: DbExecutor,
    client: Arc<Client>,
    cursor: Option<String>,
    limit: usize,
) -> Result<(usize, Option<String>), String> {
    let hook = OfficialWhatsAppCapture::new(executor.clone(), Arc::new(tokio::sync::Notify::new()));
    let scope = hook.account_scope(&client).await.map_err(|error| error.to_string())?;
    let (items, next) = crate::whatsapp_store::pending_official_raw_captures(&executor, scope, cursor, limit).await?;
    Ok((items.len(), next))
}

#[cfg(feature = "synthetic-harness")]
pub async fn synthetic_wait_for_worker(
    finished: &mut tokio::sync::watch::Receiver<bool>,
    wake: &tokio::sync::Notify,
    idle: std::time::Duration,
) -> Option<bool> {
    crate::commands::whatsapp::history_transform::wait_for_next_cycle(finished, wake, idle).await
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
        let identity = format!(
            "official-history-notification-v1\0{scope}\0{}\0{}\0{}\0{:?}",
            key.chat, key.sender, key.id, metadata.sync_type
        );
        crate::whatsapp_store::persist_official_raw_capture(
            &self.executor,
            scope,
            identity,
            "official_history_notification",
            Bytes::copy_from_slice(notification),
            "history-notification-v1",
            "pb",
            RawHistoryHeader {
                chat_key: Some(key.chat.clone()),
                message_id: Some(key.id.clone()),
                participant: Some(key.sender.clone()),
                history_sync_type: metadata.sync_type,
                history_chunk_order: metadata.chunk_order,
                history_progress: metadata.progress,
                history_request_id: metadata.peer_data_request_session_id.map(str::to_owned),
                ..RawHistoryHeader::default()
            },
        )
        .await
        .map(|_| ())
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
        let identity = format!(
            "official-history-chunk-v1\0{scope}\0{}\0{}\0{}\0{:?}\0{:?}",
            key.chat, key.sender, key.id, metadata.sync_type, metadata.chunk_order
        );
        crate::whatsapp_store::persist_official_raw_capture(
            &self.executor,
            scope,
            identity,
            "official_history_chunk",
            Bytes::copy_from_slice(compressed),
            "zlib-v1",
            "zlib",
            RawHistoryHeader {
                chat_key: Some(key.chat.clone()),
                message_id: Some(key.id.clone()),
                participant: Some(key.sender.clone()),
                history_sync_type: metadata.sync_type,
                history_chunk_order: metadata.chunk_order,
                history_progress: metadata.progress,
                history_request_id: metadata.peer_data_request_session_id.map(str::to_owned),
                ..RawHistoryHeader::default()
            },
        )
        .await
        .map(|_| ())
        .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> {
            Box::new(std::io::Error::other(error))
        })?;
        self.worker_wake.notify_one();
        Ok(())
    }
}
