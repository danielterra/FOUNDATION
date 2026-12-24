use mailparse::MailHeaderMap;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{watch, Mutex as AsyncMutex};
use sha2::Digest;

use crate::imap::extractor::{ParsedAttachment, ParsedEmail};
use crate::owl::{DbExecutor, Individual, Object};

struct FetchedEmail {
    folder: String,
    uid: u32,
    uid_validity: u32,
    parsed: ParsedEmail,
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

fn validate_ack_uid_validity(expected: u32, current: Option<u32>) -> Result<(), String> {
    if expected == 0 || current != Some(expected) {
        return Err("IMAP UIDVALIDITY changed before acknowledgement".into());
    }
    Ok(())
}

fn acknowledge_with_current_uidvalidity<T>(
    expected: u32,
    current: Option<u32>,
    acknowledge: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    validate_ack_uid_validity(expected, current)?;
    acknowledge()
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
        return Err("IMAP item has no durable domain result; Seen was not confirmed".into());
    }
    Ok(true)
}

#[cfg(test)]
mod data_sync_ack_context_tests {
    use super::*;
    use std::io::BufRead;

    async fn temp_executor() -> (tempfile::TempDir, std::path::PathBuf, DbExecutor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("imap-ack-integration.db");
        let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        (dir, path.clone(), DbExecutor::new(conn, path))
    }

