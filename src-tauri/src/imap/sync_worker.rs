use mailparse::MailHeaderMap;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};
use sha2::Digest;

use crate::imap::extractor::{ParsedAttachment, ParsedEmail};
use crate::owl::{DbExecutor, Individual, Object};

mod incremental;

#[cfg(test)]
pub(crate) async fn capture_history_transform_fixture(
    db: &DbExecutor, source: &str, account_key: &str,
) -> Result<usize, String> {
    incremental::tests::capture_transform_fixture(db, source, account_key).await
}

#[cfg(test)]
pub(crate) async fn qa_control_capture(
    db: &DbExecutor, source: &str, account_key: &str, high: u32, request: Option<&str>,
) -> Result<usize, String> {
    incremental::tests::qa_control_capture(db, source, account_key, high, request).await
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct DataSyncImapAckContext {
    pub account_iri: String,
    pub folder: String,
    pub uid: u32,
    pub uid_validity: u32,
}

fn parse_imap_ack_context(source_ref: &str) -> Result<DataSyncImapAckContext, String> {
    let ack: DataSyncImapAckContext = serde_json::from_str(source_ref)
        .map_err(|_| "RawDataRecord IMAP acknowledgement context is invalid".to_string())?;
    if ack.account_iri.trim().is_empty()
        || ack.folder.trim().is_empty()
        || ack.uid == 0
        || ack.uid_validity == 0
    {
        return Err("RawDataRecord IMAP acknowledgement context is incomplete".into());
    }
    Ok(ack)
}

impl DataSyncImapAckContext {
    fn external_id(&self) -> String {
        format!(
            "imap:{}:{}:{}:{}",
            self.account_iri, self.folder, self.uid_validity, self.uid
        )
    }
}

fn validate_imap_source_context(
    namespace: &str,
    source_account: Option<&str>,
    expected_account: &str,
) -> Result<(), String> {
    if !namespace.starts_with("imap_") {
        return Err("RawDataRecord does not belong to an IMAP DataSource".into());
    }
    if source_account != Some(expected_account) {
        return Err("IMAP DataSource account does not match the source context".into());
    }
    Ok(())
}

fn parse_staged_email(payload: &str) -> Result<ParsedEmail, String> {
    serde_json::from_str(payload)
        .map_err(|_| "IMAP RawDataRecord payload is invalid".to_string())
}

fn staged_attachment_file_iri(attachment: &ParsedAttachment) -> String {
    format!(
        "foundation:File_{}",
        hex::encode(sha2::Sha256::digest(&attachment.content))
    )
}

fn unique_staged_attachments(attachments: &[ParsedAttachment]) -> Vec<&ParsedAttachment> {
    let mut seen = std::collections::HashSet::new();
    attachments
        .iter()
        .filter(|attachment| seen.insert(staged_attachment_file_iri(attachment)))
        .collect()
}

/// Materialize attachment bytes from one pending structured IMAP item.
/// The Data Sync upsert links the returned File IRIs to its Message.
pub(crate) async fn materialize_staged_attachments(
    executor: &DbExecutor,
    data_source_iri: &str,
    raw_record_iri: &str,
) -> Result<Vec<String>, String> {
    let source_config = crate::data_sync::source::load_data_source_config(executor, data_source_iri).await?;
    if source_config.transport_kind != crate::data_sync::source::TRANSPORT_INTEGRATED_LIBRARY {
        return Err("data_source_transport_not_integrated_library".into());
    }
    if source_config.sync_namespace.is_empty() {
        return Err("imap_data_source_namespace_missing".into());
    }

    let source_iri = data_source_iri.to_string();
    let raw_iri = raw_record_iri.to_string();
    let (provider, source_account, source_ref, payload) = executor
        .read(move |conn| {
            let provider = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:integratedLibraryProvider",
            )
            .map_err(|error| error.to_string())?;
            let source_account = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:sourceAccountIdentifier",
            )
            .map_err(|error| error.to_string())?;
            let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_iri)?;
            if raw.data_source_iri.as_deref() != Some(source_iri.as_str()) {
                return Err("staged_event_not_in_source".into());
            }
            if raw.transform_status.as_deref()
                != Some(crate::core_ontology::data_sync::STATUS_PENDING)
            {
                return Err("staged_event_not_pending".into());
            }
            Ok((
                provider,
                source_account,
                raw.raw_source_ref.unwrap_or_default(),
                raw.raw_payload.ok_or("staged_event_payload_missing")?,
            ))
        })
        .await?;

    if provider.as_deref() != Some("imap") {
        return Err("integrated_library_provider_mismatch".into());
    }
    let ack = parse_imap_ack_context(&source_ref)?;
    validate_imap_source_context(
        &source_config.sync_namespace,
        source_account.as_deref(),
        &ack.account_iri,
    )?;

    let email = parse_staged_email(&payload)?;
    let unique_attachments = unique_staged_attachments(&email.attachments);
    let mut file_iris = Vec::with_capacity(unique_attachments.len());
    for attachment in unique_attachments {
        let expected_iri = staged_attachment_file_iri(attachment);
        let file_iri = crate::files::persist_attachment_bytes(
            executor,
            &attachment.file_name,
            &attachment.mime_type,
            attachment.content.clone(),
            "data_sync",
        )
        .await?;
        if file_iri != expected_iri {
            return Err("imap_attachment_identity_mismatch".into());
        }
        file_iris.push(file_iri);
    }
    Ok(file_iris)
}

fn validate_raw_ready_for_ack(status: Option<&str>, transformed_result_count: usize) -> Result<bool, String> {
    if status == Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED) {
        return Ok(false);
    }
    if status != Some(crate::core_ontology::data_sync::STATUS_PENDING)
        || transformed_result_count == 0
    {
        return Err("IMAP item has no durable domain result; local confirmation refused".into());
    }
    Ok(true)
}

#[cfg(test)]
mod data_sync_ack_context_tests {
    use super::*;

    pub(super) async fn temp_executor() -> (tempfile::TempDir, std::path::PathBuf, DbExecutor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("imap-ack-integration.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        (dir, path.clone(), DbExecutor::new(conn, path))
    }

    pub(super) async fn configure_fixture_account(
        executor: &DbExecutor,
        account_iri: &str,
        port: u16,
    ) {
        executor.write(|conn| {
            let automation = "foundation:Automation_1797789106594";
            if !Individual::exists(conn, automation).map_err(|error| error.to_string())? {
                Individual::new(automation)
                    .assert_without_icon(conn, "foundation:Automation", "Synthetic IMAP transform", "test")
                    .map_err(|error| error.to_string())?;
            }
            Ok(String::new())
        }).await.unwrap();
        let source_iri = crate::data_sync::source::ensure_imap_data_source(executor, account_iri)
            .await.unwrap();
        let credential_iri = format!("{account_iri}_credential");
        let credential_for_write = credential_iri.clone();
        executor.write(move |conn| {
            Individual::new(&credential_for_write)
                .assert_without_icon(conn, "foundation:Credential", "Synthetic credential", "test")
                .map_err(|error| error.to_string())?;
            Individual::new(&credential_for_write)
                .add_property(conn, "foundation:credentialValue", vec![str_lit("synthetic-password")], "test")
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        }).await.unwrap();
        let settings = crate::data_sync::source::ImapDataSourceSettings {
            host: "127.0.0.1".into(), port, use_tls: false,
            username: "synthetic-user".into(), sync_interval_minutes: 1,
            monitored_folders: vec!["INBOX".into()],
        };
        crate::data_sync::integrated_library::set_data_source_settings(
            executor,
            &source_iri,
            "imap",
            serde_json::to_string(&settings).unwrap(),
            credential_iri,
        ).await.unwrap();
    }

    #[test]
    fn staged_email_defaults_to_no_attachments_and_rejects_malformed_parts() {
        let without_attachments = r#"{"message_id":"<fixture@example.test>","conversation_key":"fixture","from":"sender@example.test","to":[],"subject":"fixture","date":null,"body":"fixture","body_html":null}"#;
        assert!(parse_staged_email(without_attachments).unwrap().attachments.is_empty());

        let malformed = r#"{"message_id":"<fixture@example.test>","conversation_key":"fixture","from":"sender@example.test","to":[],"subject":"fixture","date":null,"body":"fixture","body_html":null,"attachments":"bad"}"#;
        assert_eq!(
            parse_staged_email(malformed).err().as_deref(),
            Some("IMAP RawDataRecord payload is invalid"),
        );
    }

    #[test]
    fn staged_attachment_identity_is_stable_and_content_addressed() {
        let attachment = |content: &[u8]| ParsedAttachment {
            file_name: "fixture.bin".into(),
            mime_type: "application/octet-stream".into(),
            content: content.to_vec(),
        };
        let first = staged_attachment_file_iri(&attachment(b"fixture attachment"));
        let retry = staged_attachment_file_iri(&attachment(b"fixture attachment"));
        let changed = staged_attachment_file_iri(&attachment(b"different attachment"));
        assert_eq!(first, retry);
        assert_ne!(first, changed);

        let duplicates = vec![attachment(b"fixture attachment"), attachment(b"fixture attachment")];
        assert_eq!(unique_staged_attachments(&duplicates).len(), 1);
    }

    #[test]
    fn parses_exact_source_ack_context() {
        let context = DataSyncImapAckContext {
            account_iri: "synthetic-imap-account-fixture".into(),
            folder: "INBOX".into(),
            uid: 17,
            uid_validity: 42,
        };
        let json = serde_json::to_string(&context).unwrap();
        assert_eq!(parse_imap_ack_context(&json).unwrap().uid, 17);
    }

    #[test]
    fn rejects_incomplete_or_malformed_ack_context() {
        assert!(parse_imap_ack_context("not-json").is_err());
        assert!(parse_imap_ack_context(
            r#"{"account_iri":"synthetic-imap-account-fixture","folder":"INBOX","uid":0,"uid_validity":42}"#
        ).is_err());
    }

    #[test]
    fn rejects_non_imap_or_mismatched_account_context() {
        assert!(validate_imap_source_context(
            "imap_example_account",
            Some("synthetic-imap-account-fixture"),
            "synthetic-imap-account-fixture",
        )
        .is_ok());
        assert!(validate_imap_source_context(
            "whatsapp_example_account",
            Some("synthetic-imap-account-fixture"),
            "synthetic-imap-account-fixture",
        )
        .is_err());
        assert!(validate_imap_source_context(
            "imap_example_account",
            Some("synthetic-imap-account-other"),
            "synthetic-imap-account-fixture",
        )
        .is_err());
        assert!(validate_imap_source_context(
            "imap_example_account",
            None,
            "synthetic-imap-account-fixture",
        )
        .is_err());
    }

    #[test]
    fn local_confirmation_requires_one_durable_email_result() {
        assert_eq!(
            validate_raw_ready_for_ack(
                Some(crate::core_ontology::data_sync::STATUS_PENDING),
                1,
            )
            .unwrap(),
            true
        );
        assert!(validate_raw_ready_for_ack(
            Some(crate::core_ontology::data_sync::STATUS_PENDING),
            0,
        )
        .is_err());
        assert!(validate_raw_ready_for_ack(
            Some(crate::core_ontology::data_sync::STATUS_PENDING),
            2,
        ).unwrap(), "a generic multi-entity result is durable input for one source item");
        assert_eq!(
            validate_raw_ready_for_ack(
                Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED),
                1,
            )
            .unwrap(),
            false
        );
        assert!(validate_raw_ready_for_ack(None, 1).is_err());
    }

