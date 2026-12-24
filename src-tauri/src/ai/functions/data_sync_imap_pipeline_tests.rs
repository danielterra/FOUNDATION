//! Synthetic coverage for the production Data Sync item write and IMAP ACK path.
//! This module uses a temporary SQLite database and a local fake IMAP server.

use super::{parse_datasync_upsert_entities, write_datasync_entities, DataSyncEntityWrite};
use crate::data_sync::staging::StructuredEventInput;
use crate::owl::{DbExecutor, Individual};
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

async fn configure_data_source(
    executor: &DbExecutor,
    source_account_identifier: &str,
    port: u16,
) -> String {
    let data_source_iri = crate::data_sync::integrated_library::ensure_data_source_with_transform(
        executor,
        "imap",
        source_account_identifier,
        Some(crate::data_sync::integrated_library::IntegratedTransformConfig {
            automation_iri: "foundation:Automation_1797789106594".into(),
            trigger_mode: crate::data_sync::integrated_library::TRANSFORM_TRIGGER_AFTER_EVENT
                .into(),
        }),
    )
    .await
    .expect("create account-scoped IMAP DataSource");
    let credential_iri = format!("{data_source_iri}_credential");
    let credential_for_write = credential_iri.clone();
    executor
        .write(move |conn| {
            let credential = Individual::new(&credential_for_write);
            if !Individual::exists(conn, &credential_for_write)
                .map_err(|error| error.to_string())?
            {
                credential
                    .assert_without_icon(
                        conn,
                        "foundation:UsernamePasswordCredential",
                        "Synthetic credential",
                        "test",
                    )
                    .map_err(|error| error.to_string())?;
            }
            crate::owl::replace_all_property_literals(
                conn,
                &credential_for_write,
                "foundation:credentialValue",
                &["synthetic-password"],
                "test",
            )
            .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
        .await
        .expect("write synthetic DataSource");
    let settings = crate::data_sync::source::ImapDataSourceSettings {
        host: "127.0.0.1".into(),
        port,
        use_tls: false,
        username: "synthetic-user".into(),
        sync_interval_minutes: 1,
        monitored_folders: vec!["INBOX".into()],
    };
    crate::data_sync::integrated_library::set_data_source_settings(
        executor,
        &data_source_iri,
        "imap",
        serde_json::to_string(&settings).expect("serialize IMAP DataSource settings"),
        credential_iri,
    )
    .await
    .expect("write the DataSource-owned IMAP settings and credential reference");
    data_source_iri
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

    let source_account_identifier = "synthetic-imap-account-datasync-pipeline";

    let (failed_port, failed_server) = fake_imap_server(91, true);
    let data_source_iri =
        configure_data_source(&executor, source_account_identifier, failed_port).await;
    let ack = crate::imap::sync_worker::DataSyncImapAckContext {
        account_iri: source_account_identifier.into(),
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
    let retry_data_source_iri =
        configure_data_source(&executor, source_account_identifier, retry_port).await;
    assert_eq!(retry_data_source_iri, data_source_iri);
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

#[tokio::test]
async fn packaged_imap_code_task_creates_shared_conversation_and_message() {
    use crate::process_automation::code_task::{json_value_to_dynamic, register_rhai_json_helpers};
    let (_dir, _path, executor) = temp_executor().await;
    executor.write(|conn| {
        crate::owl::assert_raw_triples_with_tx(conn, &[
            crate::owl::Triple::new("foundation:ThisUser", "rdf:type", crate::owl::Object::Iri("foundation:Person".into())),
        ], "test").map_err(|e| e.to_string())?;
        crate::core_ontology::semantic_catalog::sync_schema(conn)?;
        crate::core_ontology::semantic_catalog::sync(conn).map_err(|e| e.to_string())?;
        crate::core_ontology::shared_conversation::sync_schema(conn)?;
        Ok(String::new())
    }).await.expect("install shared conversation schema");
    let source = configure_data_source(&executor, "synthetic-script-account", 1).await;
    let payload = serde_json::json!({
        "message_id": "<fixture@example.test>", "conversation_key": "fixture",
        "from": "sender@example.test", "to": ["synthetic-user", "recipient@example.test"],
        "subject": "Fixture", "body": "Hello", "body_html": "<p>Hello</p>",
        "date": "2026-12-24T12:00:00Z", "attachments": [], "in_reply_to": ["unknown@example.test"]
    }).to_string();
    let raw = crate::data_sync::staging::stage_structured_event(&executor, StructuredEventInput {
        data_source_iri: &source, structured_payload: payload,
        external_id: Some("fixture".into()), revision: None, source_ref: "fixture".into(),
    }).await.expect("stage fixture");
    let runtime = tokio::runtime::Handle::current();
    let executor_for_script = executor.clone();
    let raw_for_script = raw.clone();
    tokio::task::spawn_blocking(move || {
        let conn = runtime.block_on(executor_for_script.read({
            let raw = raw_for_script.clone();
            move |conn| crate::owl::get_literal_property(conn, "foundation:automation_CodeTask_1797970164301", "foundation:script")
                .map_err(|e| e.to_string())?.ok_or_else(|| format!("Missing script for {raw}"))
        })).expect("read packaged CodeTask");
        let mut engine = rhai::Engine::new();
        register_rhai_json_helpers(&mut engine);
        engine.register_fn("parse_json", |value: rhai::ImmutableString| {
            json_value_to_dynamic(serde_json::from_str(value.as_str()).unwrap_or_default())
        });
        let raw_ctx = raw_for_script.clone();
        engine.register_fn("ctx_get", move |key: rhai::ImmutableString| {
            if key == "inputIRIs" { raw_ctx.clone() } else { "foundation:fixture-control".into() }
        });
        let db = executor_for_script.clone();
        let rt = runtime.clone();
        engine.register_fn("owl_get_one", move |iri: rhai::ImmutableString, prop: rhai::ImmutableString| {
            let (iri, prop) = (iri.to_string(), prop.to_string());
            rt.block_on(db.read(move |conn| {
                let value = crate::owl::get_literal_property(conn, &iri, &prop).map_err(|e| e.to_string())?;
                if value.is_some() { Ok(value.unwrap()) }
                else { Ok(crate::owl::get_iri_property(conn, &iri, &prop).map_err(|e| e.to_string())?.unwrap_or_default()) }
            })).unwrap_or_default()
        });
        let db = executor_for_script.clone();
        let rt = runtime.clone();
        engine.register_fn("owl_set_property", move |iri: rhai::ImmutableString, prop: rhai::ImmutableString, value: rhai::ImmutableString| {
            let (iri, prop, value) = (iri.to_string(), prop.to_string(), value.to_string());
            let result = rt.block_on(db.write(move |conn| {
                crate::owl::replace_all_property_literals(conn, &iri, &prop, &[&value], "test").map_err(|e| e.to_string())?;
                Ok(String::new())
            }));
            serde_json::json!({"success": result.is_ok()}).to_string()
        });
        engine.register_fn("datasync_entity_iri", |ns: rhai::ImmutableString, class: rhai::ImmutableString, id: rhai::ImmutableString| {
            crate::core_ontology::data_sync::build_deterministic_iri(ns.as_str(), class.as_str(), id.as_str())
        });
        let db = executor_for_script.clone();
        engine.register_fn("mcp", move |tool: rhai::ImmutableString, args: rhai::ImmutableString| {
            let args: serde_json::Value = serde_json::from_str(args.as_str()).unwrap();
            let tool = tool.to_string();
            let result = runtime.block_on(db.write(move |conn| {
                let result = match tool.as_str() {
                    "datasync_lookup_sync_target" => super::datasync_lookup_sync_target(conn, &args),
                    "datasync_upsert_item" => {
                        let entities = parse_datasync_upsert_entities(&args)?;
                        let written = write_datasync_entities(conn, args["data_source_iri"].as_str().unwrap(), args["raw_record_iri"].as_str().unwrap(), &entities, false);
                        super::tool_result(written.map(|_| serde_json::json!({"written": true})))
                    }
                    _ => return Err(format!("Unexpected tool {tool}")),
                };
                Ok(serde_json::json!({"success": result.success, "result": result.result, "error": result.error}).to_string())
            }));
            result.expect("execute Data Sync tool")
        });
        engine.eval::<String>(&conn).expect("execute packaged IMAP CodeTask");
    }).await.expect("join CodeTask");
    let (links, status, _) = stored_entities(&executor, &raw).await;
    assert!(links.iter().any(|iri| iri.contains("Message")));
    assert!(links.iter().any(|iri| iri.contains("Conversation")));
    assert!(links.iter().any(|iri| iri.contains("ConversationThread")));
    assert_eq!(status.as_deref(), Some("foundation:Pending"));
    let message = links.iter().find(|iri| iri.contains("Message")).unwrap().clone();
    let (receivers, html, thread, reply) = executor.read(move |conn| {
        Ok((
            crate::owl::get_all_iri_properties(conn, &message, "foundation:receiver").map_err(|e| e.to_string())?,
            crate::owl::get_literal_property(conn, &message, "foundation:messageHtmlContent").map_err(|e| e.to_string())?,
            crate::owl::get_iri_property(conn, &message, "foundation:messageThread").map_err(|e| e.to_string())?,
            crate::owl::get_iri_property(conn, &message, "foundation:inReplyToMessage").map_err(|e| e.to_string())?,
        ))
    }).await.unwrap();
    assert_eq!(receivers.len(), 2);
    assert_eq!(html.as_deref(), Some("<p>Hello</p>"));
    assert!(thread.is_some());
    assert!(reply.is_none(), "An unknown reply target must not be guessed");
}