    async fn configure_fixture_account(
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

    fn fake_imap_server(uid_validity: u32, reject_store: bool) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"* OK synthetic IMAP ready\r\n").unwrap();
            let reader_stream = stream.try_clone().unwrap();
            let mut reader = std::io::BufReader::new(reader_stream);
            let mut commands = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 { break; }
                let command_line = line.trim().to_string();
                commands.push(command_line.clone());
                let mut parts = command_line.split_whitespace();
                let tag = parts.next().unwrap_or_default();
                let command = parts.next().unwrap_or_default().to_ascii_uppercase();
                match command.as_str() {
                    "CAPABILITY" => write!(stream, "* CAPABILITY IMAP4rev1 UIDPLUS\r\n{tag} OK capability\r\n").unwrap(),
                    "LOGIN" => write!(stream, "{tag} OK login\r\n").unwrap(),
                    "SELECT" => write!(stream, "* 1 EXISTS\r\n* OK [UIDVALIDITY {uid_validity}] uid-validity\r\n{tag} OK [READ-WRITE] selected\r\n").unwrap(),
                    "UID" if reject_store => write!(stream, "{tag} NO STORE rejected\r\n").unwrap(),
                    "UID" => write!(stream, "{tag} OK STORE completed\r\n").unwrap(),
                    "LOGOUT" => {
                        write!(stream, "* BYE logout\r\n{tag} OK logout\r\n").unwrap();
                        break;
                    }
                    _ => write!(stream, "{tag} BAD unsupported\r\n").unwrap(),
                }
            }
            commands
        });
        (port, server)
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
    fn uidvalidity_must_match_before_ack() {
        assert!(validate_ack_uid_validity(42, Some(42)).is_ok());
        assert!(validate_ack_uid_validity(42, Some(43)).is_err());
        assert!(validate_ack_uid_validity(42, None).is_err());
        let mut acknowledged = false;
        let result = acknowledge_with_current_uidvalidity(42, Some(43), || {
            acknowledged = true;
            Ok(())
        });
        assert!(result.is_err());
        assert!(!acknowledged, "a stale UIDVALIDITY must block source ACK");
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
    fn seen_confirmation_requires_one_durable_email_result() {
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
    async fn local_imap_ack_marks_exact_uid_only_when_uidvalidity_matches() {
        let (failed_port, failed_server) = fake_imap_server(42, true);
        let failed_account = AccountConfig {
            iri: "synthetic-imap-account-synthetic".into(),
            source_account_identifier: "synthetic-imap-account-synthetic".into(),
            host: "127.0.0.1".into(),
            port: failed_port,
            use_tls: false,
            username: "synthetic-user".into(),
            password: "synthetic-password".into(),
            sync_interval_minutes: 1,
            monitored_folders: vec!["INBOX".into()],
        };
        let failed_ack = DataSyncImapAckContext {
            account_iri: failed_account.source_account_identifier.clone(),
            folder: "INBOX".into(),
            uid: 77,
            uid_validity: 42,
        };
        let failed_result = tokio::task::spawn_blocking(move || mark_seen_checked_blocking(&failed_account, &failed_ack))
            .await.unwrap();
        assert!(failed_result.unwrap_err().contains("mark Seen"));
        let failed_commands = failed_server.join().unwrap();
        assert!(failed_commands.iter().any(|command| command.contains("UID STORE 77 +FLAGS")), "{failed_commands:?}");

        // A later retry uses the same captured folder, UID, and UIDVALIDITY.
        let (port, server) = fake_imap_server(42, false);
        let account = AccountConfig {
            iri: "synthetic-imap-account-synthetic".into(),
            source_account_identifier: "synthetic-imap-account-synthetic".into(),
            host: "127.0.0.1".into(),
            port,
            use_tls: false,
            username: "synthetic-user".into(),
            password: "synthetic-password".into(),
            sync_interval_minutes: 1,
            monitored_folders: vec!["INBOX".into()],
        };
        let ack = DataSyncImapAckContext {
            account_iri: account.source_account_identifier.clone(),
            folder: "INBOX".into(),
            uid: 77,
            uid_validity: 42,
        };
        tokio::task::spawn_blocking(move || mark_seen_checked_blocking(&account, &ack))
            .await.unwrap().unwrap();
        let commands = server.join().unwrap();
        assert!(commands.iter().any(|command| command.contains("UID STORE 77 +FLAGS")), "{commands:?}");

        let (stale_port, stale_server) = fake_imap_server(43, false);
        let stale_account = AccountConfig {
            iri: "synthetic-imap-account-synthetic".into(),
            source_account_identifier: "synthetic-imap-account-synthetic".into(),
            host: "127.0.0.1".into(),
            port: stale_port,
            use_tls: false,
            username: "synthetic-user".into(),
            password: "synthetic-password".into(),
            sync_interval_minutes: 1,
            monitored_folders: vec!["INBOX".into()],
        };
        let stale_ack = DataSyncImapAckContext {
            account_iri: stale_account.source_account_identifier.clone(),
            folder: "INBOX".into(),
            uid: 77,
            uid_validity: 42,
        };
        let stale_result = tokio::task::spawn_blocking(move || mark_seen_checked_blocking(&stale_account, &stale_ack))
            .await.unwrap();
        assert!(stale_result.unwrap_err().contains("UIDVALIDITY changed"));
        let stale_commands = stale_server.join().unwrap();
        assert!(!stale_commands.iter().any(|command| command.contains("UID STORE")), "stale context must not mark Seen: {stale_commands:?}");
    }

    #[tokio::test]
    async fn integrated_ack_retry_keeps_committed_result_and_completes_same_raw() {
        let (_dir, db_path, mut executor) = temp_executor().await;
        let account_iri = "synthetic-imap-account-ack-retry-fixture";
        let data_source_iri = crate::data_sync::integrated_library::ensure_data_source(
            &executor,
            "imap",
            account_iri,
        ).await.unwrap();

        let (failed_port, failed_server) = fake_imap_server(42, true);
        configure_fixture_account(&executor, account_iri, failed_port).await;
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
                external_id: Some("ack-retry-message".into()),
                revision: None,
                source_ref: serde_json::to_string(&ack).unwrap(),
            },
        ).await.unwrap();
        let result_iri = "foundation:Message_ack_retry_fixture";
        let raw_for_write = raw_iri.clone();
        executor.write(move |conn| {
            Individual::new(result_iri)
                .assert_without_icon(conn, "foundation:Message", "Synthetic committed message", "test")
                .map_err(|error| error.to_string())?;
            Individual::new(&raw_for_write)
                .add_property(conn, "foundation:transformedInto", vec![Object::Iri(result_iri.into())], "test")
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        }).await.unwrap();

        let failed = crate::data_sync::integrated_library::acknowledge_item(&executor, &raw_iri).await;
        assert!(failed.unwrap_err().contains("mark Seen"));
        let (status_after_failure, error_after_failure, links_after_failure) = {
            let raw_for_read = raw_iri.clone();
            executor.read(move |conn| {
                let detail = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_for_read)?;
                let links = crate::owl::get_all_iri_properties(conn, &raw_for_read, "foundation:transformedInto")
                    .map_err(|error| error.to_string())?;
                Ok((detail.transform_status, detail.transform_error, links))
            }).await.unwrap()
        };
        assert_eq!(status_after_failure.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert_eq!(error_after_failure.as_deref(), Some("source_acknowledgement_failed"));
        assert_eq!(links_after_failure, vec![result_iri.to_string()]);
        let failed_commands = failed_server.join().unwrap();
        assert!(failed_commands.iter().any(|command| command.contains("UID STORE 77 +FLAGS")), "{failed_commands:?}");

        // Simulate an app restart after the result is durable and before source acknowledgement succeeds.
        drop(executor);
        let reopened = crate::owl::Connection::open(&db_path).unwrap();
        executor = DbExecutor::new(reopened, db_path.clone());
        let reopened_state = {
            let raw_for_read = raw_iri.clone();
            executor.read(move |conn| {
                let detail = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_for_read)?;
                let links = crate::owl::get_all_iri_properties(conn, &raw_for_read, "foundation:transformedInto")
                    .map_err(|error| error.to_string())?;
                Ok((detail.transform_status, detail.transform_error, links))
            }).await.unwrap()
        };
        assert_eq!(reopened_state.0.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert_eq!(reopened_state.1.as_deref(), Some("source_acknowledgement_failed"));
        assert_eq!(reopened_state.2, vec![result_iri.to_string()]);

        let (retry_port, retry_server) = fake_imap_server(42, false);
        configure_fixture_account(&executor, account_iri, retry_port).await;
        crate::data_sync::integrated_library::acknowledge_item(&executor, &raw_iri)
            .await
            .unwrap();
        let retry_commands = retry_server.join().unwrap();
        assert!(retry_commands.iter().any(|command| command.contains("UID STORE 77 +FLAGS")), "{retry_commands:?}");

        let (final_status, final_error, final_links) = {
            let raw_for_read = raw_iri.clone();
            executor.read(move |conn| {
                let detail = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_for_read)?;
                let links = crate::owl::get_all_iri_properties(conn, &raw_for_read, "foundation:transformedInto")
                    .map_err(|error| error.to_string())?;
                Ok((detail.transform_status, detail.transform_error, links))
            }).await.unwrap()
        };
        assert_eq!(final_status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
        assert!(final_error.is_none());
        assert_eq!(final_links, vec![result_iri.to_string()], "retry must keep the original result link and create no duplicate");

        let (stale_port, stale_server) = fake_imap_server(43, false);
        configure_fixture_account(&executor, account_iri, stale_port).await;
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
                external_id: Some("stale-uidvalidity-message".into()),
                revision: None,
                source_ref: serde_json::to_string(&stale_ack).unwrap(),
            },
        ).await.unwrap();
        let stale_result_iri = "foundation:Message_stale_uidvalidity_fixture";
        let stale_raw_for_write = stale_raw.clone();
        executor.write(move |conn| {
            Individual::new(stale_result_iri)
                .assert_without_icon(conn, "foundation:Message", "Synthetic stale message", "test")
                .map_err(|error| error.to_string())?;
            Individual::new(&stale_raw_for_write)
                .add_property(conn, "foundation:transformedInto", vec![Object::Iri(stale_result_iri.into())], "test")
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        }).await.unwrap();
        let stale_error = crate::data_sync::integrated_library::acknowledge_item(&executor, &stale_raw)
            .await.unwrap_err();
        assert!(stale_error.contains("UIDVALIDITY changed"), "{stale_error}");
        let stale_commands = stale_server.join().unwrap();
        assert!(!stale_commands.iter().any(|command| command.contains("UID STORE")), "{stale_commands:?}");
        let stale_raw_for_read = stale_raw.clone();
        let stale_detail = executor.read(move |conn| {
            let detail = crate::core_ontology::data_sync::inspect_raw_record(conn, &stale_raw_for_read)?;
            let links = crate::owl::get_all_iri_properties(conn, &stale_raw_for_read, "foundation:transformedInto")
                .map_err(|error| error.to_string())?;
            Ok((detail.transform_status, detail.transform_error, links))
        }).await.unwrap();
        assert_eq!(stale_detail.0.as_deref(), Some(crate::core_ontology::data_sync::STATUS_PENDING));
        assert_eq!(stale_detail.1.as_deref(), Some("source_acknowledgement_failed"));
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

