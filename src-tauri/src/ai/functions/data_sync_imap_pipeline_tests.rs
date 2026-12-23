//! Synthetic coverage for the production Data Sync item write and IMAP ACK path.
//! This module uses a temporary SQLite database and a local fake IMAP server.

use super::{parse_datasync_upsert_entities, write_datasync_entities, DataSyncEntityWrite};
use crate::data_sync::staging::StructuredEventInput;
use crate::owl::{DbExecutor, Individual, Object};
use std::io::{BufRead, Write};

fn define(conn: &mut crate::eavto::Connection, name: &str, args: serde_json::Value) {
    let result = crate::ai::functions::execute_tool(
        conn,
        &crate::ai::functions::ToolCall {
            name: name.to_string(),
            arguments: args,
        },
        None,
        None,
    );
    assert!(result.success, "{name} failed: {:?}", result.error);
}

async fn temp_executor() -> (tempfile::TempDir, std::path::PathBuf, DbExecutor) {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("datasync-imap-pipeline.db");
    let mut conn = crate::eavto::connection::initialize_db(&path).expect("temporary SQLite");
    crate::owl::seed_icon_library(&mut conn);
    crate::core_ontology::data_sync::sync_schema(&mut conn).expect("Data Sync schema");
    (dir, path.clone(), DbExecutor::new(conn, path))
}

