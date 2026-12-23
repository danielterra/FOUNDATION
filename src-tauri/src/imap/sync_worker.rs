use mailparse::MailHeaderMap;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{watch, Mutex as AsyncMutex};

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

fn validate_raw_ready_for_ack(status: Option<&str>, transformed_email_count: usize) -> Result<bool, String> {
    if status == Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED) {
        return Ok(false);
    }
    if status != Some(crate::core_ontology::data_sync::STATUS_PENDING)
        || transformed_email_count != 1
    {
        return Err("IMAP message has no single durable email result; Seen was not confirmed".into());
    }
    Ok(true)
}

#[cfg(test)]
mod data_sync_ack_context_tests {
    use super::*;

    #[test]
    fn parses_exact_source_ack_context() {
        let context = DataSyncImapAckContext {
            account_iri: "foundation:IMAPAccount_fixture".into(),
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
            r#"{"account_iri":"foundation:IMAPAccount_fixture","folder":"INBOX","uid":0,"uid_validity":42}"#
        ).is_err());
    }

    #[test]
    fn uidvalidity_must_match_before_ack() {
        assert!(validate_ack_uid_validity(42, Some(42)).is_ok());
        assert!(validate_ack_uid_validity(42, Some(43)).is_err());
        assert!(validate_ack_uid_validity(42, None).is_err());
    }

    #[test]
    fn rejects_non_imap_or_mismatched_account_context() {
        assert!(validate_imap_source_context(
            "imap_example_account",
            Some("foundation:IMAPAccount_fixture"),
            "foundation:IMAPAccount_fixture",
        )
        .is_ok());
        assert!(validate_imap_source_context(
            "whatsapp_example_account",
            Some("foundation:IMAPAccount_fixture"),
            "foundation:IMAPAccount_fixture",
        )
        .is_err());
        assert!(validate_imap_source_context(
            "imap_example_account",
            Some("foundation:IMAPAccount_other"),
            "foundation:IMAPAccount_fixture",
        )
        .is_err());
        assert!(validate_imap_source_context(
            "imap_example_account",
            None,
            "foundation:IMAPAccount_fixture",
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
    iri: String,
    host: String,
    port: u16,
    use_tls: bool,
    username: String,
    password: String,
    sync_interval_minutes: i64,
    monitored_folders: Vec<String>,
}

pub async fn start_imap_sync(app: AppHandle) {
    let executor = app.state::<DbExecutor>().inner().clone();

    let accounts = match executor.read(|conn| load_account_configs(conn)).await {
        Ok(a) => a,
        Err(_) => return,
    };

    for account in accounts {
        spawn_account_sync(executor.clone(), app.clone(), account);
    }
}

pub async fn start_account_sync(app: AppHandle, account_iri: String) {
    let executor = app.state::<DbExecutor>().inner().clone();

    let account = match executor
        .read(move |conn| {
            load_account_configs(conn)
                .map(|accounts| accounts.into_iter().find(|a| a.iri == account_iri))
        })
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => {
            crate::imap::log_error("IMAP start_account_sync: account not found in configs");
            return;
        }
        Err(e) => {
            crate::imap::log_error(&format!("IMAP start_account_sync: {}", e));
            return;
        }
    };

    spawn_account_sync(executor, app, account);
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

fn spawn_account_sync(executor: DbExecutor, app: AppHandle, account: AccountConfig) {
    static WORKERS: OnceLock<AccountWorkers> = OnceLock::new();
    let (cancel, gate) = WORKERS
        .get_or_init(AccountWorkers::default)
        .replace(&account.iri);
    tauri::async_runtime::spawn(async move {
        // Wait for any in-flight sync/IDLE to finish before starting the replacement.
        let _guard = gate.lock().await;
        if !*cancel.borrow() {
            run_account_loop(executor, app, account, cancel).await;
        }
    });
}

// @story foundation:UserStory_1776972972770
// @ac foundation:AcceptanceCriterion_1780781150128
// @ac foundation:AcceptanceCriterion_1780781150164
// @ac foundation:AcceptanceCriterion_1780781150205
// @ac foundation:AcceptanceCriterion_1780781150286
async fn run_account_loop(
    executor: DbExecutor,
    app: AppHandle,
    account: AccountConfig,
    mut cancel: watch::Receiver<bool>,
) {
    const BACKOFFS: [u64; 3] = [5, 30, 120];
    let mut failure_count: usize = 0;

    loop {
        if *cancel.borrow() {
            return;
        }
        let _ = app.emit(
            "imap-sync-started",
            serde_json::json!({
                "accountIri": account.iri,
                "accountLabel": account.username,
            }),
        );

        // Reload configuration for every sync, including after IDLE and retries.
        let account_iri = account.iri.clone();
        let account = match executor
            .read(move |conn| {
                load_account_configs(conn)
                    .map(|accounts| accounts.into_iter().find(|a| a.iri == account_iri))
            })
            .await
        {
            Ok(Some(current)) => current,
            _ => return,
        };
        let account_clone = account.clone();
        let result =
            tokio::task::spawn_blocking(move || sync_account_blocking(&account_clone)).await;
        // A superseded fetch must not persist results from the previous folder selection.
        if *cancel.borrow() {
            return;
        }

        match result {
            Ok(Ok(emails)) => {
                if failure_count > 0 {
                    failure_count = 0;
                    let iri = account.iri.clone();
                    executor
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
                        .await
                        .ok();
                }

                // @story foundation:UserStory_1797330106330
                // @ac foundation:AcceptanceCriterion_1797330175132
                // @ac foundation:AcceptanceCriterion_1797330175150
                let mut stored_count: i64 = 0;
                let data_source_iri = match crate::data_sync::source::ensure_imap_data_source(
                    &executor,
                    &account.iri,
                )
                .await
                {
                    Ok(iri) => iri,
                    Err(error) => {
                        crate::imap::log_error(&format!("IMAP Data Sync source unavailable: {error}"));
                        continue;
                    }
                };
                for fetched in emails {
                    let FetchedEmail { folder, uid, uid_validity, parsed } = fetched;
                    let payload = match serde_json::to_string(&parsed) {
                        Ok(value) => value,
                        Err(error) => {
                            crate::imap::log_error(&format!("IMAP event serialization failed: {error}"));
                            continue;
                        }
                    };
                    let ack_context = DataSyncImapAckContext {
                        account_iri: account.iri.clone(),
                        folder: folder.clone(),
                        uid,
                        uid_validity,
                    };
                    let source_ref = match serde_json::to_string(&ack_context) {
                        Ok(value) => value,
                        Err(error) => {
                            crate::imap::log_error(&format!("IMAP ACK context serialization failed: {error}"));
                            continue;
                        }
                    };
                    let external_id = format!("imap:{}:{}:{}:{}", account.iri, folder, uid_validity, uid);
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
                        Err(error) => crate::imap::log_error(&format!("IMAP Data Sync staging failed for UID {uid}: {error}")),
                    }
                }

                let _ = app.emit(
                    "imap-sync-finished",
                    serde_json::json!({
                        "accountIri": account.iri,
                        "accountLabel": account.username,
                        "storedCount": stored_count,
                    }),
                );

                let account_iri = account.iri.clone();
                executor
                    .write(move |conn| write_sync_log(conn, &account_iri, stored_count, None))
                    .await
                    .ok();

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

                failure_count += 1;

                if should_alert_after_failure(failure_count) {
                    let _ = app.emit(
                        "imap-sync-finished",
                        serde_json::json!({
                            "accountIri": account.iri,
                            "accountLabel": account.username,
                            "error": msg,
                        }),
                    );
                    failure_count = 0;
                    let account_iri = account.iri.clone();
                    let err_msg = msg.clone();
                    executor
                        .write(move |conn| {
                            write_sync_log(conn, &account_iri, 0, Some(&err_msg)).ok();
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

fn write_sync_log(
    conn: &mut crate::eavto::Connection,
    account_iri: &str,
    emails_imported: i64,
    error: Option<&str>,
) -> Result<String, String> {
    let ts = chrono::Utc::now();
    let ts_ms = ts.timestamp_millis();
    let ts_iso = ts.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let log_iri = format!("foundation:IMAPSyncLog_{}", ts_ms);

    Individual::new(&log_iri)
        .assert(conn, "foundation:IMAPSyncLog", &ts_iso, "history", "imap")
        .map_err(|e| format!("synclog: {}", e))?;
    Individual::new(&log_iri)
        .add_property(
            conn,
            "foundation:syncStartedAt",
            vec![datetime_lit(&ts_iso)],
            "imap",
        )
        .map_err(|e| e.to_string())?;
    Individual::new(&log_iri)
        .add_property(
            conn,
            "foundation:syncEmailsImported",
            vec![Object::Integer(emails_imported)],
            "imap",
        )
        .map_err(|e| e.to_string())?;
    Individual::new(&log_iri)
        .add_property(
            conn,
            "foundation:syncForAccount",
            vec![Object::Iri(account_iri.to_string())],
            "imap",
        )
        .map_err(|e| e.to_string())?;
    if let Some(err) = error {
        Individual::new(&log_iri)
            .add_property(
                conn,
                "foundation:syncErrorMessage",
                vec![str_lit(err)],
                "imap",
            )
            .map_err(|e| e.to_string())?;
    }

    Ok(String::new())
}

fn datetime_lit(v: &str) -> Object {
    Object::Literal {
        value: v.to_string(),
        datatype: Some("xsd:dateTime".to_string()),
        language: None,
    }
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
pub(crate) async fn confirm_seen_for_raw_record(
    executor: &DbExecutor,
    raw_record_iri: &str,
) -> Result<(), String> {
    let raw_iri = raw_record_iri.to_string();
    let (source_iri, source_ref, source_account, namespace, raw_status, transformed_email) = executor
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
            let transformed_email = if transformed_iris.len() == 1
                && crate::owl::is_instance_of(conn, &transformed_iris[0], "foundation:Email")
            {
                Some(transformed_iris[0].clone())
            } else {
                None
            };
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
            Ok((source_iri, source_ref, source_account, namespace, raw_status, transformed_email))
        })
        .await?;
    let needs_ack = validate_raw_ready_for_ack(
        raw_status.as_deref(),
        usize::from(transformed_email.is_some()),
    )?;
    if !needs_ack {
        return Ok(());
    }
    let ack = parse_imap_ack_context(&source_ref)?;
    validate_imap_source_context(&namespace, source_account.as_deref(), &ack.account_iri)?;
    let account_iri = ack.account_iri.clone();
    let account = executor
        .read(move |conn| {
            load_account_configs(conn)
                .map_err(|error| error.to_string())?
                .into_iter()
                .find(|account| account.iri == account_iri)
                .ok_or_else(|| "IMAP account configuration is unavailable".to_string())
        })
        .await?;
    tokio::task::spawn_blocking(move || mark_seen_checked_blocking(&account, &ack))
        .await
        .map_err(|error| format!("IMAP acknowledgement task failed: {error}"))??;

    let raw_for_write = raw_record_iri.to_string();
    let email_iri = transformed_email
        .ok_or_else(|| "IMAP transformed email link disappeared before acknowledgement".to_string())?;
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let current = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_for_write)?;
                if current.transform_status.as_deref() == Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED) {
                    return Ok(String::new());
                }
                if current.transform_status.as_deref() != Some(crate::core_ontology::data_sync::STATUS_PENDING)
                    || current.data_source_iri.as_deref() != Some(source_iri.as_str())
                {
                    return Err("IMAP RawDataRecord changed before completion".into());
                }
                crate::core_ontology::data_sync::mark_raw_transformed(
                    conn,
                    &raw_for_write,
                    &[email_iri.as_str()],
                )?;
                Ok(String::new())
            })
        })
        .await
        .map(|_| ())
}

/// Transform one IMAP RawDataRecord from the Data Sync Automation.
/// The connector only stages the structured event. This function writes its
/// domain result through the existing idempotent email extractor.
// @story foundation:UserStory_1797330106330
// @ac foundation:AcceptanceCriterion_1797330175132
// @ac foundation:AcceptanceCriterion_1797330175150
pub(crate) async fn transform_raw_record(
    executor: &DbExecutor,
    raw_record_iri: &str,
) -> Result<(), String> {
    let raw_iri = raw_record_iri.to_string();
    let raw_for_read = raw_iri.clone();
    let (source_iri, payload, source_ref, namespace) = executor
        .read(move |conn| {
            let types = crate::owl::query_by_entity_predicate(conn, &raw_for_read, "rdf:type")
                .map_err(|error| error.to_string())?;
            if !types.triples.iter().any(|triple| {
                triple.object.as_iri() == Some("foundation:RawDataRecord")
            }) {
                return Err("IMAP transform input is not a RawDataRecord".into());
            }
            let source_iri = crate::owl::get_iri_property(
                conn,
                &raw_for_read,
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
            let payload = crate::owl::get_literal_property(
                conn,
                &raw_for_read,
                "foundation:rawPayload",
            )
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "IMAP RawDataRecord has no structured payload".to_string())?;
            let source_ref = crate::owl::get_literal_property(
                conn,
                &raw_for_read,
                "foundation:rawSourceRef",
            )
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "IMAP RawDataRecord has no source context".to_string())?;
            Ok((source_iri, payload, source_ref, namespace))
        })
        .await?;
    let ack = parse_imap_ack_context(&source_ref)?;
    let account_iri = ack.account_iri.clone();
    let account = executor
        .read(move |conn| {
            let account = load_account_configs(conn)?
                .into_iter()
                .find(|account| account.iri == account_iri)
                .ok_or_else(|| "IMAP account configuration is unavailable".to_string())?;
            let source_account = crate::owl::get_literal_property(
                conn,
                &source_iri,
                "foundation:sourceAccountIdentifier",
            )
            .map_err(|error| error.to_string())?;
            validate_imap_source_context(&namespace, source_account.as_deref(), &account.iri)?;
            Ok(account)
        })
        .await?;
    let email: ParsedEmail = serde_json::from_str(&payload)
        .map_err(|_| "IMAP RawDataRecord payload is invalid".to_string())?;
    let raw_for_write = raw_iri;
    executor
        .write(move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let email_iri = crate::imap::extractor::store_email_in_transaction(
                    conn,
                    &account.iri,
                    &email,
                )?;
                crate::owl::Individual::new(&raw_for_write)
                    .add_property(
                        conn,
                        "foundation:transformedInto",
                        vec![crate::owl::Object::Iri(email_iri)],
                        "data_sync",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
        })
        .await
        .map(|_| ())
}