    #[tokio::test]
    async fn integrated_ack_retry_keeps_committed_result_and_completes_same_raw() {
        let (_dir, db_path, mut executor) = temp_executor().await;
        let account_iri = "synthetic-imap-account-ack-retry-fixture";
        let data_source_iri = crate::data_sync::integrated_library::ensure_data_source(
            &executor,
            "imap",
            account_iri,
        )
        .await
        .unwrap();

        // No IMAP server is listening. Local ACK must not open a connection.
        configure_fixture_account(&executor, account_iri, 1).await;
        let ack = DataSyncImapAckContext {
            account_iri: account_iri.into(),
            folder: "INBOX".into(),
            uid: 77,
            uid_validity: 42,
        };
        let raw_iri = crate::data_sync::staging::stage_structured_event(
            &executor,
            crate::data_sync::staging::StructuredEventInput {
                data_source_iri: &data_source_iri,
                structured_payload: r#"{"message_id":"<ack-retry@example.test>"}"#.into(),
                external_id: Some(ack.external_id()),
                revision: None,
                source_ref: serde_json::to_string(&DataSyncImapAckContext {
                    uid: 78,
                    ..ack.clone()
                })
                .unwrap(),
            },
        )
        .await
        .unwrap();
        let result_iri = "foundation:Message_ack_retry_fixture";
        let raw_for_write = raw_iri.clone();
        executor
            .write(move |conn| {
                Individual::new(result_iri)
                    .assert_without_icon(
                        conn,
                        "foundation:Message",
                        "Synthetic committed message",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&raw_for_write)
                    .add_property(
                        conn,
                        "foundation:transformedInto",
                        vec![Object::Iri(result_iri.into())],
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();

        let failed =
            crate::data_sync::integrated_library::acknowledge_item(&executor, &raw_iri).await;
        assert!(failed.unwrap_err().contains("occurrence"));
        let (status_after_failure, error_after_failure, links_after_failure) = {
            let raw_for_read = raw_iri.clone();
            executor
                .read(move |conn| {
                    let detail =
                        crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_for_read)?;
                    let links = crate::owl::get_all_iri_properties(
                        conn,
                        &raw_for_read,
                        "foundation:transformedInto",
                    )
                    .map_err(|error| error.to_string())?;
                    Ok((detail.transform_status, detail.transform_error, links))
                })
                .await
                .unwrap()
        };
        assert_eq!(
            status_after_failure.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_PENDING)
        );
        assert_eq!(
            error_after_failure.as_deref(),
            Some("source_acknowledgement_failed")
        );
        assert_eq!(links_after_failure, vec![result_iri.to_string()]);
        // Simulate an app restart after the result is durable and before source acknowledgement succeeds.
        drop(executor);
        let reopened = crate::owl::Connection::open(&db_path).unwrap();
        executor = DbExecutor::new(reopened, db_path.clone());
        let reopened_state = {
            let raw_for_read = raw_iri.clone();
            executor
                .read(move |conn| {
                    let detail =
                        crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_for_read)?;
                    let links = crate::owl::get_all_iri_properties(
                        conn,
                        &raw_for_read,
                        "foundation:transformedInto",
                    )
                    .map_err(|error| error.to_string())?;
                    Ok((detail.transform_status, detail.transform_error, links))
                })
                .await
                .unwrap()
        };
        assert_eq!(
            reopened_state.0.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_PENDING)
        );
        assert_eq!(
            reopened_state.1.as_deref(),
            Some("source_acknowledgement_failed")
        );
        assert_eq!(reopened_state.2, vec![result_iri.to_string()]);

        let raw = raw_iri.clone();
        executor
            .write(move |conn| {
                let correct = serde_json::to_string(&ack).unwrap();
                crate::owl::replace_all_property_literals(
                    conn,
                    &raw,
                    "foundation:rawSourceRef",
                    &[&correct],
                    "test",
                )
                .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        for _ in 0..2 {
            crate::data_sync::integrated_library::acknowledge_item(&executor, &raw_iri)
                .await
                .unwrap();
        }
        let (final_status, final_error, final_links) = {
            let raw_for_read = raw_iri.clone();
            executor
                .read(move |conn| {
                    let detail =
                        crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_for_read)?;
                    let links = crate::owl::get_all_iri_properties(
                        conn,
                        &raw_for_read,
                        "foundation:transformedInto",
                    )
                    .map_err(|error| error.to_string())?;
                    Ok((detail.transform_status, detail.transform_error, links))
                })
                .await
                .unwrap()
        };
        assert_eq!(
            final_status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)
        );
        assert!(final_error.is_none());
        assert_eq!(
            final_links,
            vec![result_iri.to_string()],
            "retry must keep the original result link and create no duplicate"
        );