fn fake_imap_server(
    uid_validity: u32,
    reject_store: bool,
) -> (u16, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local fake IMAP server");
    let port = listener.local_addr().expect("read local port").port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept IMAP client");
        stream
            .write_all(b"* OK synthetic IMAP ready\r\n")
            .expect("greet");
        let reader_stream = stream.try_clone().expect("clone stream");
        let mut reader = std::io::BufReader::new(reader_stream);
        let mut commands = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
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

async fn configure_account(executor: &DbExecutor, account_iri: &str, port: u16) {
    let account_iri = account_iri.to_string();
    let credential_iri = format!("{account_iri}_credential");
    executor
        .write(move |conn| {
            if Individual::exists(conn, &account_iri).map_err(|error| error.to_string())? {
                crate::owl::replace_all_property_literals(
                    conn,
                    &account_iri,
                    "foundation:imapPort",
                    &[port.to_string().as_str()],
                    "test",
                )
                .map_err(|error| error.to_string())?;
                return Ok(String::new());
            }
            Individual::new(&account_iri)
                .assert_without_icon(
                    conn,
                    "foundation:IMAPAccount",
                    "Synthetic IMAP account",
                    "test",
                )
                .map_err(|error| error.to_string())?;
            let credential = Individual::new(&credential_iri);
            credential
                .assert_without_icon(
                    conn,
                    "foundation:Credential",
                    "Synthetic credential",
                    "test",
                )
                .map_err(|error| error.to_string())?;
            for (predicate, value) in [
                (
                    "foundation:imapHost",
                    Object::Literal {
                        value: "127.0.0.1".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                (
                    "foundation:imapPort",
                    Object::Literal {
                        value: port.to_string(),
                        datatype: Some("xsd:integer".into()),
                        language: None,
                    },
                ),
                (
                    "foundation:imapUseTLS",
                    Object::Literal {
                        value: "false".into(),
                        datatype: Some("xsd:boolean".into()),
                        language: None,
                    },
                ),
                (
                    "foundation:imapUsername",
                    Object::Literal {
                        value: "synthetic-user".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                (
                    "foundation:imapMonitoredFolders",
                    Object::Literal {
                        value: "INBOX".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                (
                    "foundation:hasCredential",
                    Object::Iri(credential_iri.clone()),
                ),
            ] {
                Individual::new(&account_iri)
                    .add_property(conn, predicate, vec![value], "test")
                    .map_err(|error| error.to_string())?;
            }
            credential
                .add_property(
                    conn,
                    "foundation:credentialValue",
                    vec![Object::Literal {
                        value: "synthetic-password".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "test",
                )
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
        .await
        .expect("write synthetic account");
}

fn define_message_contract(conn: &mut crate::eavto::Connection) {
    for (iri, label, property) in [(
        "test:messageInConversation",
        "Message conversation",
        "foundation:Conversation",
    )] {
        define(
            conn,
            "define_property",
            serde_json::json!({"operations":[{
                "iri": iri, "label": label, "property_type":"object", "range":property,
                "domains":["foundation:Message"]
            }]}),
        );
    }
    define(
        conn,
        "define_property",
        serde_json::json!({"operations":[{
            "iri":"test:messageBody", "label":"Message body", "property_type":"datatype",
            "range":"xsd:string", "domains":["foundation:Message"]
        }]}),
    );
    for (iri, label, props) in [
        (
            "foundation:Conversation",
            "Conversation",
            vec!["foundation:hasStatus"],
        ),
        (
            "foundation:Message",
            "Message",
            vec![
                "foundation:hasStatus",
                "test:messageInConversation",
                "test:messageBody",
            ],
        ),
    ] {
        define(
            conn,
            "define_class",
            serde_json::json!({"operations":[{
                "iri":iri, "label":label, "icon":"chat", "super_classes":["owl:Thing"],
                "add_properties":props, "allowed_statuses":["foundation:Pending"]
            }]}),
        );
    }
}

fn transform_entities() -> Vec<DataSyncEntityWrite> {
    parse_datasync_upsert_entities(&serde_json::json!({
        "data_source_iri":"foundation:DataSource_fixture",
        "raw_record_iri":"foundation:RawDataRecord_fixture",
        "complete_raw":false,
        "entities":[
            {
                "class_iri":"foundation:Conversation",
                "external_id":"imap-conversation:fixture",
                "properties":{"label":"Synthetic conversation","foundation:hasStatus":"foundation:Pending"}
            },
            {
                "class_iri":"foundation:Message",
                "external_id":"imap-message:fixture",
                "properties":{
                    "label":"Synthetic email message",
                    "test:messageBody":"Synthetic body",
                    "test:messageInConversation":{"@entity":{"class_iri":"foundation:Conversation","external_id":"imap-conversation:fixture"}},
                    "foundation:hasStatus":"foundation:Pending"
                }
            }
        ]
    })).expect("valid synthetic transformation request")
}

#[tokio::test]
async fn production_upsert_and_generic_ack_retry_keep_one_durable_result() {
    let (_dir, db_path, mut executor) = temp_executor().await;
    executor
        .write(|conn| {
            define_message_contract(conn);
            Ok(String::new())
        })
        .await
        .expect("define generic Message contracts");

    let account_iri = "foundation:IMAPAccount_datasync_pipeline_fixture";
    let data_source_iri =
        crate::data_sync::integrated_library::ensure_data_source(&executor, "imap", account_iri)
            .await
            .expect("create account-scoped integrated-library DataSource");

    let (failed_port, failed_server) = fake_imap_server(91, true);
    configure_account(&executor, account_iri, failed_port).await;
    let ack = crate::imap::sync_worker::DataSyncImapAckContext {
        account_iri: account_iri.into(),
        folder: "INBOX".into(),
        uid: 41,
        uid_validity: 91,
    };
    let raw_iri = crate::data_sync::staging::stage_structured_event(
        &executor,
        StructuredEventInput {
            data_source_iri: &data_source_iri,
            structured_payload:
                r#"{"message_id":"<synthetic-message@example.test>","body":"Synthetic body"}"#
                    .into(),
            external_id: Some("imap-message:fixture".into()),
            revision: None,
            source_ref: serde_json::to_string(&ack).expect("serialize exact IMAP source context"),
        },
    )
    .await
    .expect("stage one structured RawDataRecord");

    let entities = transform_entities();
    let stored = {
        let source = data_source_iri.clone();
        let raw = raw_iri.clone();
        executor
            .write(move |conn| write_datasync_entities(conn, &source, &raw, &entities, false))
            .await
            .expect("production Data Sync upsert should commit domain entities");
        stored_entities(&executor, &raw_iri).await
    };
    assert_eq!(stored.0.len(), 2, "one Conversation and one Message result");
    assert_eq!(
        stored.1,
        Some(crate::core_ontology::data_sync::STATUS_PENDING.to_string())
    );
    assert_eq!(stored.2, None);

    let failed = crate::data_sync::integrated_library::acknowledge_item(&executor, &raw_iri).await;
    assert!(failed.unwrap_err().contains("mark Seen"));
    let after_failure = stored_entities(&executor, &raw_iri).await;
    assert_eq!(after_failure.0, stored.0);
    assert_eq!(
        after_failure.1.as_deref(),
        Some(crate::core_ontology::data_sync::STATUS_PENDING)
    );
    assert_eq!(
        after_failure.2.as_deref(),
        Some("source_acknowledgement_failed")
    );
    let commands = failed_server.join().expect("join failed fake IMAP server");
    assert!(
        commands
            .iter()
            .any(|command| command.contains("UID STORE 41 +FLAGS")),
        "{commands:?}"
    );

    drop(executor);
    let reopened = crate::owl::Connection::open(&db_path).expect("reopen temporary SQLite");
    executor = DbExecutor::new(reopened, db_path.clone());

    let (retry_port, retry_server) = fake_imap_server(91, false);
    configure_account(&executor, account_iri, retry_port).await;
    let retry_entities = transform_entities();
    let source = data_source_iri.clone();
    let raw = raw_iri.clone();
    let retry_result = executor
        .write(move |conn| write_datasync_entities(conn, &source, &raw, &retry_entities, false))
        .await
        .expect("retry of the production transform should be idempotent");
    let retry_links =
        serde_json::from_str::<Vec<String>>(&retry_result).expect("parse result IRIs");
    assert_eq!(retry_links, stored.0);

    crate::data_sync::integrated_library::acknowledge_item(&executor, &raw_iri)
        .await
        .expect("generic acknowledgement should succeed on retry");
    let commands = retry_server
        .join()
        .expect("join successful fake IMAP server");
    assert!(
        commands
            .iter()
            .any(|command| command.contains("UID STORE 41 +FLAGS")),
        "{commands:?}"
    );

    let final_state = stored_entities(&executor, &raw_iri).await;
    assert_eq!(
        final_state.0, stored.0,
        "retry must not add duplicate result links"
    );
    assert_eq!(
        final_state.1.as_deref(),
        Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)
    );
    assert!(final_state.2.is_none());
}

async fn stored_entities(
    executor: &DbExecutor,
    raw_record_iri: &str,
) -> (Vec<String>, Option<String>, Option<String>) {
    let raw_record_iri = raw_record_iri.to_string();
    executor
        .read(move |conn| {
            let raw = crate::core_ontology::data_sync::inspect_raw_record(conn, &raw_record_iri)?;
            let linked = crate::owl::get_all_iri_properties(
                conn,
                &raw_record_iri,
                "foundation:transformedInto",
            )
            .map_err(|error| error.to_string())?;
            let linked = linked
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            Ok((linked, raw.transform_status, raw.transform_error))
        })
        .await
        .expect("read raw transformation state")
}
