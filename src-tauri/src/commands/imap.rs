use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

use crate::eavto::Connection;
use crate::owl::{DbExecutor, Individual, Object};

const CONNECTION_TIMEOUT_SECS: u64 = 15;
const DEFAULT_SYNC_HISTORY_LIMIT: i64 = 50;

fn str_lit(v: impl Into<String>) -> Object {
    Object::Literal {
        value: v.into(),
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

fn set_prop(
    conn: &mut Connection,
    iri: &str,
    prop: &str,
    values: Vec<Object>,
    origin: &str,
) -> Result<(), String> {
    Individual::clear_property(conn, iri, prop, origin).ok();
    Individual::new(iri)
        .add_property(conn, prop, values, origin)
        .map_err(|e| format!("{}: {}", prop, e))
}

fn get_int(conn: &Connection, iri: &str, prop: &str, default: i64) -> i64 {
    crate::owl::get_literal_property(conn, iri, prop)
        .unwrap_or_default()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(default)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ImapAccountInput {
    pub label: String,
    pub host: String,
    pub port: u16,
    pub use_tls: bool,
    pub username: String,
    pub password: String,
    pub sync_interval_minutes: i64,
}

#[derive(Debug, Serialize)]
pub struct ImapAccountSummary {
    pub iri: String,
    pub label: String,
    pub host: String,
    pub port: i64,
    pub use_tls: bool,
    pub username: String,
    pub sync_interval_minutes: i64,
    pub last_error: Option<String>,
    pub is_connected: bool,
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776972953845
// @ac foundation:AcceptanceCriterion_1780781149125
// @ac foundation:AcceptanceCriterion_1780781149265
// @ac foundation:AcceptanceCriterion_1780781149543
pub async fn imap__save_account(
    _app: AppHandle,
    account_iri: Option<String>,
    input: ImapAccountInput,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .write(move |conn| {
            let ts = chrono::Utc::now().timestamp_millis();
            let iri = account_iri.unwrap_or_else(|| format!("foundation:IMAPAccount_{}", ts));
            let ind = Individual::new(&iri);

            ind.assert(
                conn,
                "foundation:IMAPAccount",
                &input.label,
                "alternate_email",
                "imap",
            )
            .map_err(|e| format!("assert: {}", e))?;

            set_prop(
                conn,
                &iri,
                "foundation:imapHost",
                vec![str_lit(&input.host)],
                "imap",
            )?;
            set_prop(
                conn,
                &iri,
                "foundation:imapPort",
                vec![Object::Integer(input.port as i64)],
                "imap",
            )?;
            set_prop(
                conn,
                &iri,
                "foundation:imapUseTLS",
                vec![bool_lit(input.use_tls)],
                "imap",
            )?;
            set_prop(
                conn,
                &iri,
                "foundation:imapUsername",
                vec![str_lit(&input.username)],
                "imap",
            )?;
            set_prop(
                conn,
                &iri,
                "foundation:syncInterval",
                vec![Object::Integer(input.sync_interval_minutes)],
                "imap",
            )?;
            set_prop(
                conn,
                &iri,
                "foundation:hasStatus",
                vec![Object::Iri("foundation:Pending".to_string())],
                "imap",
            )?;

            let existing_cred =
                crate::owl::get_iri_property(conn, &iri, "foundation:hasCredential")
                    .ok()
                    .flatten();

            if !input.password.is_empty() {
                if let Some(old_cred) = &existing_cred {
                    Individual::retract(conn, old_cred, "imap").ok();
                }
                let cred_iri = format!("foundation:IMAPCredential_{}", ts);
                let cred = Individual::new(&cred_iri);
                cred.assert(
                    conn,
                    "foundation:UsernamePasswordCredential",
                    &cred_iri,
                    "vpn_key",
                    "imap",
                )
                .map_err(|e| format!("credential: {}", e))?;
                cred.add_property(
                    conn,
                    "foundation:credentialUsername",
                    vec![str_lit(&input.username)],
                    "imap",
                )
                .map_err(|e| format!("credentialUsername: {}", e))?;
                cred.add_property(
                    conn,
                    "foundation:credentialValue",
                    vec![str_lit(&input.password)],
                    "imap",
                )
                .map_err(|e| format!("credentialValue: {}", e))?;
                set_prop(
                    conn,
                    &iri,
                    "foundation:hasCredential",
                    vec![Object::Iri(cred_iri)],
                    "imap",
                )?;
            } else if existing_cred.is_none() {
                return Err("Password required for a new account".to_string());
            }

            Ok(iri)
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn imap__get_accounts(
    limit: Option<i64>,
    offset: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<ImapAccountSummary>, String> {
    executor
        .read(move |conn| {
            // bounded-por-natureza; keyset-tx não agrega (não é append-no-topo)
            let page_size = limit.unwrap_or(100).max(1).min(500);
            let page_offset = offset.unwrap_or(0).max(0);
            let iris = crate::owl::find_entities_with_property_bounded(
                conn,
                "rdf:type",
                "foundation:IMAPAccount",
                page_size,
                page_offset,
                Some("rdfs:label"),
            )
            .map_err(|e| e.to_string())?;

            iris.into_iter()
                .map(|iri| {
                    let label = crate::owl::get_literal_property(conn, &iri, "rdfs:label")
                        .unwrap_or_default()
                        .unwrap_or_else(|| iri.clone());
                    let host = crate::owl::get_literal_property(conn, &iri, "foundation:imapHost")
                        .unwrap_or_default()
                        .unwrap_or_default();
                    let port = get_int(conn, &iri, "foundation:imapPort", 993);
                    let use_tls =
                        crate::owl::get_literal_property(conn, &iri, "foundation:imapUseTLS")
                            .unwrap_or_default()
                            .map(|v| v == "true")
                            .unwrap_or(true);
                    let username =
                        crate::owl::get_literal_property(conn, &iri, "foundation:imapUsername")
                            .unwrap_or_default()
                            .unwrap_or_default();
                    let sync_interval_minutes = get_int(conn, &iri, "foundation:syncInterval", 15);
                    let last_error = crate::owl::get_literal_property(
                        conn,
                        &iri,
                        "foundation:lastConnectionError",
                    )
                    .unwrap_or_default();
                    let is_connected =
                        crate::owl::get_literal_property(conn, &iri, "foundation:isConnected")
                            .unwrap_or_default()
                            .map(|v| v == "true")
                            .unwrap_or(false);

                    Ok(ImapAccountSummary {
                        iri,
                        label,
                        host,
                        port,
                        use_tls,
                        username,
                        sync_interval_minutes,
                        last_error,
                        is_connected,
                    })
                })
                .collect()
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776972953845
// @ac foundation:AcceptanceCriterion_1780781149396
pub async fn imap__test_connection(
    host: String,
    port: u16,
    use_tls: bool,
    username: String,
    password: String,
    state: State<'_, crate::commands::SetupEmailVerificationState>,
) -> Result<crate::commands::SetupEmailTestResult, String> {
    let account_fingerprint = crate::commands::setup_email_account_fingerprint(
        &host, port, use_tls, &username, &password,
    );
    let connection_username = username.clone();
    let endpoint = tokio::task::spawn_blocking(move || -> Result<String, String> {
        connect_and_login(&host, port, use_tls, &connection_username, &password)?;
        Ok(format!("{}:{}", host, port))
    })
    .await
    .map_err(|e| format!("Task error: {}", e))??;
    let verification_token = state.record_success(&username, &account_fingerprint)?;
    Ok(crate::commands::SetupEmailTestResult {
        message: format!("Connection to {} succeeded.", endpoint),
        verification_token,
    })
}

pub fn connect_and_login(
    host: &str,
    port: u16,
    use_tls: bool,
    username: &str,
    password: &str,
) -> Result<(), String> {
    let addr = (host, port);
    let timeout = std::time::Duration::from_secs(CONNECTION_TIMEOUT_SECS);

    if use_tls {
        let tcp = std::net::TcpStream::connect(addr)
            .map_err(|e| format!("TCP connection failed: {}", e))?;
        tcp.set_read_timeout(Some(timeout)).ok();
        tcp.set_write_timeout(Some(timeout)).ok();
        let tls = native_tls::TlsConnector::new().map_err(|e| format!("TLS init: {}", e))?;
        let tls_stream = tls
            .connect(host, tcp)
            .map_err(|e| format!("TLS handshake failed: {}", e))?;
        let mut session = imap::Client::new(tls_stream)
            .login(username, password)
            .map_err(|(e, _)| format!("Login failed: {}", e))?;
        session.logout().ok();
    } else {
        let stream =
            std::net::TcpStream::connect(addr).map_err(|e| format!("Connection failed: {}", e))?;
        stream.set_read_timeout(Some(timeout)).ok();
        stream.set_write_timeout(Some(timeout)).ok();
        let mut session = imap::Client::new(stream)
            .login(username, password)
            .map_err(|(e, _)| format!("Login failed: {}", e))?;
        session.logout().ok();
    }
    Ok(())
}

pub fn list_imap_folders(
    host: &str,
    port: u16,
    use_tls: bool,
    username: &str,
    password: &str,
) -> Result<Vec<String>, String> {
    let addr = (host, port);
    let timeout = std::time::Duration::from_secs(CONNECTION_TIMEOUT_SECS);

    let names = if use_tls {
        let tcp = std::net::TcpStream::connect(addr).map_err(|e| format!("TCP: {}", e))?;
        tcp.set_read_timeout(Some(timeout)).ok();
        tcp.set_write_timeout(Some(timeout)).ok();
        let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
        let tls_stream = tls.connect(host, tcp).map_err(|e| format!("TLS: {}", e))?;
        let mut session = imap::Client::new(tls_stream)
            .login(username, password)
            .map_err(|(e, _)| format!("login: {}", e))?;
        let names = session
            .list(Some(""), Some("*"))
            .map_err(|e| e.to_string())?
            .iter()
            .map(|n| n.name().to_string())
            .collect::<Vec<_>>();
        session.logout().ok();
        names
    } else {
        let stream = std::net::TcpStream::connect(addr).map_err(|e| format!("TCP: {}", e))?;
        stream.set_read_timeout(Some(timeout)).ok();
        stream.set_write_timeout(Some(timeout)).ok();
        let mut session = imap::Client::new(stream)
            .login(username, password)
            .map_err(|(e, _)| format!("login: {}", e))?;
        let names = session
            .list(Some(""), Some("*"))
            .map_err(|e| e.to_string())?
            .iter()
            .map(|n| n.name().to_string())
            .collect::<Vec<_>>();
        session.logout().ok();
        names
    };

    Ok(names)
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776972953892
// @ac foundation:AcceptanceCriterion_1780781149750
pub async fn imap__list_folders(
    host: String,
    port: u16,
    use_tls: bool,
    username: String,
    password: String,
) -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
        let folders = list_imap_folders(&host, port, use_tls, &username, &password)?;
        Ok(folders)
    })
    .await
    .map_err(|e| format!("Task error: {}", e))?
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776972953892
// @ac foundation:AcceptanceCriterion_1780781149819
// @ac foundation:AcceptanceCriterion_1780781149879
// @ac foundation:AcceptanceCriterion_1780781149918
pub async fn imap__save_monitored_folders(
    account_iri: String,
    folders: Vec<String>,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            Individual::clear_property(
                conn,
                &account_iri,
                "foundation:imapMonitoredFolders",
                "imap",
            )
            .ok();
            if !folders.is_empty() {
                let values: Vec<Object> = folders.iter().map(|f| str_lit(f)).collect();
                Individual::new(&account_iri)
                    .add_property(conn, "foundation:imapMonitoredFolders", values, "imap")
                    .map_err(|e| format!("folders: {}", e))?;
            }
            Ok(String::new())
        })
        .await
        .map(|_| ())
}

#[derive(Debug, Serialize)]
pub struct SyncLogEntry {
    pub iri: String,
    pub started_at: String,
    pub emails_imported: i64,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SyncHistoryPage {
    pub items: Vec<SyncLogEntry>,
    pub next_cursor: Option<i64>,
    pub has_more: bool,
    /// Pinned on the first page (MAX(tx) at query time); echo on subsequent pages to keep
    /// membership frozen. SyncLog entries are create-immutable, so creation_tx IS the domain
    /// ordering key — same ADR exception as RawDataRecord (foundation:ArchitectureDecisionRecord_1781556688201).
    pub snapshot_tx: i64,
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776972972851
// @ac foundation:AcceptanceCriterion_1780781150560
// @ac foundation:AcceptanceCriterion_1780781150596
// @ac foundation:AcceptanceCriterion_1780781150636
pub async fn imap__get_sync_history(
    account_iri: String,
    after_tx: Option<i64>,
    limit: Option<i64>,
    snapshot_tx: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<SyncHistoryPage, String> {
    executor
        .read(move |conn| {
            let page_size = limit.unwrap_or(DEFAULT_SYNC_HISTORY_LIMIT).max(1).min(500);

            let pinned_tx: i64 = match snapshot_tx {
                Some(tx) => tx,
                None => conn
                    .query_row("SELECT COALESCE(MAX(tx), 0) FROM triples", [], |row| {
                        row.get(0)
                    })
                    .map_err(|e| e.to_string())?,
            };

            let rows = crate::owl::find_entities_with_property_keyset(
                conn,
                "foundation:syncForAccount",
                &account_iri,
                after_tx,
                page_size + 1,
            )
            .map_err(|e| e.to_string())?;

            let has_more = rows.len() as i64 > page_size;
            let rows: Vec<(String, i64)> = rows.into_iter().take(page_size as usize).collect();
            let next_cursor: Option<i64> = if has_more {
                rows.last().map(|(_, tx)| *tx)
            } else {
                None
            };

            let items: Vec<SyncLogEntry> = rows
                .into_iter()
                .filter_map(|(iri, _tx)| {
                    let started_at =
                        crate::owl::get_literal_property(conn, &iri, "foundation:syncStartedAt")
                            .unwrap_or_default()
                            .unwrap_or_default();
                    let emails_imported = crate::owl::get_literal_property(
                        conn,
                        &iri,
                        "foundation:syncEmailsImported",
                    )
                    .unwrap_or_default()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                    let error =
                        crate::owl::get_literal_property(conn, &iri, "foundation:syncErrorMessage")
                            .unwrap_or_default();
                    Some(SyncLogEntry {
                        iri,
                        started_at,
                        emails_imported,
                        error,
                    })
                })
                .collect();

            Ok(SyncHistoryPage {
                items,
                next_cursor,
                has_more,
                snapshot_tx: pinned_tx,
            })
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn imap__start_account_sync(app: AppHandle, account_iri: String) -> Result<(), String> {
    crate::imap::sync_worker::start_account_sync(app, account_iri).await;
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn imap__delete_account(
    account_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            if let Ok(Some(cred_iri)) =
                crate::owl::get_iri_property(conn, &account_iri, "foundation:hasCredential")
            {
                Individual::retract(conn, &cred_iri, "imap")
                    .map_err(|e| format!("credential: {}", e))?;
            }
            Individual::retract(conn, &account_iri, "imap")
                .map_err(|e| format!("account: {}", e))?;
            Ok(String::new())
        })
        .await
        .map(|_| ())
}