const DEFAULT_IMAP_PORT: u16 = 993;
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
const IDLE_TCP_READ_TIMEOUT_SECS: u64 = 29 * 60 + 30;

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
    tauri::async_runtime::spawn(async move {
        // Wait for any in-flight sync/IDLE to finish before starting the replacement.
        let _guard = gate.lock().await;
        if !*cancel.borrow() {
            run_data_source_loop(executor, app, source, cancel).await;
        }
    });
}

// @story foundation:UserStory_1776972972770
// @ac foundation:AcceptanceCriterion_1780781150128
// @ac foundation:AcceptanceCriterion_1780781150164
// @ac foundation:AcceptanceCriterion_1780781150205
// @ac foundation:AcceptanceCriterion_1780781150286
async fn run_data_source_loop(
    executor: DbExecutor,
    app: AppHandle,
    source: DataSourceAccountConfig,
    mut cancel: watch::Receiver<bool>,
) {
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
        let _ = app.emit(
            "data-source-sync-started",
            serde_json::json!({
                "dataSourceIri": source.data_source_iri,
                "sourceLabel": account.username,
            }),
        );
        let account_clone = account.clone();
        let result =
            tokio::task::spawn_blocking(move || sync_account_blocking(&account_clone)).await;
        // A superseded fetch must not persist results from the previous folder selection.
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
            Ok(Ok(emails)) => {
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
                let mut stored_count: i64 = 0;
                let mut failed_count: usize = 0;
                let data_source_iri = source.data_source_iri.clone();
                for fetched in emails {
                    let FetchedEmail { folder, uid, uid_validity, parsed } = fetched;
                    let payload = match serde_json::to_string(&parsed) {
                        Ok(value) => value,
                        Err(error) => {
                            crate::imap::log_error(&format!("IMAP event serialization failed: {error}"));
                            failed_count += 1;
                            continue;
                        }
                    };
                    let ack_context = DataSyncImapAckContext {
                        account_iri: account.source_account_identifier.clone(),
                        folder: folder.clone(),
                        uid,
                        uid_validity,
                    };
                    let source_ref = match serde_json::to_string(&ack_context) {
                        Ok(value) => value,
                        Err(error) => {
                            crate::imap::log_error(&format!("IMAP ACK context serialization failed: {error}"));
                            failed_count += 1;
                            continue;
                        }
                    };
                    let external_id = format!("imap:{}:{}:{}:{}", account.source_account_identifier, folder, uid_validity, uid);
                    let staged = crate::data_sync::staging::stage_structured_event(
                        &executor,
                        crate::data_sync::staging::StructuredEventInput {
                            data_source_iri: &data_source_iri,
                            structured_payload: payload,
                            external_id: Some(external_id),
                            revision: None,
                            source_ref,
                        },
                    ).await;
                    match staged {
                        Ok(_) => {
                            stored_count += 1;
                            let _ = crate::ai::functions::data_sync::trigger_transform_after_event(&app, &data_source_iri).await;
                        }
                        Err(error) => {
                            failed_count += 1;
                            crate::imap::log_error(&format!("IMAP Data Sync staging failed for UID {uid}: {error}"));
                        }
                    }
                }

                let _ = app.emit(
                    "data-source-sync-finished",
                    serde_json::json!({
                        "dataSourceIri": data_source_iri,
                        "sourceLabel": account.username,
                        "storedCount": stored_count,
                    }),
                );

                if let Some(run_iri) = run_iri {
                    let _ = finish_data_source_sync_run(
                        &executor,
                        run_iri,
                        stored_count.max(0) as usize,
                        failed_count,
                        None,
                    )
                    .await;
                }
                if stored_count > 0 {
                    let _ = crate::ai::functions::data_sync::trigger_transform_after_extract(&app, &data_source_iri).await;
                }

                // After delivering emails, wait for server push notification before fetching again.
                let account_for_idle = account.clone();
                let cancel_for_idle = cancel.clone();
                tokio::task::spawn_blocking(move || {
                    idle_wait_blocking(&account_for_idle, &cancel_for_idle)
                })
                .await
                .ok();
            }
            err => {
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
                    let _ = app.emit(
                        "data-source-sync-finished",
                        serde_json::json!({
                            "dataSourceIri": source.data_source_iri,
                            "sourceLabel": account.username,
                            "error": msg,
                        }),
                    );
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
                    let wait = (account.sync_interval_minutes.max(1) * 60) as u64;
                    tokio::select! { _ = tokio::time::sleep(Duration::from_secs(wait)) => {}, _ = cancel.changed() => return }
                } else {
                    let wait = BACKOFFS[(failure_count.saturating_sub(1)).min(2)];
                    tokio::select! { _ = tokio::time::sleep(Duration::from_secs(wait)) => {}, _ = cancel.changed() => return }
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

fn sync_account_blocking(account: &AccountConfig) -> Result<Vec<FetchedEmail>, String> {
    if account.use_tls {
        fetch_tls(account)
    } else {
        fetch_plain(account)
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
    let (source_iri, source_ref, source_account, namespace, raw_status, transformed_results) = executor
        .read(move |conn| {
            let types = crate::owl::query_by_entity_predicate(conn, &raw_iri, "rdf:type")
                .map_err(|error| error.to_string())?;
            if !types.triples.iter().any(|triple| {
                triple.object.as_iri() == Some("foundation:RawDataRecord")
            }) {
                return Err("IMAP acknowledgement input is not a RawDataRecord".into());
            }
            let raw_status = crate::owl::get_iri_property(
                conn,
                &raw_iri,
                "foundation:hasStatus",
            )
            .map_err(|error| error.to_string())?;
            let transformed = crate::owl::query_by_entity_predicate(
                conn,
                &raw_iri,
                "foundation:transformedInto",
            )
            .map_err(|error| error.to_string())?;
            let transformed_iris = transformed
                .triples
                .iter()
                .filter_map(|triple| triple.object.as_iri())
                .map(str::to_string)
                .collect::<Vec<_>>();
            let source_iri = crate::owl::get_iri_property(
                conn,
                &raw_iri,
                "foundation:belongsToDataSource",
            )
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "IMAP RawDataRecord has no DataSource".to_string())?;
            let namespace = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:syncNamespace",
            )
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
            let source_account = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:sourceAccountIdentifier",
            )
            .map_err(|error| error.to_string())?;
            let source_ref = crate::owl::get_literal_property(
                conn,
                &raw_iri,
                "foundation:rawSourceRef",
            )
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "RawDataRecord has no IMAP acknowledgement context".to_string())?;
            Ok((source_iri, source_ref, source_account, namespace, raw_status, transformed_iris))
        })
        .await?;
    let needs_ack = validate_raw_ready_for_ack(
        raw_status.as_deref(),
        transformed_results.len(),
    )?;
    if !needs_ack {
        return Ok(());
    }
    let ack = parse_imap_ack_context(&source_ref)?;
    validate_imap_source_context(&namespace, source_account.as_deref(), &ack.account_iri)?;
    let source_for_load = source_iri.clone();
    let account = executor
        .read(move |conn| load_imap_data_source_config(conn, &source_for_load))
        .await?
        .ok_or_else(|| "IMAP DataSource configuration is unavailable".to_string())?
        .account;
    tokio::task::spawn_blocking(move || mark_seen_checked_blocking(&account, &ack))
        .await
        .map_err(|error| format!("IMAP acknowledgement task failed: {error}"))??;

    let raw_for_write = raw_record_iri.to_string();
    let source_for_write = source_iri;
    executor
        .write(move |conn| {
            crate::ai::functions::data_sync::complete_raw_after_source_ack(
                conn,
                &source_for_write,
                &raw_for_write,
            )?;
            Ok(String::new())
        })
        .await
        .map(|_| ())
}

