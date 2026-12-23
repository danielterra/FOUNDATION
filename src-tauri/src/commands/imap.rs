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

// Existing credentials may be reused only for the endpoint and login they
// were saved for. Changing the destination requires entering the password.
fn existing_test_password(
    conn: &Connection,
    account: &str,
    host: &str,
    port: u16,
    use_tls: bool,
    username: &str,
) -> Result<String, String> {
    let literal = |property| {
        crate::owl::get_literal_property(conn, account, property).map_err(|error| error.to_string())
    };
    if literal("foundation:imapHost")?.as_deref() != Some(host)
        || literal("foundation:imapPort")?.and_then(|v| v.parse::<u16>().ok()) != Some(port)
        || literal("foundation:imapUseTLS")?.as_deref()
            != Some(if use_tls { "true" } else { "false" })
        || literal("foundation:imapUsername")?.as_deref() != Some(username)
    {
        return Err("Informe a senha para testar um servidor ou usuário alterado.".into());
    }
    let credential = crate::owl::get_iri_property(conn, account, "foundation:hasCredential")
        .map_err(|error| error.to_string())?
        .ok_or("Informe a senha da conta IMAP.")?;
    crate::owl::get_literal_property(conn, &credential, "foundation:credentialValue")
        .map_err(|error| error.to_string())?
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Informe a senha da conta IMAP.".into())
}

// @story foundation:UserStory_1776972953845
// @ac foundation:AcceptanceCriterion_1780781149396
fn verify_account_test(
    state: &crate::commands::SetupEmailVerificationState,
    token: &str,
    input: &ImapAccountInput,
    password: &str,
) -> Result<(), String> {
    let fingerprint = crate::commands::setup_email_account_fingerprint(
        &input.host,
        input.port,
        input.use_tls,
        &input.username,
        password,
    );
    state
        .validate(token, &input.username, &fingerprint)
        .map_err(|_| "Teste a conexão com a configuração atual antes de salvar.".to_string())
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
    verification_token: String,
    verification: State<'_, crate::commands::SetupEmailVerificationState>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let verification = verification.inner().clone();
    save_verified_account_and_provision_source(
        executor.inner(),
        account_iri,
        input,
        verification_token,
        verification,
    )
    .await
}

// @story foundation:UserStory_1797330106330
// @ac foundation:AcceptanceCriterion_1797330175132
// @ac foundation:AcceptanceCriterion_1797330175150
async fn save_verified_account_and_provision_source(
    executor: &DbExecutor,
    account_iri: Option<String>,
    input: ImapAccountInput,
    verification_token: String,
    verification: crate::commands::SetupEmailVerificationState,
) -> Result<String, String> {
    let account_iri = executor
        .write(move |conn| {
            save_account_with_verification(
                conn,
                account_iri,
                input,
                &verification_token,
                &verification,
            )
        })
        .await?;
    ensure_imap_data_source_for_account(executor, &account_iri).await?;
    Ok(account_iri)
}

async fn ensure_imap_data_source_for_account(
    executor: &DbExecutor,
    account_iri: &str,
) -> Result<String, String> {
    crate::data_sync::source::ensure_imap_data_source(executor, account_iri)
        .await
        .map_err(|error| format!("IMAP account saved, but its Data Sync source could not be provisioned: {error}"))
}