        let stale_ack = DataSyncImapAckContext {
            account_iri: account_iri.into(),
            folder: "INBOX".into(),
            uid: 78,
            uid_validity: 42,
        };
        let stale_raw = crate::data_sync::staging::stage_structured_event(
            &executor,
            crate::data_sync::staging::StructuredEventInput {
                data_source_iri: &data_source_iri,
                structured_payload: r#"{"message_id":"<stale-uidvalidity@example.test>"}"#.into(),
                external_id: Some(format!("imap:{account_iri}:INBOX:43:78")),
                revision: None,
                source_ref: serde_json::to_string(&stale_ack).unwrap(),
            },
        )
        .await
        .unwrap();
        let stale_result_iri = "foundation:Message_stale_uidvalidity_fixture";
        let stale_raw_for_write = stale_raw.clone();
        executor
            .write(move |conn| {
                Individual::new(stale_result_iri)
                    .assert_without_icon(
                        conn,
                        "foundation:Message",
                        "Synthetic stale message",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Individual::new(&stale_raw_for_write)
                    .add_property(
                        conn,
                        "foundation:transformedInto",
                        vec![Object::Iri(stale_result_iri.into())],
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        let stale_error =
            crate::data_sync::integrated_library::acknowledge_item(&executor, &stale_raw)
                .await
                .unwrap_err();
        assert!(stale_error.contains("occurrence"), "{stale_error}");
        let stale_raw_for_read = stale_raw.clone();
        let stale_detail = executor
            .read(move |conn| {
                let detail =
                    crate::core_ontology::data_sync::inspect_raw_record(conn, &stale_raw_for_read)?;
                let links = crate::owl::get_all_iri_properties(
                    conn,
                    &stale_raw_for_read,
                    "foundation:transformedInto",
                )
                .map_err(|error| error.to_string())?;
                Ok((detail.transform_status, detail.transform_error, links))
            })
            .await
            .unwrap();
        assert_eq!(
            stale_detail.0.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_PENDING)
        );
        assert_eq!(
            stale_detail.1.as_deref(),
            Some("source_acknowledgement_failed")
        );
        assert_eq!(stale_detail.2, vec![stale_result_iri.to_string()]);
    }

    #[tokio::test]
    async fn worker_loads_settings_from_the_data_source() {
        let (_dir, _db_path, executor) = temp_executor().await;
        let account_iri = "synthetic-imap-account-datasource-authority-fixture";
        configure_fixture_account(&executor, account_iri, 19991).await;
        let source_iri = crate::data_sync::source::integrated_library_data_source_iri("imap", account_iri);

        executor.write({
            let source = source_iri.clone();
            move |conn| {
                let alternate = "foundation:Automation_imap_worker_fixture";
                Individual::new(alternate)
                    .assert_without_icon(conn, "foundation:Automation", "Alternative transform", "test")
                    .map_err(|error| error.to_string())?;
                crate::owl::replace_all_property_iris(conn, &source, "foundation:transformAutomation", &[alternate], "test")
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            }
        }).await.unwrap();

        let source_for_read = source_iri.clone();
        let loaded = executor.read(move |conn| load_imap_data_source_config(conn, &source_for_read))
            .await.unwrap().expect("provisioned IMAP source");
        assert_eq!(loaded.account.iri, source_iri);
        assert_eq!(loaded.account.source_account_identifier, account_iri);
        assert_eq!(loaded.account.host, "127.0.0.1");
        assert_eq!(loaded.account.port, 19991);
        assert_eq!(loaded.account.username, "synthetic-user");
        assert_eq!(loaded.account.password, "synthetic-password");
        assert_eq!(loaded.account.monitored_folders, vec!["INBOX"]);
        for mode in [crate::data_sync::integrated_library::TRANSFORM_TRIGGER_MANUAL,
            crate::data_sync::integrated_library::TRANSFORM_TRIGGER_AFTER_EXTRACT] {
            executor.write({
                let source = source_iri.clone();
                move |conn| {
                    crate::owl::replace_all_property_literals(conn, &source, "foundation:transformTriggerMode", &[mode], "test")
                        .map_err(|error| error.to_string())?;
                    Ok(String::new())
                }
            }).await.unwrap();
            let source = source_iri.clone();
            assert!(executor.read(move |conn| load_imap_data_source_config(conn, &source))
                .await.unwrap().is_some(), "capture must not depend on transform mode {mode}");
        }
    }

    #[tokio::test]
    async fn startup_selects_idempotent_imap_datasources_per_account() {
        let (_dir, _db_path, executor) = temp_executor().await;
        let first_account = "synthetic-imap-account-source-startup-a";
        let second_account = "synthetic-imap-account-source-startup-b";
        configure_fixture_account(&executor, first_account, 19991).await;
        configure_fixture_account(&executor, second_account, 19992).await;
        executor
            .write(|conn| {
                Individual::new("foundation:Automation_1797789106594")
                    .assert_without_icon(
                        conn,
                        "foundation:Automation",
                        "Synthetic Data Sync transform",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();

        // The first source already exists. Startup must keep it and provision
        // only the missing source for the second account.
        let first_source = crate::data_sync::source::ensure_imap_data_source(
            &executor,
            first_account,
        )
        .await
        .unwrap();
        let other_provider_source =
            crate::data_sync::integrated_library::ensure_data_source(
                &executor,
                "whatsapp",
                "synthetic-account",
            )
            .await
            .unwrap();

        let selected = ensure_and_load_imap_data_sources(&executor).await.unwrap();
        assert_eq!(selected.len(), 2);
        assert!(selected.iter().any(|source| {
            source.account.source_account_identifier == first_account && source.data_source_iri == first_source
        }));
        assert!(selected.iter().any(|source| {
            source.account.source_account_identifier == second_account
                && source.data_source_iri
                    == crate::data_sync::integrated_library::data_source_iri("imap", second_account)
        }));
        assert!(selected
            .iter()
            .all(|source| source.data_source_iri != other_provider_source));

        let repeated = ensure_and_load_imap_data_sources(&executor).await.unwrap();
        assert_eq!(
            repeated
                .iter()
                .map(|source| source.data_source_iri.as_str())
                .collect::<Vec<_>>(),
            selected
                .iter()
                .map(|source| source.data_source_iri.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn imap_sync_history_uses_generic_sync_run_records() {
        let (_dir, _db_path, executor) = temp_executor().await;
        let data_source_iri = crate::data_sync::integrated_library::ensure_data_source(
            &executor,
            "imap",
            "synthetic-imap-history-account",
        )
        .await
        .unwrap();
        let source_for_run = data_source_iri.clone();
        let run_iri = executor
            .write(move |conn| {
                crate::core_ontology::data_sync::start_sync_run(conn, &source_for_run)
            })
            .await
            .unwrap();

        finish_data_source_sync_run(&executor, run_iri.clone(), 3, 1, Some("one staged item failed"))
            .await
            .unwrap();

        let run_for_read = run_iri.clone();
        let values = executor
            .read(move |conn| {
                Ok((
                    crate::owl::get_all_iri_properties(conn, &run_for_read, "rdf:type")
                        .map_err(|error| error.to_string())?,
                    crate::owl::get_iri_property(conn, &run_for_read, "foundation:belongsToDataSource")
                        .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(conn, &run_for_read, "foundation:runStagedCount")
                        .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(conn, &run_for_read, "foundation:runFailedCount")
                        .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(conn, &run_for_read, "foundation:runError")
                        .map_err(|error| error.to_string())?,
                ))
            })
            .await
            .unwrap();
        assert!(values.0.iter().any(|class| class == "foundation:SyncRun"));
        assert_eq!(values.1.as_deref(), Some(data_source_iri.as_str()));
        assert_eq!(values.2.as_deref(), Some("3"));
        assert_eq!(values.3.as_deref(), Some("1"));
        assert_eq!(values.4.as_deref(), Some("one staged item failed"));
    }
}

const DEFAULT_SYNC_INTERVAL_MINUTES: i64 = 15;
const MAX_EMAILS_PER_FETCH: usize = 50;
const RETRIES_BEFORE_ALERT: usize = 3;

fn should_alert_after_failure(failures: usize) -> bool {
    failures > RETRIES_BEFORE_ALERT
}

#[cfg(test)]
mod retry_policy_tests {
    #[test]
    fn alerts_only_after_three_retries() {
        for failures in 1..=3 {
            assert!(!super::should_alert_after_failure(failures));
        }
        assert!(super::should_alert_after_failure(4));
    }
}
const TCP_CONNECT_TIMEOUT_SECS: u64 = 20;
const TCP_SESSION_READ_TIMEOUT_SECS: u64 = 120;

#[derive(Clone)]
struct AccountConfig {
    /// DataSource IRI. Runtime status and history attach to this entity.
    iri: String,
    /// Stable provider account key stored on the DataSource.
    source_account_identifier: String,
    host: String,
    port: u16,
    use_tls: bool,
    username: String,
    password: String,
    sync_interval_minutes: i64,
    monitored_folders: Vec<String>,
}

#[derive(Clone)]
struct DataSourceAccountConfig {
    data_source_iri: String,
    account: AccountConfig,
}

pub async fn start_data_source_workers(app: AppHandle) {
    let executor = app.state::<DbExecutor>().inner().clone();

    let sources = match ensure_and_load_imap_data_sources(&executor).await {
        Ok(sources) => sources,
        Err(error) => {
            crate::imap::log_error(&format!("IMAP DataSource startup failed: {error}"));
            return;
        }
    };

    for source in sources {
        spawn_data_source_sync(executor.clone(), app.clone(), source);
    }
}

pub async fn start_data_source_sync(app: AppHandle, data_source_iri: String) -> Result<(), String> {
    let executor = app.state::<DbExecutor>().inner().clone();
    let data_source_for_read = data_source_iri.clone();
    let source = match executor
        .read(move |conn| load_imap_data_source_config(conn, &data_source_for_read))
        .await
    {
        Ok(Some(source)) => source,
        Ok(None) => {
            return Err("IMAP DataSource is not eligible for processing".into());
        }
        Err(error) => {
            return Err(format!("IMAP DataSource load failed: {error}"));
        }
    };

    spawn_data_source_sync(executor, app, source);
    Ok(())
}

struct HistoryRequest {
    folder: String,
    limit: usize,
    request_id: String,
    revalidate_generation: bool,
    reply: oneshot::Sender<Result<usize, String>>,
}

static HISTORY_QUEUES: OnceLock<Mutex<HashMap<String, mpsc::Sender<HistoryRequest>>>> = OnceLock::new();
static HISTORY_START_GATES: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();

pub async fn ensure_data_source_history_worker(app: AppHandle, data_source_iri: String) -> Result<(), String> {
    let gate = HISTORY_START_GATES.get_or_init(|| Mutex::new(HashMap::new()))
        .lock().unwrap().entry(data_source_iri.clone())
        .or_insert_with(|| Arc::new(AsyncMutex::new(()))).clone();
    let _guard = gate.lock().await;
    let running = HISTORY_QUEUES.get_or_init(|| Mutex::new(HashMap::new()))
        .lock().unwrap().get(&data_source_iri).is_some_and(|sender| !sender.is_closed());
    if running { return Ok(()); }
    start_data_source_sync(app, data_source_iri).await
}

pub async fn recover_data_source_history(
    data_source_iri: String,
    folder: String,
    limit: usize,
    request_id: String,
    revalidate_generation: bool,
) -> Result<usize, String> {
    if folder.trim().is_empty() || limit == 0 || limit > MAX_EMAILS_PER_FETCH
        || request_id.is_empty() || request_id.len() > 256
    {
        return Err("Invalid historical IMAP request".into());
    }
    let queues = HISTORY_QUEUES.get_or_init(|| Mutex::new(HashMap::new()));
    let sender = queues.lock().unwrap().get(&data_source_iri).cloned()
        .filter(|sender| !sender.is_closed())
        .ok_or("IMAP worker is unavailable")?;
    submit_history_request(sender, folder, limit, request_id, revalidate_generation).await
}

async fn submit_history_request(
    sender: mpsc::Sender<HistoryRequest>, folder: String, limit: usize, request_id: String,
    revalidate_generation: bool,
) -> Result<usize, String> {
    let (reply, response) = oneshot::channel();
    sender.try_send(HistoryRequest { folder, limit, request_id, revalidate_generation, reply })
        .map_err(|_| "IMAP history queue is busy or unavailable")?;
    response.await.map_err(|_| "IMAP worker stopped before completing the history page")?
}

// @story foundation:UserStory_1776972953892
// @ac foundation:AcceptanceCriterion_1780781149918
#[derive(Default)]
struct AccountWorkers {
    entries: Mutex<HashMap<String, (watch::Sender<bool>, Arc<AsyncMutex<()>>)>>,
}

impl AccountWorkers {
    fn replace(&self, iri: &str) -> (watch::Receiver<bool>, Arc<AsyncMutex<()>>) {
        let mut entries = self.entries.lock().unwrap();
        let gate = entries
            .get(iri)
            .map(|(_, gate)| gate.clone())
            .unwrap_or_else(|| Arc::new(AsyncMutex::new(())));
        if let Some((previous, _)) = entries.remove(iri) {
            let _ = previous.send(true);
        }
        let (sender, receiver) = watch::channel(false);
        entries.insert(iri.to_string(), (sender, gate.clone()));
        (receiver, gate)
    }
}

fn spawn_data_source_sync(executor: DbExecutor, app: AppHandle, source: DataSourceAccountConfig) {
    static WORKERS: OnceLock<AccountWorkers> = OnceLock::new();
    let (cancel, gate) = WORKERS
        .get_or_init(AccountWorkers::default)
        .replace(&source.data_source_iri);
    let (history_sender, history_requests) = mpsc::channel(8);
    HISTORY_QUEUES.get_or_init(|| Mutex::new(HashMap::new()))
        .lock().unwrap().insert(source.data_source_iri.clone(), history_sender);
    tauri::async_runtime::spawn(async move {
        // Wait for any in-flight sync/IDLE to finish before starting the replacement.
        let _guard = gate.lock().await;
        if !*cancel.borrow() {
            run_data_source_loop(executor, Some(app), source, cancel, history_requests).await;
        }
    });
}

async fn process_history_request(
    app: Option<&AppHandle>,
    executor: &DbExecutor,
    source: &str,
    account: &AccountConfig,
    cancel: &watch::Receiver<bool>,
    request: HistoryRequest,
) {
    let page_account = account.clone();
    let page_db = executor.clone();
    let page_cancel = cancel.clone();
    let folder = request.folder;
    let request_id = request.request_id;
    let limit = request.limit;
    let revalidate_generation = request.revalidate_generation;
    let result = tokio::task::spawn_blocking(move || {
        incremental::history_scan(&page_account, &page_db, &page_cancel, &folder, limit, &request_id, revalidate_generation)
    }).await.map_err(|_| "IMAP history worker failed".to_string()).and_then(|r| r);
    if result.as_ref().is_ok_and(|count| *count > 0) {
        if let Some(app) = app {
            let _ = crate::ai::functions::data_sync::trigger_transform_after_event(app, source).await;
            let _ = crate::ai::functions::data_sync::trigger_transform_after_extract(app, source).await;
        }
    }
    let _ = request.reply.send(result);
}

// @story foundation:UserStory_1776972972770
// @ac foundation:AcceptanceCriterion_1780781150128
// @ac foundation:AcceptanceCriterion_1780781150164
// @ac foundation:AcceptanceCriterion_1780781150205
// @ac foundation:AcceptanceCriterion_1780781150286
async fn run_data_source_loop(
    executor: DbExecutor,
    app: Option<AppHandle>,
    source: DataSourceAccountConfig,
    mut cancel: watch::Receiver<bool>,
    mut history_requests: mpsc::Receiver<HistoryRequest>,
) {
    let mut pending_history: Option<HistoryRequest> = None;
    const BACKOFFS: [u64; 3] = [5, 30, 120];
    let mut failure_count: usize = 0;
    let mut connection_recorded = false;

    loop {
        if *cancel.borrow() {
            return;
        }
        // Reload the DataSource-owned account mapping after IDLE and retries.
        let data_source_iri = source.data_source_iri.clone();
        let source = match executor
            .read(move |conn| load_imap_data_source_config(conn, &data_source_iri))
            .await
        {
            Ok(Some(current)) => current,
            _ => return,
        };
        let account = source.account.clone();
        let run_source_iri = source.data_source_iri.clone();
        let run_iri = match executor
            .write(move |conn| {
                crate::core_ontology::data_sync::start_sync_run(conn, &run_source_iri)
            })
            .await
        {
            Ok(run_iri) => Some(run_iri),
            Err(error) => {
                crate::imap::log_error(&format!("IMAP Data Sync run could not start: {error}"));
                None
            }
        };
        if let Some(app) = &app {
            let _ = app.emit(
                "data-source-sync-started",
                serde_json::json!({
                    "dataSourceIri": source.data_source_iri,
                    "sourceLabel": account.username,
                }),
            );
        }
        let account_clone = account.clone();
        let (db, handle, stopped) = (executor.clone(), app.clone(), cancel.clone());
        let result = tokio::task::spawn_blocking(move || {
            incremental::scan(&account_clone, &db, handle.as_ref(), &stopped)
        }).await;
        if *cancel.borrow() {
            if let Some(run_iri) = run_iri {
                let _ = finish_data_source_sync_run(
                    &executor,
                    run_iri,
                    0,
                    0,
                    Some("IMAP sync was cancelled before staging completed"),
                )
                .await;
            }
            return;
        }

        match result {
            Ok(Ok(stored_count)) => {
                failure_count = 0;
                if !connection_recorded {
                    let iri = account.iri.clone();
                    let result = executor
                        .write(move |conn| {
                            Individual::clear_property(
                                conn,
                                &iri,
                                "foundation:lastConnectionError",
                                "imap",
                            )
                            .ok();
                            Individual::clear_property(
                                conn,
                                &iri,
                                "foundation:isConnected",
                                "imap",
                            )
                            .ok();
                            Individual::new(&iri)
                                .add_property(
                                    conn,
                                    "foundation:isConnected",
                                    vec![bool_lit(true)],
                                    "imap",
                                )
                                .map_err(|e| e.to_string())?;
                            Ok(String::new())
                        })
                        .await;
                    match result {
                        Ok(_) => connection_recorded = true,
                        Err(error) => crate::imap::log_error(&format!(
                            "IMAP DataSource connection state could not be recorded: {error}"
                        )),
                    }
                }

                // @story foundation:UserStory_1797330106330
                // @ac foundation:AcceptanceCriterion_1797330175132
                // @ac foundation:AcceptanceCriterion_1797330175150
                let data_source_iri = source.data_source_iri.clone();
                if let Some(app) = &app {
                    let _ = app.emit(
                        "data-source-sync-finished",
                        serde_json::json!({
                            "dataSourceIri": data_source_iri,
                            "sourceLabel": account.username,
                            "storedCount": stored_count,
                        }),
                    );
                }

                if let Some(run_iri) = run_iri {
                    let _ = finish_data_source_sync_run(
                        &executor,
                        run_iri,
                        stored_count,
                        0,
                        None,
                    )
                    .await;
                }
                if stored_count > 0 {
                    if let Some(app) = &app {
                        let _ = crate::ai::functions::data_sync::trigger_transform_after_extract(app, &data_source_iri).await;
                    }
                }

                // Complete live capture first. Process at most one requested page,
                // then run live again before serving another historical request.
                if let Some(request) = pending_history.take().or_else(|| history_requests.try_recv().ok()) {
                    process_history_request(app.as_ref(), &executor, &source.data_source_iri, &account, &cancel, request).await;
                    continue;
                }

                // A queued page wakes IDLE. Close that session before the next
                // live scan and the requested historical page.
                let deadline = std::time::Instant::now() + poll_interval(&account);
                let (idle_stop, idle_cancel) = watch::channel(false);
                let mut idle_task = tokio::task::spawn_blocking(move || {
                    idle_wait_blocking(&account, &idle_cancel, deadline)
                });
                let pushed = tokio::select! {
                    result = &mut idle_task => result.unwrap_or(false),
                    request = history_requests.recv() => {
                        let _ = idle_stop.send(true);
                        let _ = idle_task.await;
                        pending_history = request;
                        continue;
                    },
                    _ = cancel.changed() => {
                        let _ = idle_stop.send(true);
                        let _ = idle_task.await;
                        return;
                    },
                };
                if !pushed && !*cancel.borrow() {
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline.into()) => {},
                        request = history_requests.recv() => { pending_history = request; },
                        _ = cancel.changed() => return,
                    }
                }
            }
            err => {
                if let Some(request) = pending_history.take().or_else(|| history_requests.try_recv().ok()) {
                    // A live sweep can fail for just one folder. Attempt the
                    // requested folder independently after the live sweep.
                    process_history_request(app.as_ref(), &executor, &source.data_source_iri, &account, &cancel, request).await;
                }
                let msg = match err {
                    Ok(Err(e)) => e,
                    Err(e) => e.to_string(),
                    Ok(Ok(_)) => unreachable!(),
                };

                if let Some(run_iri) = run_iri {
                    let _ = finish_data_source_sync_run(
                        &executor,
                        run_iri,
                        0,
                        1,
                        Some(&msg),
                    )
                    .await;
                }

                failure_count += 1;
                connection_recorded = false;

                if should_alert_after_failure(failure_count) {
                    if let Some(app) = &app {
                        let _ = app.emit(
                            "data-source-sync-finished",
                            serde_json::json!({
                                "dataSourceIri": source.data_source_iri,
                                "sourceLabel": account.username,
                                "error": msg,
                            }),
                        );
                    }
                    failure_count = 0;
                    let err_msg = msg.clone();
                    let account_iri = account.iri.clone();
                    executor
                        .write(move |conn| {
                            record_connection_error(conn, &account_iri, &err_msg)
                        })
                        .await
                        .ok();
                    crate::imap::log_error(&format!(
                        "IMAP sync failed for {} after 3 retries: {}",
                        account.iri, msg
                    ));
                    let wait = poll_interval(&account);
                    tokio::select! { _ = tokio::time::sleep(wait) => {}, request = history_requests.recv() => { pending_history = request; }, _ = cancel.changed() => return }
                } else {
                    let wait = BACKOFFS[(failure_count.saturating_sub(1)).min(2)];
                    tokio::select! { _ = tokio::time::sleep(Duration::from_secs(wait)) => {}, request = history_requests.recv() => { pending_history = request; }, _ = cancel.changed() => return }
                }
            }
        }
    }
}

async fn finish_data_source_sync_run(
    executor: &DbExecutor,
    run_iri: String,
    staged_count: usize,
    failed_count: usize,
    error: Option<&str>,
) -> Result<(), String> {
    let error = error.map(str::to_string);
    executor
        .write(move |conn| {
            crate::core_ontology::data_sync::finish_sync_run(
                conn,
                &run_iri,
                staged_count,
                failed_count,
                error.as_deref(),
            )?;
            Ok(String::new())
        })
        .await
        .map(|_| ())
}

// @story foundation:UserStory_1776972953912
// @ac foundation:AcceptanceCriterion_1780781149965
// @ac foundation:AcceptanceCriterion_1780781150004
// @ac foundation:AcceptanceCriterion_1780781150046
// @ac foundation:AcceptanceCriterion_1780781150084
fn record_connection_error(
    conn: &mut crate::eavto::Connection,
    account_iri: &str,
    error: &str,
) -> Result<String, String> {
    Individual::clear_property(conn, account_iri, "foundation:lastConnectionError", "imap").ok();
    Individual::new(account_iri)
        .add_property(
            conn,
            "foundation:lastConnectionError",
            vec![str_lit(error)],
            "imap",
        )
        .map_err(|e| e.to_string())?;
    Individual::clear_property(conn, account_iri, "foundation:isConnected", "imap").ok();
    Individual::new(account_iri)
        .add_property(
            conn,
            "foundation:isConnected",
            vec![bool_lit(false)],
            "imap",
        )
        .map_err(|e| e.to_string())?;

    let ts = chrono::Utc::now().timestamp_millis();
    let notif_iri = format!("foundation:AINotification_{}", ts);
    let title = "IMAP connection failure";
    Individual::new(&notif_iri)
        .assert(conn, "foundation:AINotification", title, "warning", "imap")
        .map_err(|e| format!("notif: {}", e))?;
    Individual::new(&notif_iri)
        .add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri("foundation:Pending".to_string())],
            "imap",
        )
        .map_err(|e| e.to_string())?;
    Individual::new(&notif_iri)
        .add_property(conn, "rdfs:comment", vec![str_lit(error)], "imap")
        .map_err(|e| e.to_string())?;
    Individual::new(&notif_iri)
        .add_property(
            conn,
            "foundation:notificationType",
            vec![str_lit("imap_connection_error")],
            "imap",
        )
        .map_err(|e| e.to_string())?;
    Individual::new(&notif_iri)
        .add_property(
            conn,
            "foundation:notificationSource",
            vec![Object::Iri(account_iri.to_string())],
            "imap",
        )
        .map_err(|e| e.to_string())?;

    Ok(String::new())
}

fn str_lit(v: &str) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("xsd:string".to_string()),
        language: None,
    }
}

fn bool_lit(v: bool) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("xsd:boolean".to_string()),
        language: None,
    }
}

