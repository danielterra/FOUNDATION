use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::State;

use crate::eavto::Connection;
use crate::owl::DbExecutor;

const CONNECTION_TIMEOUT_SECS: u64 = 15;
fn imap_data_source_key(input: &ImapDataSourceInput) -> String {
    let host = input.host.trim().trim_end_matches('.').to_ascii_lowercase();
    let username = input.username.trim().to_ascii_lowercase();
    let identity = serde_json::to_vec(&(
        "imap-source-v1",
        host,
        input.port,
        input.use_tls,
        username,
    ))
    .expect("IMAP source identity tuple serializes");
    format!("imap-account-{}", hex::encode(Sha256::digest(identity)))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImapDataSourceInput {
    pub label: String,
    pub host: String,
    pub port: u16,
    pub use_tls: bool,
    pub username: String,
    pub password: String,
    pub sync_interval_minutes: i64,
}

// Reuse a saved credential only for the connection settings stored by its
// DataSource. Changing the endpoint requires a successful password test.
fn existing_test_password(
    conn: &Connection,
    data_source: &str,
    host: &str,
    port: u16,
    use_tls: bool,
    username: &str,
) -> Result<String, String> {
    let config = crate::owl::get_literal_property(conn, data_source, "foundation:integratedLibraryConfig")
        .map_err(|error| error.to_string())?
        .ok_or("Informe a senha da conta IMAP.")?;
    let saved: crate::data_sync::source::ImapDataSourceSettings = serde_json::from_str(&config)
        .map_err(|error| format!("IMAP DataSource config is invalid: {error}"))?;
    if saved.host != host || saved.port != port || saved.use_tls != use_tls || saved.username != username {
        return Err("Informe a senha para testar um servidor ou usuário alterado.".into());
    }
    let credential = crate::owl::get_iri_property(conn, data_source, "foundation:integratedLibraryCredential")
        .map_err(|error| error.to_string())?
        .ok_or("Informe a senha da conta IMAP.")?;
    crate::owl::get_literal_property(conn, &credential, "foundation:credentialValue")
        .map_err(|error| error.to_string())?
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Informe a senha da conta IMAP.".into())
}

fn verification_parts(input: &ImapDataSourceInput, password: &str) -> (serde_json::Value, std::collections::BTreeMap<String, String>) {
    let config = serde_json::to_value(crate::data_sync::source::ImapDataSourceSettings {
        host: input.host.clone(), port: input.port, use_tls: input.use_tls,
        username: input.username.clone(), sync_interval_minutes: input.sync_interval_minutes,
        monitored_folders: Vec::new(),
    }).expect("IMAP settings serialize");
    let credentials = [("foundation:credentialUsername".to_string(), input.username.trim().to_string()),
        ("foundation:credentialValue".to_string(), password.to_string())].into_iter().collect();
    (config, credentials)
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
    data_source_iri: Option<String>,
    provider_config: Option<serde_json::Value>,
    executor: State<'_, DbExecutor>,
    state: State<'_, crate::data_sync::integrated_library::IntegratedLibraryVerificationState>,
) -> Result<crate::commands::SetupEmailTestResult, String> {
    let password = if password.is_empty() {
        let source = data_source_iri.ok_or("Informe a senha da conta IMAP.")?;
        let (host, username) = (host.clone(), username.clone());
        executor
            .read(move |conn| {
                existing_test_password(conn, &source, &host, port, use_tls, &username)
            })
            .await?
    } else {
        password
    };
    let input = ImapDataSourceInput {
        label: username.clone(), host: host.clone(), port, use_tls,
        username: username.clone(), password: String::new(), sync_interval_minutes: 15,
    };
    let source_identity = imap_data_source_key(&input);
    let (default_config, credentials) = verification_parts(&input, &password);
    let config = provider_config.unwrap_or(default_config);
    let settings: crate::data_sync::source::ImapDataSourceSettings = serde_json::from_value(config.clone())
        .map_err(|error| format!("IMAP DataSource config is invalid: {error}"))?;
    if let Some(aliases) = config.get("aliases") {
        if !aliases.as_array().is_some_and(|items| items.iter().all(|alias| {
            alias.as_str().is_some_and(|s| !s.chars().any(char::is_whitespace)
                && s.split_once('@').is_some_and(|(a,b)| !a.is_empty() && !b.is_empty() && !b.contains('@')))
        })) {
            return Err("Confira os endereços adicionais da conta IMAP.".into());
        }
    }
    if settings.host != input.host
        || settings.port != input.port
        || settings.use_tls != input.use_tls
        || settings.username.trim() != input.username.trim()
    {
        return Err("The connection fields do not match the IMAP DataSource configuration".into());
    }
    let config_digest = crate::data_sync::integrated_library::verification_config_digest(
        "imap",
        &source_identity,
        &config,
        "foundation:UsernamePasswordCredential",
        &credentials,
    );
    let connection_username = username.clone();
    let endpoint = tokio::task::spawn_blocking(move || -> Result<String, String> {
        connect_and_login(&host, port, use_tls, &connection_username, &password)?;
        Ok(format!("{}:{}", host, port))
    })
    .await
    .map_err(|e| format!("Task error: {}", e))??;
    let verification_token = state.record_success("imap", &source_identity, &config_digest)?;
    Ok(crate::commands::SetupEmailTestResult {
        message: format!("Connection to {} succeeded.", endpoint),
        verification_token,
        source_key: source_identity,
        verification_digest: config_digest,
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

#[derive(Serialize, Debug, PartialEq)]
pub struct ImapFolder {
    name: String,
    sent: bool,
}

fn selectable_folders(mut response: &[u8]) -> Result<Vec<ImapFolder>, String> {
    use imap_proto::{MailboxDatum, NameAttribute, Response};
    let mut folders = Vec::new();
    while !response.is_empty() {
        let (rest, item) = imap_proto::parser::parse_response(response)
            .map_err(|_| "Invalid IMAP LIST response")?;
        response = rest;
        if let Response::MailboxData(MailboxDatum::List {
            name_attributes,
            name,
            ..
        }) = item
        {
            if !name_attributes.contains(&NameAttribute::NoSelect) {
                folders.push(ImapFolder {
                    name: name.to_string(),
                    sent: name_attributes.contains(&NameAttribute::Sent),
                });
            }
        }
    }
    Ok(folders)
}

fn discover_folders<T: std::io::Read + std::io::Write>(
    session: &mut imap::Session<T>,
) -> Result<Vec<ImapFolder>, String> {
    let capabilities = session.capabilities().map_err(|e| e.to_string())?;
    // RFC 6154 also permits special-use attributes on a plain LIST.
    if capabilities.has_str("SPECIAL-USE") {
        match session.run_command_and_read_response(r#"LIST "" "*" RETURN (SPECIAL-USE)"#) {
            Ok(data) => return selectable_folders(&data),
            Err(imap::error::Error::No(_) | imap::error::Error::Bad(_)) => (),
            Err(_) => return Err("IMAP folder discovery failed".into()),
        }
    }
    let data = session
        .run_command_and_read_response(r#"LIST "" "*""#)
        .map_err(|e| e.to_string())?;
    selectable_folders(&data)
}

#[test]
fn imap_special_use_is_a_hint_not_a_folder_name_or_an_automatic_subscription() {
    let folders = selectable_folders(b"* LIST (\\Noselect) \"/\" Archive\r\n* LIST (\\Sent) \"/\" \"Correio/Saida\"\r\n* LIST () \"/\" Sent\r\n").unwrap();
    assert_eq!(
        folders,
        [
            ImapFolder {
                name: "Correio/Saida".into(),
                sent: true
            },
            ImapFolder {
                name: "Sent".into(),
                sent: false
            },
        ]
    );
}

pub fn list_imap_folders(
    host: &str,
    port: u16,
    use_tls: bool,
    username: &str,
    password: &str,
) -> Result<Vec<ImapFolder>, String> {
    let addr = (host, port);
    let timeout = std::time::Duration::from_secs(CONNECTION_TIMEOUT_SECS);

    let names = if use_tls {
        let tcp = std::net::TcpStream::connect(addr).map_err(|e| format!("TCP: {}", e))?;
        tcp.set_read_timeout(Some(timeout)).ok();
        tcp.set_write_timeout(Some(timeout)).ok();
        let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
        let tls_stream = tls.connect(host, tcp).map_err(|e| format!("TLS: {}", e))?;
        let mut client = imap::Client::new(tls_stream);
        client.read_greeting().map_err(|e| e.to_string())?;
        let mut session = client
            .login(username, password)
            .map_err(|(e, _)| format!("login: {}", e))?;
        let names = discover_folders(&mut session)?;
        session.logout().ok();
        names
    } else {
        let stream = std::net::TcpStream::connect(addr).map_err(|e| format!("TCP: {}", e))?;
        stream.set_read_timeout(Some(timeout)).ok();
        stream.set_write_timeout(Some(timeout)).ok();
        let mut client = imap::Client::new(stream);
        client.read_greeting().map_err(|e| e.to_string())?;
        let mut session = client
            .login(username, password)
            .map_err(|(e, _)| format!("login: {}", e))?;
        let names = discover_folders(&mut session)?;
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
    data_source_iri: Option<String>,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<ImapFolder>, String> {
    let password = if password.is_empty() {
        let source = data_source_iri.ok_or("Informe a senha da conta IMAP.")?;
        let (host, username) = (host.clone(), username.clone());
        executor
            .read(move |conn| {
                existing_test_password(conn, &source, &host, port, use_tls, &username)
            })
            .await?
    } else {
        password
    };
    tokio::task::spawn_blocking(move || -> Result<Vec<ImapFolder>, String> {
        let folders = list_imap_folders(&host, port, use_tls, &username, &password)?;
        Ok(folders)
    })
    .await
    .map_err(|e| format!("Task error: {}", e))?
}