fn mark_seen_checked_blocking(
    account: &AccountConfig,
    ack: &DataSyncImapAckContext,
) -> Result<(), String> {
    if account.source_account_identifier != ack.account_iri {
        return Err("IMAP acknowledgement account mismatch".into());
    }
    let tcp = tcp_connect(&account.host, account.port)?;
    tcp.set_read_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    tcp.set_write_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    if account.use_tls {
        let tls = native_tls::TlsConnector::new().map_err(|error| error.to_string())?;
        let stream = tls
            .connect(&account.host, tcp)
            .map_err(|error| format!("TLS: {error}"))?;
        let mut session = imap::Client::new(stream)
            .login(&account.username, &account.password)
            .map_err(|(error, _)| format!("login: {error}"))?;
        mark_one_seen_in_session(&mut session, ack)?;
        session.logout().ok();
    } else {
        let mut session = imap::Client::new(tcp)
            .login(&account.username, &account.password)
            .map_err(|(error, _)| format!("login: {error}"))?;
        mark_one_seen_in_session(&mut session, ack)?;
        session.logout().ok();
    }
    Ok(())
}

fn mark_one_seen_in_session<T: Read + Write>(
    session: &mut imap::Session<T>,
    ack: &DataSyncImapAckContext,
) -> Result<(), String> {
    let mailbox = session
        .select(&ack.folder)
        .map_err(|error| format!("select folder: {error}"))?;
    acknowledge_with_current_uidvalidity(ack.uid_validity, mailbox.uid_validity, || {
        session
            .uid_store(&ack.uid.to_string(), "+FLAGS (\\Seen)")
            .map_err(|error| format!("mark Seen: {error}"))?;
        Ok(())
    })
}