/// Confirm one staged IMAP item from the final Data Sync CodeTask.
/// The RawDataRecord source reference carries the exact account, folder, UID,
/// and UIDVALIDITY captured before the item was staged.
// @story foundation:UserStory_1797330106330
// @ac foundation:AcceptanceCriterion_1797330175132
pub(crate) async fn acknowledge_imap_raw_record(
    executor: &DbExecutor,
    raw_record_iri: &str,
) -> Result<(), String> {
    let raw_iri = raw_record_iri.to_string();
    executor
        .write(move |conn| {
            let types = crate::owl::query_by_entity_predicate(conn, &raw_iri, "rdf:type")
                .map_err(|error| error.to_string())?;
            if !types
                .triples
                .iter()
                .any(|triple| triple.object.as_iri() == Some("foundation:RawDataRecord"))
            {
                return Err("IMAP acknowledgement input is not a RawDataRecord".into());
            }
            let raw_status = crate::owl::get_iri_property(conn, &raw_iri, "foundation:hasStatus")
                .map_err(|error| error.to_string())?;
            let transformed =
                crate::owl::query_by_entity_predicate(conn, &raw_iri, "foundation:transformedInto")
                    .map_err(|error| error.to_string())?;
            let transformed_iris = transformed
                .triples
                .iter()
                .filter_map(|triple| triple.object.as_iri())
                .map(str::to_string)
                .collect::<Vec<_>>();
            let source_iri =
                crate::owl::get_iri_property(conn, &raw_iri, "foundation:belongsToDataSource")
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "IMAP RawDataRecord has no DataSource".to_string())?;
            let namespace =
                crate::owl::get_literal_property(conn, &source_iri, "foundation:syncNamespace")
                    .map_err(|error| error.to_string())?
                    .unwrap_or_default();
            let source_account = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:sourceAccountIdentifier",
            )
            .map_err(|error| error.to_string())?;
            let source_ref =
                crate::owl::get_literal_property(conn, &raw_iri, "foundation:rawSourceRef")
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| {
                        "RawDataRecord has no IMAP acknowledgement context".to_string()
                    })?;
            if !validate_raw_ready_for_ack(raw_status.as_deref(), transformed_iris.len())? {
                return Ok(String::new());
            }
            let ack = parse_imap_ack_context(&source_ref)?;
            validate_imap_source_context(&namespace, source_account.as_deref(), &ack.account_iri)?;
            let external_id =
                crate::owl::get_literal_property(conn, &raw_iri, "foundation:externalId")
                    .map_err(|error| error.to_string())?;
            if external_id.as_deref() != Some(ack.external_id().as_str()) {
                return Err("IMAP source reference does not match the staged occurrence".into());
            }
            incremental::index_reply_header(
                conn,
                &source_iri,
                &namespace,
                &raw_iri,
                &transformed_iris,
            )?;
            crate::ai::functions::data_sync::complete_raw_after_source_ack(
                conn,
                &source_iri,
                &raw_iri,
            )?;
            Ok(String::new())
        })
        .await
        .map(|_| ())
}