fn save_account_with_verification(
    conn: &mut Connection,
    account_iri: Option<String>,
    input: ImapAccountInput,
    verification_token: &str,
    verification: &crate::commands::SetupEmailVerificationState,
) -> Result<String, String> {
    let password = if input.password.is_empty() {
        let account = account_iri
            .as_deref()
            .ok_or("Informe a senha da conta IMAP.")?;
        existing_test_password(
            conn,
            account,
            &input.host,
            input.port,
            input.use_tls,
            &input.username,
        )?
    } else {
        input.password.clone()
    };
    verify_account_test(&verification, &verification_token, &input, &password)?;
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

    let existing_cred = crate::owl::get_iri_property(conn, &iri, "foundation:hasCredential")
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
    account_iri: Option<String>,
    executor: State<'_, DbExecutor>,
    state: State<'_, crate::commands::SetupEmailVerificationState>,
) -> Result<crate::commands::SetupEmailTestResult, String> {
    let password = if password.is_empty() {
        let account = account_iri.ok_or("Informe a senha da conta IMAP.")?;
        let (host, username) = (host.clone(), username.clone());
        executor
            .read(move |conn| {
                existing_test_password(conn, &account, &host, port, use_tls, &username)
            })
            .await?
    } else {
        password
    };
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

#[cfg(test)]
mod verification_tests {
    use super::*;

    fn input() -> ImapAccountInput {
        ImapAccountInput {
            label: "Fixture".into(),
            host: "imap.example.test".into(),
            port: 993,
            use_tls: true,
            username: "fixture@example.test".into(),
            password: "synthetic-password".into(),
            sync_interval_minutes: 15,
        }
    }

    #[test]
    fn saving_requires_success_for_current_configuration() {
        let state = crate::commands::SetupEmailVerificationState::default();
        let mut input = input();
        let fingerprint = crate::commands::setup_email_account_fingerprint(
            &input.host,
            input.port,
            input.use_tls,
            &input.username,
            &input.password,
        );
        assert!(verify_account_test(&state, "", &input, &input.password).is_err());
        let token = state.record_success(&input.username, &fingerprint).unwrap();
        assert!(verify_account_test(&state, &token, &input, &input.password).is_ok());
        input.host = "other.example.test".into();
        assert!(verify_account_test(&state, &token, &input, &input.password).is_err());
        input.host = "imap.example.test".into();
        input.port = 143;
        assert!(verify_account_test(&state, &token, &input, &input.password).is_err());
        input.port = 993;
        input.use_tls = false;
        assert!(verify_account_test(&state, &token, &input, &input.password).is_err());
        input.use_tls = true;
        input.username = "other@example.test".into();
        assert!(verify_account_test(&state, &token, &input, &input.password).is_err());
        input.username = "fixture@example.test".into();
        assert!(verify_account_test(&state, &token, &input, "changed").is_err());
    }

    #[test]
    fn save_rejects_unverified_or_changed_configuration_before_writing() {
        let directory = tempfile::tempdir().unwrap();
        let mut conn =
            foundation_core::eavto::initialize_db(&directory.path().join("fixture.sqlite"))
                .unwrap();
        let state = crate::commands::SetupEmailVerificationState::default();
        let input = input();
        let fingerprint = crate::commands::setup_email_account_fingerprint(
            &input.host,
            input.port,
            input.use_tls,
            &input.username,
            &input.password,
        );
        let token = state.record_success(&input.username, &fingerprint).unwrap();
        assert!(save_account_with_verification(&mut conn, None, input, "invalid", &state).is_err());
        let mut changed = self::input();
        changed.host = "other.example.test".into();
        assert!(save_account_with_verification(&mut conn, None, changed, &token, &state).is_err());
        assert!(
            crate::owl::Class::get_instances(&conn, "foundation:IMAPAccount")
                .unwrap()
                .is_empty()
        );
        assert!(
            crate::owl::Class::get_instances(&conn, "foundation:UsernamePasswordCredential")
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn onboarding_save_provisions_account_scoped_transform_source() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("imap-onboarding.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&path).unwrap();
        crate::owl::seed_icon_library(&mut conn);
        crate::owl::Individual::new("foundation:Automation_1797789106594")
            .assert_without_icon(
                &mut conn,
                "foundation:Automation",
                "Synthetic IMAP transform",
                "test",
            )
            .unwrap();
        let executor = DbExecutor::new(conn, path);
        let input = input();
        let state = crate::commands::SetupEmailVerificationState::default();
        let fingerprint = crate::commands::setup_email_account_fingerprint(
            &input.host,
            input.port,
            input.use_tls,
            &input.username,
            &input.password,
        );
        let token = state.record_success(&input.username, &fingerprint).unwrap();

        let account_iri = save_verified_account_and_provision_source(
            &executor,
            None,
            input,
            token,
            state,
        )
        .await
        .unwrap();
        let data_source_iri = crate::data_sync::source::integrated_library_data_source_iri(
            "imap",
            &account_iri,
        );
        let values = executor
            .read(move |conn| {
                Ok((
                    crate::owl::get_iri_property(
                        conn,
                        &data_source_iri,
                        "foundation:transformAutomation",
                    )
                    .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(
                        conn,
                        &data_source_iri,
                        "foundation:transformTriggerMode",
                    )
                    .map_err(|error| error.to_string())?,
                    crate::owl::get_literal_property(
                        conn,
                        &data_source_iri,
                        "foundation:sourceAccountIdentifier",
                    )
                    .map_err(|error| error.to_string())?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(
            values.0.as_deref(),
            Some("foundation:Automation_1797789106594")
        );
        assert_eq!(
            values.1.as_deref(),
            Some(crate::data_sync::integrated_library::TRANSFORM_TRIGGER_AFTER_EVENT)
        );
        assert_eq!(values.2.as_deref(), Some(account_iri.as_str()));
    }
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
    pub next_cursor: Option<crate::core_ontology::data_sync::EntityPageCursor>,
    pub has_more: bool,
    /// Legacy snapshot marker echoed for compatibility. The current keyset API
    /// does not enforce this snapshot on membership or property reads.
    pub snapshot_tx: i64,
}

fn sync_history_rows(
    conn: &crate::owl::Connection,
    account: &str,
    cursor: Option<&crate::core_ontology::data_sync::EntityPageCursor>,
    page_size: i64,
) -> Result<
    (
        Vec<(String, i64)>,
        Option<crate::core_ontology::data_sync::EntityPageCursor>,
        bool,
    ),
    String,
> {
    let rows = crate::owl::find_entities_with_property_keyset(
        conn,
        "foundation:syncForAccount",
        account,
        cursor
            .map(|c| crate::owl::EntityPropertyCursor {
                tx: c.tx,
                iri: c.iri.clone(),
            })
            .as_ref(),
        page_size + 1,
    )
    .map_err(|e| e.to_string())?;
    let has_more = rows.len() as i64 > page_size;
    let rows: Vec<_> = rows.into_iter().take(page_size as usize).collect();
    let next_cursor = if has_more {
        rows.last().map(
            |(iri, tx)| crate::core_ontology::data_sync::EntityPageCursor {
                tx: *tx,
                iri: iri.clone(),
            },
        )
    } else {
        None
    };
    Ok((rows, next_cursor, has_more))
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776972972851
// @ac foundation:AcceptanceCriterion_1780781150560
// @ac foundation:AcceptanceCriterion_1780781150596
// @ac foundation:AcceptanceCriterion_1780781150636
pub async fn imap__get_sync_history(
    account_iri: String,
    cursor: Option<crate::core_ontology::data_sync::EntityPageCursor>,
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

            let (rows, next_cursor, has_more) =
                sync_history_rows(conn, &account_iri, cursor.as_ref(), page_size)?;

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

#[cfg(test)]
mod sync_history_cursor_tests {
    use super::sync_history_rows;
    use crate::eavto::{store, Object, Triple};

    #[test]
    fn sync_history_pages_tied_transactions() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let triples: Vec<_> = ["test:A", "test:B", "test:C"]
            .iter()
            .map(|iri| {
                Triple::new(
                    *iri,
                    "foundation:syncForAccount",
                    Object::Iri("test:account".into()),
                )
            })
            .collect();
        store::assert_triples(&mut conn, &triples, "test").unwrap();
        let mut cursor = None;
        let mut all = Vec::new();
        loop {
            let (rows, next, more) =
                sync_history_rows(&conn, "test:account", cursor.as_ref(), 1).unwrap();
            all.extend(rows.into_iter().map(|(iri, _)| iri));
            if !more {
                break;
            }
            cursor = next;
        }
        assert_eq!(all, ["test:A", "test:B", "test:C"]);
    }
}