fn idle_wait_blocking(account: &AccountConfig, cancel: &watch::Receiver<bool>) {
    let result = if account.use_tls {
        idle_tls(account, cancel)
    } else {
        idle_plain(account, cancel)
    };
    if let Err(e) = result {
        crate::imap::log_error(&format!("IMAP IDLE error for {}: {}", account.iri, e));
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

fn fetch_tls(account: &AccountConfig) -> Result<Vec<FetchedEmail>, String> {
    let tcp = tcp_connect(&account.host, account.port)?;
    tcp.set_read_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    tcp.set_write_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    let tls_stream = tls
        .connect(&account.host, tcp)
        .map_err(|e| format!("TLS: {}", e))?;
    let mut session = imap::Client::new(tls_stream)
        .login(&account.username, &account.password)
        .map_err(|(e, _)| format!("login: {}", e))?;
    let emails = sync_folders(&mut session, &account.source_account_identifier, &account.monitored_folders)?;
    session.logout().ok();
    Ok(emails)
}

fn fetch_plain(account: &AccountConfig) -> Result<Vec<FetchedEmail>, String> {
    let tcp = tcp_connect(&account.host, account.port)?;
    tcp.set_read_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    tcp.set_write_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    let mut session = imap::Client::new(tcp)
        .login(&account.username, &account.password)
        .map_err(|(e, _)| format!("login: {}", e))?;
    let emails = sync_folders(&mut session, &account.source_account_identifier, &account.monitored_folders)?;
    session.logout().ok();
    Ok(emails)
}

fn idle_tls(account: &AccountConfig, cancel: &watch::Receiver<bool>) -> Result<(), String> {
    let tcp = tcp_connect(&account.host, account.port)?;
    tcp.set_read_timeout(Some(Duration::from_secs(IDLE_TCP_READ_TIMEOUT_SECS)))
        .ok();
    tcp.set_write_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    let tls_stream = tls
        .connect(&account.host, tcp)
        .map_err(|e| format!("TLS: {}", e))?;
    let mut session = imap::Client::new(tls_stream)
        .login(&account.username, &account.password)
        .map_err(|(e, _)| format!("login: {}", e))?;
    session
        .select(
            account
                .monitored_folders
                .first()
                .map(String::as_str)
                .unwrap_or("INBOX"),
        )
        .map_err(|e| e.to_string())?;
    while !*cancel.borrow() {
        let outcome = session
            .idle()
            .timeout(Duration::from_secs(5))
            .keepalive(false)
            .wait_while(imap::extensions::idle::stop_on_any)
            .map_err(|e| e.to_string())?;
        if !matches!(outcome, imap::extensions::idle::WaitOutcome::TimedOut) {
            break;
        }
    }
    session.logout().ok();
    Ok(())
}

fn idle_plain(account: &AccountConfig, cancel: &watch::Receiver<bool>) -> Result<(), String> {
    let tcp = tcp_connect(&account.host, account.port)?;
    tcp.set_read_timeout(Some(Duration::from_secs(IDLE_TCP_READ_TIMEOUT_SECS)))
        .ok();
    tcp.set_write_timeout(Some(Duration::from_secs(TCP_SESSION_READ_TIMEOUT_SECS)))
        .ok();
    let mut session = imap::Client::new(tcp)
        .login(&account.username, &account.password)
        .map_err(|(e, _)| format!("login: {}", e))?;
    session
        .select(
            account
                .monitored_folders
                .first()
                .map(String::as_str)
                .unwrap_or("INBOX"),
        )
        .map_err(|e| e.to_string())?;
    while !*cancel.borrow() {
        let outcome = session
            .idle()
            .timeout(Duration::from_secs(5))
            .keepalive(false)
            .wait_while(imap::extensions::idle::stop_on_any)
            .map_err(|e| e.to_string())?;
        if !matches!(outcome, imap::extensions::idle::WaitOutcome::TimedOut) {
            break;
        }
    }
    session.logout().ok();
    Ok(())
}

fn sync_folders<T: Read + Write>(
    session: &mut imap::Session<T>,
    account_iri: &str,
    folders: &[String],
) -> Result<Vec<FetchedEmail>, String> {
    let folders_to_sync: Vec<&str> = if folders.is_empty() {
        vec!["INBOX"]
    } else {
        folders.iter().map(|s| s.as_str()).collect()
    };

    let mut all_emails = vec![];
    for folder in folders_to_sync {
        let mailbox = session.select(folder).map_err(|e| e.to_string())?;
        let uid_validity = mailbox
            .uid_validity
            .ok_or_else(|| format!("IMAP folder '{}' did not provide UIDVALIDITY", folder))?;
        all_emails.extend(fetch_unseen(session, account_iri, folder, uid_validity)?);
    }
    Ok(all_emails)
}

fn fetch_unseen<T: Read + Write>(
    session: &mut imap::Session<T>,
    account_iri: &str,
    folder: &str,
    uid_validity: u32,
) -> Result<Vec<FetchedEmail>, String> {
    let uids = session.uid_search("UNSEEN").map_err(|e| e.to_string())?;

    if uids.is_empty() {
        return Ok(vec![]);
    }
    crate::imap::log_error(&format!(
        "IMAP: found {} UNSEEN uid(s): {:?}",
        uids.len(),
        uids.iter().take(5).collect::<Vec<_>>()
    ));

    let uid_set: String = uids
        .iter()
        .take(MAX_EMAILS_PER_FETCH)
        .map(|u| u.to_string())
        .collect::<Vec<_>>()
        .join(",");

    // BODY.PEEK[] reads the full message without setting the \Seen flag.
    // We mark \Seen explicitly only after successful persistence in run_account_loop.
    let messages = session
        .uid_fetch(&uid_set, "(UID BODY.PEEK[])")
        .map_err(|e| e.to_string())?;

    let mut result = vec![];
    for msg in messages.iter() {
        let uid = match msg.uid {
            Some(u) => u,
            None => {
                crate::imap::log_error("IMAP: fetch response missing UID, skipping");
                continue;
            }
        };
        let fallback_identity = format!(
            "imap-uid:{}:{}:{}:{}",
            account_iri, folder, uid_validity, uid
        );
        if let Some(body) = msg.body() {
            match parse_raw_email_with_fallback(body, &fallback_identity) {
                Ok(parsed) => result.push(FetchedEmail {
                    folder: folder.to_string(),
                    uid,
                    uid_validity,
                    parsed,
                }),
                Err(e) => crate::imap::log_error(&format!("IMAP parse error uid={}: {}", uid, e)),
            }
            continue;
        }
        // Fallback: combine RFC822 header + text when BODY[] not available
        if let (Some(hdr), Some(txt)) = (msg.header(), msg.text()) {
            crate::imap::log_error(&format!("IMAP: uid={} using header+text fallback", uid));
            let mut combined = Vec::with_capacity(hdr.len() + 2 + txt.len());
            combined.extend_from_slice(hdr);
            combined.extend_from_slice(b"\r\n");
            combined.extend_from_slice(txt);
            match parse_raw_email_with_fallback(&combined, &fallback_identity) {
                Ok(parsed) => result.push(FetchedEmail {
                    folder: folder.to_string(),
                    uid,
                    uid_validity,
                    parsed,
                }),
                Err(e) => crate::imap::log_error(&format!(
                    "IMAP parse error (fallback) uid={}: {}",
                    uid, e
                )),
            }
            continue;
        }
        crate::imap::log_error(&format!(
            "IMAP: uid={} no body, header={}, text={}",
            uid,
            msg.header().is_some(),
            msg.text().is_some()
        ));
    }

    Ok(result)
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

    let conversation_key = parsed
        .headers
        .get_first_value("References")
        .map(|references| {
            references
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_string()
        })
        .filter(|value| !value.is_empty())
        .or_else(|| {
            parsed
                .headers
                .get_first_value("In-Reply-To")
                .map(|value| {
                    value
                        .trim()
                        .trim_start_matches('<')
                        .trim_end_matches('>')
                        .to_string()
                })
                .filter(|value| !value.is_empty())
        })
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
                        "SELECT" => {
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
            idle_plain(&old_account, &old_cancel).unwrap();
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
            idle_plain(&new_account, &new_cancel).unwrap();
        });
        let mut wake_new = idle_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        wake_new.write_all(b"* 1 EXISTS\r\n").unwrap();
        new.await.unwrap();
        assert_eq!(server.join().unwrap(), vec!["\"Old\"", "\"New\""]);
    }
}