fn poll_interval(account: &AccountConfig) -> Duration {
    let minutes = match account.sync_interval_minutes {
        1..=525600 => account.sync_interval_minutes, // preserve existing custom intervals
        _ => DEFAULT_SYNC_INTERVAL_MINUTES,
    };
    Duration::from_secs(minutes as u64 * 60)
}

fn idle_wait_blocking(
    account: &AccountConfig,
    cancel: &watch::Receiver<bool>,
    deadline: std::time::Instant,
) -> bool {
    match idle_connect(account, cancel, deadline) {
        Ok(pushed) => pushed,
        Err(_) => {
            crate::imap::log_error("IMAP IDLE unavailable; polling at the configured interval");
            false
        }
    }
}

fn tcp_connect(host: &str, port: u16) -> Result<TcpStream, String> {
    let addr = std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
        .map_err(|e| format!("DNS: {}", e))?
        .next()
        .ok_or_else(|| format!("DNS: no address for {}", host))?;
    TcpStream::connect_timeout(&addr, Duration::from_secs(TCP_CONNECT_TIMEOUT_SECS))
        .map_err(|e| format!("TCP: {}", e))
}

fn idle_connect(
    account: &AccountConfig,
    cancel: &watch::Receiver<bool>,
    deadline: std::time::Instant,
) -> Result<bool, String> {
    let tcp = tcp_connect(&account.host, account.port)?;
    tcp.set_read_timeout(Some(Duration::from_secs(TCP_CONNECT_TIMEOUT_SECS)))
        .map_err(|e| e.to_string())?;
    tcp.set_write_timeout(Some(Duration::from_secs(TCP_CONNECT_TIMEOUT_SECS)))
        .map_err(|e| e.to_string())?;
    if account.use_tls {
        let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
        let stream = tls
            .connect(&account.host, tcp)
            .map_err(|e| format!("TLS: {e}"))?;
        idle_until(stream, account, cancel, deadline)
    } else {
        idle_until(tcp, account, cancel, deadline)
    }
}

fn idle_until<T: Read + Write + imap::extensions::idle::SetReadTimeout>(
    stream: T,
    account: &AccountConfig,
    cancel: &watch::Receiver<bool>,
    deadline: std::time::Instant,
) -> Result<bool, String> {
    let mut client = imap::Client::new(stream);
    client.read_greeting().map_err(|e| e.to_string())?;
    let mut session = client
        .login(&account.username, &account.password)
        .map_err(|(e, _)| format!("login: {e}"))?;
    if !session
        .capabilities()
        .map_err(|e| e.to_string())?
        .has_str("IDLE")
    {
        session.logout().ok();
        return Ok(false);
    }
    session
        .examine(
            account
                .monitored_folders
                .first()
                .ok_or("Missing IMAP mailbox")?,
        )
        .map_err(|e| e.to_string())?;
    let mut pushed = false;
    while !*cancel.borrow() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let outcome = session
            .idle()
            .timeout(remaining.min(Duration::from_secs(5)))
            .keepalive(false)
            .wait_while(imap::extensions::idle::stop_on_any)
            .map_err(|e| e.to_string())?;
        if !matches!(outcome, imap::extensions::idle::WaitOutcome::TimedOut) {
            pushed = true;
            break;
        }
    }
    session.logout().ok();
    Ok(pushed)
}

fn extract_addr(s: &str) -> String {
    let s = s.trim();
    if let (Some(a), Some(b)) = (s.find('<'), s.rfind('>')) {
        if a < b {
            return s[a + 1..b].trim().to_lowercase();
        }
    }
    s.to_lowercase()
}

fn extract_first_addr(header: &str) -> String {
    extract_addr(header)
}

fn parse_addr_list(header: &str) -> Vec<String> {
    if header.contains('<') {
        let mut addrs = vec![];
        let mut remaining = header;
        while let Some(a) = remaining.find('<') {
            if let Some(b) = remaining[a..].find('>') {
                let addr = remaining[a + 1..a + b].trim().to_lowercase();
                if !addr.is_empty() {
                    addrs.push(addr);
                }
                remaining = &remaining[a + b + 1..];
            } else {
                break;
            }
        }
        addrs
    } else {
        header
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty() && s.contains('@'))
            .collect()
    }
}

#[cfg(test)]
fn parse_raw_email(raw: &[u8]) -> Result<ParsedEmail, String> {
    parse_raw_email_with_fallback(
        raw,
        &format!("gen-{}", chrono::Utc::now().timestamp_millis()),
    )
}