fn mark_seen_checked_blocking(
    account: &AccountConfig,
    ack: &DataSyncImapAckContext,
) -> Result<(), String> {
    if account.iri != ack.account_iri {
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
    validate_ack_uid_validity(ack.uid_validity, mailbox.uid_validity)?;
    session
        .uid_store(&ack.uid.to_string(), "+FLAGS (\\Seen)")
        .map_err(|error| format!("mark Seen: {error}"))?;
    Ok(())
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
    let emails = sync_folders(&mut session, &account.iri, &account.monitored_folders)?;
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
    let emails = sync_folders(&mut session, &account.iri, &account.monitored_folders)?;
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
    (plain.unwrap_or_default(), html)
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

fn load_account_configs(conn: &crate::eavto::Connection) -> Result<Vec<AccountConfig>, String> {
    let iris = crate::owl::find_entities_with_property(conn, "rdf:type", "foundation:IMAPAccount")
        .map_err(|e| e.to_string())?;

    let mut configs = vec![];
    for iri in iris {
        let host = match crate::owl::get_literal_property(conn, &iri, "foundation:imapHost") {
            Ok(Some(h)) => h,
            _ => continue,
        };
        let port = crate::owl::get_literal_property(conn, &iri, "foundation:imapPort")
            .unwrap_or_default()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(DEFAULT_IMAP_PORT);
        let use_tls = crate::owl::get_literal_property(conn, &iri, "foundation:imapUseTLS")
            .unwrap_or_default()
            .map(|v| v == "true")
            .unwrap_or(true);
        let username = crate::owl::get_literal_property(conn, &iri, "foundation:imapUsername")
            .unwrap_or_default()
            .unwrap_or_default();
        let sync_interval_minutes =
            crate::owl::get_literal_property(conn, &iri, "foundation:syncInterval")
                .unwrap_or_default()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(DEFAULT_SYNC_INTERVAL_MINUTES);

        let cred_iri = match crate::owl::get_iri_property(conn, &iri, "foundation:hasCredential") {
            Ok(Some(c)) => c,
            _ => continue,
        };
        let password =
            match crate::owl::get_literal_property(conn, &cred_iri, "foundation:credentialValue") {
                Ok(Some(p)) => p,
                _ => continue,
            };

        let monitored_folders =
            crate::owl::get_all_literal_properties(conn, &iri, "foundation:imapMonitoredFolders")
                .unwrap_or_default();

        configs.push(AccountConfig {
            iri,
            host,
            port,
            use_tls,
            username,
            password,
            sync_interval_minutes,
            monitored_folders,
        });
    }

    Ok(configs)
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
}

#[cfg(test)]
mod worker_replacement_tests {
    use super::*;

    #[tokio::test]
    async fn replacement_waits_for_old_simulated_idle_connection() {
        let workers = AccountWorkers::default();
        let (old, gate) = workers.replace("test-account");
        let old_connection = gate.lock().await;
        let (new, replacement_gate) = workers.replace("test-account");
        assert!(*old.borrow());
        assert!(!*new.borrow());
        assert!(replacement_gate.try_lock().is_err());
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