fn parse_raw_email_with_fallback(
    raw: &[u8],
    fallback_message_id: &str,
) -> Result<ParsedEmail, String> {
    let parsed = mailparse::parse_mail(raw).map_err(|e| e.to_string())?;

    let parse_reference_ids = |header: &str| -> Vec<String> {
        parsed.headers.get_all_values(header).iter()
            .flat_map(|value| value.split_whitespace())
            .map(|id| id.trim().trim_start_matches('<').trim_end_matches('>'))
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let references = parse_reference_ids("References");
    let in_reply_to = parse_reference_ids("In-Reply-To");

    let message_id = parsed
        .headers
        .get_first_value("Message-ID")
        .map(|id| {
            id.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_string()
        })
        .unwrap_or_else(|| fallback_message_id.to_string());

    let conversation_key = references
        .first()
        .or_else(|| in_reply_to.first())
        .cloned()
        .unwrap_or_else(|| message_id.clone());

    let from = extract_first_addr(&parsed.headers.get_first_value("From").unwrap_or_default());

    let to: Vec<String> =
        parse_addr_list(&parsed.headers.get_first_value("To").unwrap_or_default());

    let subject = parsed
        .headers
        .get_first_value("Subject")
        .unwrap_or_default();

    let date = parsed
        .headers
        .get_first_value("Date")
        .and_then(|d| mailparse::dateparse(&d).ok())
        .and_then(|ts| {
            chrono::DateTime::from_timestamp(ts, 0)
                .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        });

    let (body, body_html) = extract_bodies(&parsed);
    let attachments = collect_attachments(&parsed);

    Ok(ParsedEmail {
        message_id,
        conversation_key,
        references,
        in_reply_to,
        from,
        to,
        subject,
        date,
        body,
        body_html,
        attachments,
    })
}

/// Walks the full MIME tree and returns the first text/plain and text/html body
/// parts found, ignoring attachment parts. Real-world emails nest these inside
/// multipart/alternative (often wrapped again in multipart/mixed), so a flat scan
/// of the top-level subparts misses the html alternative — hence the recursion.
fn extract_bodies(mail: &mailparse::ParsedMail) -> (String, Option<String>) {
    let mut plain: Option<String> = None;
    let mut html: Option<String> = None;
    collect_bodies(mail, &mut plain, &mut html);
    let body = plain
        .filter(|body| !body.trim().is_empty())
        .or_else(|| html.as_deref().map(html_to_readable_text))
        .unwrap_or_default();
    (body, html)
}

fn html_to_readable_text(html: &str) -> String {
    let document = dom_query::Document::from(html);
    document
        .select("script, style, noscript, template, head")
        .remove();
    document.formatted_text().to_string()
}

fn collect_bodies(
    mail: &mailparse::ParsedMail,
    plain: &mut Option<String>,
    html: &mut Option<String>,
) {
    if mail.subparts.is_empty() {
        if part_is_attachment(mail) {
            return;
        }
        let mime = mail.ctype.mimetype.as_str();
        if mime == "text/plain" {
            if plain.is_none() {
                *plain = mail.get_body().ok();
            }
        } else if mime == "text/html" {
            if html.is_none() {
                *html = mail.get_body().ok();
            }
        } else if mime.starts_with("text/") && plain.is_none() {
            // Fallback for single-part text emails with an uncommon subtype.
            *plain = mail.get_body().ok();
        }
        return;
    }
    for part in &mail.subparts {
        collect_bodies(part, plain, html);
    }
}

fn collect_attachments(mail: &mailparse::ParsedMail) -> Vec<ParsedAttachment> {
    let mut out = Vec::new();
    collect_attachments_recursive(mail, &mut out);
    out
}

fn collect_attachments_recursive(mail: &mailparse::ParsedMail, out: &mut Vec<ParsedAttachment>) {
    for part in &mail.subparts {
        if part_is_attachment(part) {
            if let Some(name) = extract_attachment_filename(part) {
                match part.get_body_raw() {
                    Ok(content) => {
                        out.push(ParsedAttachment {
                            file_name: name,
                            mime_type: part.ctype.mimetype.clone(),
                            content,
                        });
                    }
                    Err(e) => {
                        crate::imap::log_error(&format!(
                            "IMAP: attachment body decode failed for '{}': {}",
                            name, e,
                        ));
                    }
                }
            }
        }
        if !part.subparts.is_empty() {
            collect_attachments_recursive(part, out);
        }
    }
}

fn part_is_attachment(part: &mailparse::ParsedMail) -> bool {
    // Treat any part with a filename indicator as an attachment, regardless of disposition.
    // Real-world emails (banks, automated systems) often send attachments with
    // `Content-Disposition: inline; filename=...` or no Content-Disposition at all,
    // relying solely on `Content-Type: ...; name=...`.
    if let Some(disp) = part.headers.get_first_value("Content-Disposition") {
        let disp_lower = disp.to_lowercase();
        if disp_lower.trim_start().starts_with("attachment") {
            return true;
        }
        if disp_lower.contains("filename=") {
            return true;
        }
    }
    if let Some(ct) = part.headers.get_first_value("Content-Type") {
        if ct.to_lowercase().contains("name=") {
            return true;
        }
    }
    false
}

fn extract_attachment_filename(part: &mailparse::ParsedMail) -> Option<String> {
    if let Some(disp) = part.headers.get_first_value("Content-Disposition") {
        let from_disp = disp
            .split(';')
            .find(|s| s.trim().to_lowercase().starts_with("filename="))
            .map(|s| {
                s.trim()
                    .splitn(2, '=')
                    .nth(1)
                    .unwrap_or("")
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_string()
            })
            .filter(|s| !s.is_empty());

        if from_disp.is_some() {
            return from_disp;
        }
    }

    part.headers
        .get_first_value("Content-Type")
        .and_then(|ct| {
            ct.split(';')
                .find(|s| s.trim().to_lowercase().starts_with("name="))
                .map(|s| {
                    s.trim()
                        .splitn(2, '=')
                        .nth(1)
                        .unwrap_or("")
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_string()
                })
        })
        .filter(|s| !s.is_empty())
}

fn load_imap_data_source_config(
    conn: &crate::eavto::Connection,
    data_source_iri: &str,
) -> Result<Option<DataSourceAccountConfig>, String> {
    let types = crate::owl::get_all_iri_properties(conn, data_source_iri, "rdf:type")
        .map_err(|error| error.to_string())?;
    if !types.iter().any(|iri| iri == "foundation:DataSource") {
        return Ok(None);
    }

    let transport = crate::owl::get_literal_property(
        conn,
        data_source_iri,
        "foundation:transportKind",
    )
    .map_err(|error| error.to_string())?;
    let provider = crate::owl::get_literal_property(
        conn,
        data_source_iri,
        "foundation:integratedLibraryProvider",
    )
    .map_err(|error| error.to_string())?;
    if transport.as_deref()
        != Some(crate::data_sync::integrated_library::TRANSPORT_INTEGRATED_LIBRARY)
        || provider.as_deref() != Some("imap")
    {
        return Ok(None);
    }

    let status = crate::owl::get_iri_property(conn, data_source_iri, "foundation:hasStatus")
        .map_err(|error| error.to_string())?;
    if status.as_deref() != Some(crate::core_ontology::data_sync::DATASOURCE_STATUS_ACTIVE) {
        return Ok(None);
    }
    let account_iri = crate::owl::get_literal_property(
        conn,
        data_source_iri,
        "foundation:sourceAccountIdentifier",
    )
    .map_err(|error| error.to_string())?;
    let Some(account_iri) = account_iri.filter(|iri| !iri.trim().is_empty()) else {
        return Ok(None);
    };
    let config_json = crate::owl::get_literal_property(
        conn,
        data_source_iri,
        "foundation:integratedLibraryConfig",
    )
    .map_err(|error| error.to_string())?;
    let Some(config_json) = config_json else { return Ok(None) };
    let settings: crate::data_sync::source::ImapDataSourceSettings =
        serde_json::from_str(&config_json)
            .map_err(|error| format!("IMAP DataSource config is invalid: {error}"))?;
    if settings.host.trim().is_empty() || settings.username.trim().is_empty() || settings.port == 0 {
        return Err(format!("IMAP DataSource {data_source_iri} has incomplete connection settings"));
    }
    let credential_iri = crate::owl::get_iri_property(
        conn,
        data_source_iri,
        "foundation:integratedLibraryCredential",
    )
    .map_err(|error| error.to_string())?
    .ok_or_else(|| format!("IMAP DataSource {data_source_iri} has no credential reference"))?;
    let password = crate::owl::get_literal_property(conn, &credential_iri, "foundation:credentialValue")
        .map_err(|error| error.to_string())?
        .filter(|password| !password.is_empty())
        .ok_or_else(|| format!("IMAP DataSource {data_source_iri} credential has no password"))?;
    let account = AccountConfig {
        iri: data_source_iri.to_string(),
        source_account_identifier: account_iri,
        host: settings.host,
        port: settings.port,
        use_tls: settings.use_tls,
        username: settings.username,
        password,
        sync_interval_minutes: settings.sync_interval_minutes,
        monitored_folders: settings.monitored_folders,
    };

    Ok(Some(DataSourceAccountConfig {
        data_source_iri: data_source_iri.to_string(),
        account,
    }))
}

fn load_imap_data_source_configs(
    conn: &crate::eavto::Connection,
) -> Result<Vec<DataSourceAccountConfig>, String> {
    let data_source_iris = crate::owl::find_entities_with_property(
        conn,
        "rdf:type",
        "foundation:DataSource",
    )
    .map_err(|error| error.to_string())?;
    let mut by_account = HashMap::<String, Vec<DataSourceAccountConfig>>::new();
    for data_source_iri in data_source_iris {
        if let Some(source) = load_imap_data_source_config(conn, &data_source_iri)? {
            by_account
                .entry(source.account.source_account_identifier.clone())
                .or_default()
                .push(source);
        }
    }

    let mut sources = Vec::new();
    for (account_iri, mut candidates) in by_account {
        if candidates.len() != 1 {
            let duplicate_iris = candidates
                .iter()
                .map(|source| source.data_source_iri.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            crate::imap::log_error(&format!(
                "Multiple active IMAP DataSources refer to one account; workers skipped for account {account_iri}: {duplicate_iris}"
            ));
            continue;
        }
        sources.push(candidates.remove(0));
    }
    sources.sort_by(|left, right| left.data_source_iri.cmp(&right.data_source_iri));
    Ok(sources)
}

async fn ensure_and_load_imap_data_sources(
    executor: &DbExecutor,
) -> Result<Vec<DataSourceAccountConfig>, String> {
    executor.read(load_imap_data_source_configs).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_without_message_id_uses_stable_imap_identity() {
        let raw = b"From: sender@example.com\r\nSubject: No message id\r\n\r\nBody";
        let first = parse_raw_email_with_fallback(raw, "imap-uid:account:INBOX:42:100").unwrap();
        let replay = parse_raw_email_with_fallback(raw, "imap-uid:account:INBOX:42:100").unwrap();
        let other_uid =
            parse_raw_email_with_fallback(raw, "imap-uid:account:INBOX:42:101").unwrap();

        assert_eq!(first.message_id, replay.message_id);
        assert_ne!(first.message_id, other_uid.message_id);
    }

    #[test]
    fn message_id_header_remains_the_external_email_identity() {
        let raw = b"Message-ID: <message-42@example.com>\r\nSubject: Has id\r\n\r\nBody";
        let parsed = parse_raw_email_with_fallback(raw, "imap-uid:account:INBOX:42:100").unwrap();

        assert_eq!(parsed.message_id, "message-42@example.com");
    }

    #[test]
    fn structured_email_preserves_normalized_reply_references() {
        let raw = b"Message-ID: <reply@example.com>\r\nReferences: <root@example.com>\r\n <middle@example.com>\r\nIn-Reply-To: <middle@example.com>\r\n\r\nBody";
        let parsed = parse_raw_email_with_fallback(raw, "fallback").unwrap();

        assert_eq!(parsed.references, ["root@example.com", "middle@example.com"]);
        assert_eq!(parsed.in_reply_to, ["middle@example.com"]);
        assert_eq!(parsed.conversation_key, "root@example.com");
        let staged = serde_json::to_value(&parsed).unwrap();
        assert_eq!(staged["references"][0], "root@example.com");
        assert_eq!(staged["in_reply_to"][0], "middle@example.com");

        let existing: ParsedEmail = serde_json::from_str(r#"{"message_id":"old","conversation_key":"old","from":"a@example.com","to":[],"subject":"","date":null,"body":"","body_html":null}"#).unwrap();
        assert!(existing.references.is_empty());
        assert!(existing.in_reply_to.is_empty());
    }

    #[test]
    fn root_and_reply_use_the_same_normalized_conversation_key() {
        let root = parse_raw_email_with_fallback(
            b"Message-ID: <root@example.com>\r\n\r\nRoot", "fallback-root",
        ).unwrap();
        let reply = parse_raw_email_with_fallback(
            b"Message-ID: <reply@example.com>\r\nReferences: <root@example.com>\r\nIn-Reply-To: <root@example.com>\r\n\r\nReply", "fallback-reply",
        ).unwrap();
        assert_eq!(root.conversation_key, "root@example.com");
        assert_eq!(reply.conversation_key, root.conversation_key);
    }

    #[test]
    fn reply_without_references_uses_first_normalized_in_reply_to_id() {
        let reply = parse_raw_email_with_fallback(
            b"Message-ID: <reply@example.com>\r\nIn-Reply-To: <root@example.com> <other@example.com>\r\n\r\nReply",
            "fallback",
        ).unwrap();
        assert_eq!(reply.in_reply_to, ["root@example.com", "other@example.com"]);
        assert_eq!(reply.conversation_key, "root@example.com");
    }

    const MULTIPART_WITH_CSV: &[u8] = b"From: alice@example.com\r\n\
To: bob@example.com\r\n\
Subject: Extrato\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"BOUNDARY42\"\r\n\
\r\n\
--BOUNDARY42\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Segue o extrato em anexo.\r\n\
--BOUNDARY42\r\n\
Content-Type: text/csv; name=\"extrato.csv\"\r\n\
Content-Disposition: attachment; filename=\"extrato.csv\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
RGF0ZSxBbW91bnQKMjAyNi0wNC0wOSwxMDAuMDAK\r\n\
--BOUNDARY42--\r\n";

    #[test]
    fn test_parse_raw_email_extracts_attachment_bytes() {
        // Regression for Bug_1777034520503: attachments were parsed by name only,
        // with no body content persisted — so downstream read_binary_file failed.
        let parsed = parse_raw_email(MULTIPART_WITH_CSV).expect("parse should succeed");
        assert_eq!(parsed.attachments.len(), 1, "must collect one attachment");
        let att = &parsed.attachments[0];
        assert_eq!(att.file_name, "extrato.csv");
        assert_eq!(att.mime_type, "text/csv");
        let decoded = String::from_utf8(att.content.clone()).unwrap();
        assert!(
            decoded.contains("Date,Amount"),
            "body bytes must be decoded; got: {}",
            decoded
        );
        assert!(
            decoded.contains("2026-04-09,100.00"),
            "body bytes must be decoded"
        );
    }

    #[test]
    fn test_parse_raw_email_inline_part_is_not_attachment() {
        let parsed = parse_raw_email(MULTIPART_WITH_CSV).expect("parse should succeed");
        assert!(
            parsed
                .attachments
                .iter()
                .all(|a| a.file_name == "extrato.csv"),
            "inline text/plain part must not be collected as attachment"
        );
    }

    // Regression for Bug_1777771421612: emails with multiple attachments using different
    // Content-Disposition styles (attachment, inline, none) had only the first one captured
    // because the parser required `Content-Disposition: attachment` strictly.
    const MULTIPART_MIXED_DISPOSITIONS: &[u8] = b"From: noreply@nubank.com.br\r\n\
To: bob@example.com\r\n\
Subject: Extrato da sua conta do Nubank\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"BOUND\"\r\n\
\r\n\
--BOUND\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Segue extrato em PDF, OFX e CSV.\r\n\
--BOUND\r\n\
Content-Type: application/pdf; name=\"extrato.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--BOUND\r\n\
Content-Type: application/x-ofx; name=\"extrato.ofx\"\r\n\
Content-Disposition: inline; filename=\"extrato.ofx\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
T0ZYSEVBREVSCg==\r\n\
--BOUND\r\n\
Content-Type: text/csv; name=\"extrato.csv\"\r\n\
Content-Disposition: attachment; filename=\"extrato.csv\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
RGF0ZSxBbW91bnQK\r\n\
--BOUND--\r\n";

    #[test]
    fn test_parse_raw_email_collects_all_attachments_regardless_of_disposition() {
        let parsed = parse_raw_email(MULTIPART_MIXED_DISPOSITIONS).expect("parse should succeed");
        let names: Vec<&str> = parsed
            .attachments
            .iter()
            .map(|a| a.file_name.as_str())
            .collect();

        assert_eq!(
            parsed.attachments.len(),
            3,
            "must collect all 3 attachments (got {:?})",
            names
        );
        assert!(
            names.contains(&"extrato.pdf"),
            "PDF (no Content-Disposition, only Content-Type name=) must be collected"
        );
        assert!(
            names.contains(&"extrato.ofx"),
            "OFX (Content-Disposition: inline) must be collected"
        );
        assert!(
            names.contains(&"extrato.csv"),
            "CSV (Content-Disposition: attachment) must still be collected"
        );
    }

    #[test]
    fn test_parse_raw_email_text_plain_body_not_treated_as_attachment_with_mixed_dispositions() {
        let parsed = parse_raw_email(MULTIPART_MIXED_DISPOSITIONS).expect("parse should succeed");
        assert!(
            parsed
                .attachments
                .iter()
                .all(|a| a.mime_type != "text/plain"),
            "text/plain body part must not be collected as attachment"
        );
    }

    #[test]
    fn test_parse_raw_email_plain_only_has_no_html_body() {
        let parsed = parse_raw_email(MULTIPART_WITH_CSV).expect("parse should succeed");
        assert!(
            parsed.body.contains("Segue o extrato"),
            "plain body must be extracted"
        );
        assert!(
            parsed.body_html.is_none(),
            "no text/html part means body_html must stay None"
        );
    }

    // multipart/mixed wrapping a multipart/alternative (plain+html) plus an attachment.
    // The html alternative is nested two levels deep — the old flat scan of top-level
    // subparts missed it, which is why extract_bodies recurses.
    const NESTED_ALTERNATIVE_WITH_ATTACHMENT: &[u8] = b"From: news@example.com\r\n\
To: bob@example.com\r\n\
Subject: Newsletter\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"MIX\"\r\n\
\r\n\
--MIX\r\n\
Content-Type: multipart/alternative; boundary=\"ALT\"\r\n\
\r\n\
--ALT\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Visite [ https://example.com ]\r\n\
--ALT\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<html><body><a href=\"https://example.com\">Visite</a></body></html>\r\n\
--ALT--\r\n\
--MIX\r\n\
Content-Type: application/pdf; name=\"doc.pdf\"\r\n\
Content-Disposition: attachment; filename=\"doc.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--MIX--\r\n";

    #[test]
    fn test_parse_raw_email_extracts_html_from_nested_alternative() {
        let parsed =
            parse_raw_email(NESTED_ALTERNATIVE_WITH_ATTACHMENT).expect("parse should succeed");
        assert!(
            parsed.body.contains("Visite"),
            "plain body must be extracted from nested alternative; got: {:?}",
            parsed.body
        );
        let html = parsed
            .body_html
            .expect("html body must be extracted from nested alternative");
        assert!(
            html.contains("<a href=\"https://example.com\">"),
            "body_html must be the text/html part; got: {}",
            html
        );
        assert_eq!(
            parsed.attachments.len(),
            1,
            "the pdf attachment must still be collected"
        );
        assert_eq!(parsed.attachments[0].file_name, "doc.pdf");
    }

    const HTML_ONLY_EMAIL: &[u8] = b"From: sender@example.test\r\n\
To: recipient@example.test\r\n\
Subject: HTML only\r\n\
MIME-Version: 1.0\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<html><head><title>Hidden title</title></head><body><h1>Hello</h1><p>Readable <b>message</b>.</p><script>private tracking()</script></body></html>";

    #[test]
    fn test_html_only_email_has_readable_content_and_raw_keeps_html() {
        let parsed = parse_raw_email(HTML_ONLY_EMAIL).expect("parse should succeed");
        assert!(parsed.body.contains("Hello"), "body: {}", parsed.body);
        assert!(parsed.body.contains("Readable message."), "body: {}", parsed.body);
        assert!(!parsed.body.contains("tracking"), "active content must not enter Message.content");
        let html = parsed.body_html.as_deref().expect("raw payload keeps original HTML");
        assert!(html.contains("<script>private tracking()</script>"));

        let raw_payload = serde_json::to_string(&parsed).expect("serialize structured RawDataRecord payload");
        let reparsed: ParsedEmail = serde_json::from_str(&raw_payload).expect("reload structured payload");
        assert_eq!(reparsed.body, parsed.body);
        assert_eq!(reparsed.body_html.as_deref(), Some(html));
    }
}

#[cfg(test)]
mod worker_replacement_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn real_worker_prioritizes_live_between_bounded_history_pages() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_server = stop.clone();
        let high = Arc::new(AtomicU32::new(100_000));
        let server_high = high.clone();
        let (search_started, search_notice) = oneshot::channel();
        let server = std::thread::spawn(move || {
            let mut sessions: Vec<Vec<String>> = Vec::new();
            let mut counts = Vec::new();
            let mut started = Some(search_started);
            while !stop_server.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(value) => value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut input = BufReader::new(stream.try_clone().unwrap());
                let mut commands = Vec::new();
                write!(stream, "* OK fixture ready\r\n").unwrap();
                loop {
                    let mut line = String::new();
                    if input.read_line(&mut line).unwrap_or(0) == 0 { break; }
                    let (tag, cmd) = line.trim_end().split_once(' ').unwrap();
                    if !cmd.starts_with("LOGIN ") { commands.push(cmd.to_string()); }
                    let mut response = String::new();
                    if cmd.starts_with("LOGIN ") {
                    } else if cmd == "CAPABILITY" {
                        response.push_str("* CAPABILITY IMAP4rev1\r\n");
                    } else if cmd.starts_with("EXAMINE ") {
                        let h = server_high.load(Ordering::SeqCst);
                        response = format!("* {h} EXISTS\r\n* OK [UIDVALIDITY 9] epoch\r\n* OK [UIDNEXT {}] next\r\n", h + 1);
                    } else if let Some(range) = cmd.strip_prefix("UID SEARCH UID ") {
                        let (lo, hi) = range.split_whitespace().next().unwrap().split_once(':').unwrap();
                        let (lo, hi): (u32, u32) = (lo.parse().unwrap(), hi.parse().unwrap());
                        if hi > lo && started.is_some() {
                            server_high.store(100_001, Ordering::SeqCst);
                            let _ = started.take().unwrap().send(());
                            std::thread::sleep(Duration::from_millis(1200));
                        }
                        let h = server_high.load(Ordering::SeqCst);
                        let ids: Vec<_> = (lo..=hi.min(h)).collect();
                        counts.push(ids.len());
                        response = format!("* SEARCH {}\r\n", ids.iter().map(u32::to_string).collect::<Vec<_>>().join(" "));
                    } else if let Some(fetch) = cmd.strip_prefix("UID FETCH ") {
                        let (uids, attrs) = fetch.split_once(' ').unwrap();
                        assert_eq!(attrs, "(UID BODY.PEEK[])");
                        for uid in uids.split(',').map(|value| value.parse::<u32>().unwrap()) {
                            let body = format!("Message-ID: <worker{uid}@example.test>\r\nFrom: sender@example.test\r\nTo: synthetic-user\r\nSubject: fixture\r\n\r\n{uid}");
                            let flag = if uid % 2 == 0 { "\\Seen" } else { "" };
                            response.push_str(&format!("* {uid} FETCH (UID {uid} FLAGS ({flag}) BODY[] {{{}}}\r\n{body})\r\n", body.len()));
                        }
                    } else if cmd == "LOGOUT" {
                        response.push_str("* BYE done\r\n");
                    } else {
                        panic!("unexpected worker IMAP command: {cmd}");
                    }
                    write!(stream, "{response}{tag} OK done\r\n").unwrap();
                    if cmd == "LOGOUT" { break; }
                }
                sessions.push(commands);
            }
            (sessions, counts)
        });

        let (_dir, _path, executor) = super::data_sync_ack_context_tests::temp_executor().await;
        let account_key = "synthetic-worker-priority";
        super::data_sync_ack_context_tests::configure_fixture_account(&executor, account_key, port).await;
        let source_iri = crate::data_sync::source::integrated_library_data_source_iri("imap", account_key);
        let source_for_read = source_iri.clone();
        let source = executor.read(move |conn| load_imap_data_source_config(conn, &source_for_read)).await.unwrap().unwrap();
        let (cancel_tx, cancel) = watch::channel(false);
        let (sender, receiver) = mpsc::channel(8);
        let worker = tokio::spawn(run_data_source_loop(executor.clone(), None, source, cancel, receiver));
        let started_at = std::time::Instant::now();
        let first = tokio::spawn(submit_history_request(sender.clone(), "INBOX".into(), 50, "worker-1".into(), false));
        tokio::time::timeout(Duration::from_secs(30), search_notice).await.unwrap().unwrap();
        let second = tokio::spawn(submit_history_request(sender.clone(), "INBOX".into(), 50, "worker-2".into(), false));
        assert_eq!(tokio::time::timeout(Duration::from_secs(45), first).await.unwrap().unwrap(), Ok(50));
        assert_eq!(tokio::time::timeout(Duration::from_secs(45), second).await.unwrap().unwrap(), Ok(50));
        let elapsed = started_at.elapsed();
        let _ = cancel_tx.send(true);
        tokio::time::timeout(Duration::from_secs(30), worker).await.unwrap().unwrap();
        stop.store(true, Ordering::SeqCst);
        let (sessions, counts) = server.join().unwrap();
        assert!(counts.iter().all(|count| *count <= 512), "search counts: {counts:?}");
        assert!(sessions.iter().flatten().all(|cmd| !cmd.contains("UNSEEN") && !cmd.contains("STORE")));
        let history_sessions: Vec<_> = sessions.iter().enumerate().filter(|(_, commands)| commands.iter().any(|cmd| {
            cmd.strip_prefix("UID SEARCH UID ").and_then(|range| range.split_once(':')).is_some_and(|(lo, hi)| lo != hi)
        })).map(|(index, _)| index).collect();
        assert_eq!(history_sessions.len(), 2, "sessions: {sessions:?}");
        assert!(history_sessions[0] >= 1 && history_sessions[1] > history_sessions[0] + 1, "live must run before and between pages: {sessions:?}");
        let live_partition = format!("imap:{}", hex::encode(sha2::Sha256::digest(format!("{account_key}\0INBOX"))));
        let live_cursor = crate::data_sync::checkpoint::load_checkpoint(&executor, &source_iri, &live_partition)
            .await.unwrap().unwrap();
        let live_cursor: serde_json::Value = serde_json::from_str(&live_cursor).unwrap();
        assert_eq!(live_cursor["last_uid"], 100_001);
        let source_for_count = source_iri.clone();
        let (raw, errors) = executor.read(move |conn| crate::core_ontology::data_sync::list_eligible_raw_iris(
            conn, &source_for_count, 1000, chrono::Utc::now(), &std::collections::HashSet::new(),
        )).await.unwrap();
        assert!(errors.is_empty());
        assert_eq!(raw.len(), 101, "100 historical occurrences and one live occurrence");
        let live_key = format!("imap:{account_key}:INBOX:9:100001");
        let live_count = executor.read(move |conn| {
            let mut count = 0;
            for iri in raw {
                if crate::owl::get_literal_property(conn, &iri, "foundation:externalId").map_err(|e| e.to_string())?.as_deref() == Some(live_key.as_str()) { count += 1; }
            }
            Ok(count)
        }).await.unwrap();
        assert_eq!(live_count, 1);
        println!("worker search response counts={counts:?}; injected delay=1200ms; two page and live elapsed={}ms", elapsed.as_millis());
    }

    #[tokio::test]
    async fn replacement_waits_for_old_idle_and_keeps_other_sources_independent() {
        let workers = AccountWorkers::default();
        let (old, gate) = workers.replace("test-account");
        let old_connection = gate.lock().await;
        let (new, replacement_gate) = workers.replace("test-account");
        let (other_source, other_source_gate) = workers.replace("other-account");
        assert!(*old.borrow());
        assert!(!*new.borrow());
        assert!(!*other_source.borrow());
        assert!(Arc::ptr_eq(&gate, &replacement_gate));
        assert!(!Arc::ptr_eq(&gate, &other_source_gate));
        assert!(replacement_gate.try_lock().is_err());
        assert!(other_source_gate.try_lock().is_ok());
        drop(old_connection);
        assert!(replacement_gate.try_lock().is_ok());
    }
}

#[cfg(test)]
mod simulated_idle_tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[tokio::test]
    async fn old_idle_session_closes_before_replacement_selects_new_folders() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (idle_tx, idle_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut selected = Vec::new();
            for _ in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut output = stream.try_clone().unwrap();
                let mut input = BufReader::new(stream);
                output.write_all(b"* OK synthetic IMAP ready\r\n").unwrap();
                let mut idle_tag = String::new();
                loop {
                    let mut line = String::new();
                    assert!(input.read_line(&mut line).unwrap() > 0);
                    let mut words = line.split_whitespace();
                    let tag = words.next().unwrap();
                    let command = words.next().unwrap_or("");
                    match command {
                        "LOGIN" => write!(output, "{tag} OK login\r\n").unwrap(),
                        "CAPABILITY" => write!(output, "* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n").unwrap(),
                        "EXAMINE" => {
                            selected.push(words.next().unwrap().to_string());
                            write!(
                                output,
                                "* 0 EXISTS\r\n* OK [UIDVALIDITY 1] valid\r\n{tag} OK select\r\n"
                            )
                            .unwrap();
                        }
                        "IDLE" => {
                            idle_tag = tag.to_string();
                            output.write_all(b"+ idling\r\n").unwrap();
                            idle_tx.send(output.try_clone().unwrap()).unwrap();
                        }
                        "DONE" => unreachable!(),
                        _ if command == "LOGOUT" => {
                            write!(output, "* BYE logout\r\n{tag} OK logout\r\n").unwrap();
                            break;
                        }
                        _ => panic!("unexpected command {command} {idle_tag}"),
                    }
                    if tag == "DONE" {
                        unreachable!()
                    }
                    // DONE is untagged and is handled by the next read below.
                    if command == "IDLE" {
                        let mut done = String::new();
                        input.read_line(&mut done).unwrap();
                        assert_eq!(done.trim(), "DONE");
                        write!(output, "{idle_tag} OK idle ended\r\n").unwrap();
                    }
                }
            }
            selected
        });
        let workers = AccountWorkers::default();
        let (old_cancel, gate) = workers.replace("test");
        let account = AccountConfig {
            iri: "test".into(),
            source_account_identifier: "test".into(),
            host: "127.0.0.1".into(),
            port,
            use_tls: false,
            username: "test".into(),
            password: "test".into(),
            sync_interval_minutes: 1,
            monitored_folders: vec!["Old".into()],
        };
        let old_account = account.clone();
        let old_gate = gate.clone();
        let old = tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Handle::current();
            let _guard = runtime.block_on(old_gate.lock());
            idle_connect(&old_account, &old_cancel, std::time::Instant::now() + Duration::from_secs(10)).unwrap();
        });
        let mut wake_old = idle_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let (new_cancel, new_gate) = workers.replace("test");
        assert!(new_gate.try_lock().is_err());
        wake_old.write_all(b"* 1 EXISTS\r\n").unwrap();
        old.await.unwrap();
        let mut new_account = account;
        new_account.monitored_folders = vec!["New".into()];
        let new = tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Handle::current();
            let _guard = runtime.block_on(new_gate.lock());
            assert!(!*new_cancel.borrow());
            idle_connect(&new_account, &new_cancel, std::time::Instant::now() + Duration::from_secs(10)).unwrap();
        });
        let mut wake_new = idle_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        wake_new.write_all(b"* 1 EXISTS\r\n").unwrap();
        new.await.unwrap();
        assert_eq!(server.join().unwrap(), vec!["\"Old\"", "\"New\""]);
    }
}
