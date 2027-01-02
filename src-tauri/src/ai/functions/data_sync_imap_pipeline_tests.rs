//! Synthetic coverage for the production Data Sync item write and IMAP ACK path.
//! This module uses a temporary SQLite database without an IMAP connection.

use super::{parse_datasync_upsert_entities, write_datasync_entities, DataSyncEntityWrite};
use crate::data_sync::staging::StructuredEventInput;
use crate::owl::{DbExecutor, Individual};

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

    let failed_port = 1;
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
            external_id: Some(format!("imap:{source_account_identifier}:INBOX:91:41")),
            revision: None,
            source_ref: serde_json::to_string(&crate::imap::sync_worker::DataSyncImapAckContext { uid: 40, ..ack.clone() }).unwrap(),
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
    assert!(failed.unwrap_err().contains("occurrence"));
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
    drop(executor);
    let reopened = crate::owl::Connection::open(&db_path).expect("reopen temporary SQLite");
    executor = DbExecutor::new(reopened, db_path.clone());

    let raw = raw_iri.clone();
    executor.write(move |conn| {
        let reference = serde_json::to_string(&ack).unwrap();
        crate::owl::replace_all_property_literals(conn, &raw, "foundation:rawSourceRef", &[&reference], "test")
            .map_err(|e|e.to_string())?;
        Ok(String::new())
    }).await.unwrap();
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
    let (_dir, _path, executor) = temp_executor().await;
    executor
        .write(|conn| {
            crate::owl::assert_raw_triples_with_tx(
                conn,
                &[crate::owl::Triple::new(
                    "foundation:ThisUser",
                    "rdf:type",
                    crate::owl::Object::Iri("foundation:Person".into()),
                )],
                "test",
            )
            .map_err(|e| e.to_string())?;
            crate::core_ontology::semantic_catalog::sync_schema(conn)?;
            // An upgraded installation already has its editable feature template.
            // Seed that unrelated spec, then install the real active catalog and
            // the same conversation schema and CodeTask as the production setup.
            Individual::new("foundation:JsonRenderSpec_SoftwareFeature")
                .assert_without_icon(conn, "foundation:JsonRenderSpec", "Fixture feature", "test")
                .map_err(|e| e.to_string())?;
            crate::core_ontology::semantic_catalog::sync(conn).map_err(|e| e.to_string())?;
            crate::core_ontology::shared_conversation::sync_schema(conn)?;
            // This optional Message -> Message property exists in the installed
            // ontology and is absent from older base snapshots.
            crate::owl::Property::new("foundation:inReplyToMessage")
                .assert(
                    conn,
                    crate::owl::PropertyType::ObjectProperty,
                    "In Reply To Message",
                    None,
                    &["foundation:Message"],
                    Some("foundation:Message"),
                    None,
                    "test",
                )
                .map_err(|e| e.to_string())?;
            crate::core_ontology::imap_transform_contract::sync(conn)?;
            Ok(String::new())
        })
        .await
        .expect("install shared conversation schema");
    let source = configure_data_source(&executor, "synthetic-script-account", 1).await;
    let account = source.clone();
    executor
        .write(move |conn| {
            let cfg = crate::owl::get_literal_property(
                conn,
                &account,
                "foundation:integratedLibraryConfig",
            )
            .unwrap()
            .unwrap();
            let mut cfg: serde_json::Value = serde_json::from_str(&cfg).unwrap();
            cfg["aliases"] = serde_json::json!([" mine@example.test "]);
            crate::owl::replace_all_property_literals(
                conn,
                &account,
                "foundation:integratedLibraryConfig",
                &[&cfg.to_string()],
                "test",
            )
            .map_err(|e| e.to_string())?;
            Ok(String::new())
        })
        .await
        .unwrap();
    let payload = serde_json::json!({
        "canonical_message_id": "object:obj10", "message_id": "fixture@example.test", "conversation_key": "fixture",
        "from": "sender@example.test", "to": ["synthetic-user", "mine@example.test", "recipient@example.test"],
        "subject": "Fixture", "body": "Hello", "body_html": "<p>Hello</p>",
        "date": "2026-12-24T12:00:00Z", "attachments": [], "in_reply_to": ["unknown@example.test"]
    }).to_string();
    let mut captured = Vec::new();
    let followup = payload
        .replace("sender@example.test", "mine@example.test")
        .replace("obj10", "obj11")
        .replace("fixture@", "followup@")
        .replace("unknown@", "fixture@");
    for (folder, uid, body) in [
        ("INBOX", 1, payload.clone()),
        ("Outbox", 2, payload.clone()),
        ("Outbox", 3, followup.clone()),
        (
            "INBOX",
            4,
            payload
                .replace("obj10", "obj12")
                .replace("Hello", "Different"),
        ),
        (
            "Outbox",
            5,
            followup
                .replace("obj11", "obj13")
                .replace("followup@", "another@"),
        ),
    ] {
        let ack = crate::imap::sync_worker::DataSyncImapAckContext {
            account_iri: "synthetic-script-account".into(),
            folder: folder.into(),
            uid,
            uid_validity: 99,
        };
        let raw = crate::data_sync::staging::stage_structured_event(
            &executor,
            StructuredEventInput {
                data_source_iri: &source,
                structured_payload: body,
                external_id: Some(format!("imap:synthetic-script-account:{folder}:99:{uid}")),
                revision: None,
                source_ref: serde_json::to_string(&ack).unwrap(),
            },
        )
        .await
        .expect("stage fixture");
        run_imap_transform(&executor, &raw).await;
        crate::data_sync::integrated_library::acknowledge_item(&executor, &raw)
            .await
            .unwrap();
        let (links, status, _) = stored_entities(&executor, &raw).await;
        assert_eq!(
            status.as_deref(),
            Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)
        );
        let msg = links
            .iter()
            .find(|iri| iri.contains("Message"))
            .unwrap()
            .clone();
        let key = msg.clone();
        let sender = executor
            .read(move |conn| {
                crate::owl::get_iri_property(conn, &key, "foundation:sender")
                    .map_err(|e| e.to_string())
            })
            .await
            .unwrap();
        assert_eq!(
            sender.as_deref() == Some("foundation:ThisUser"),
            matches!(uid, 3 | 5)
        );
        captured.push((raw, msg));
    }
    assert_ne!(captured[0].0, captured[1].0);
    assert_eq!(captured[0].1, captured[1].1);
    assert_ne!(captured[0].1, captured[2].1);
    let reply_key = captured[2].1.clone();
    let target = executor
        .read(move |conn| {
            crate::owl::get_iri_property(conn, &reply_key, "foundation:inReplyToMessage")
                .map_err(|e| e.to_string())
        })
        .await
        .unwrap();
    assert_eq!(target.as_deref(), Some(captured[0].1.as_str()));
    assert_ne!(
        captured[0].1, captured[3].1,
        "a conflicting ID cannot merge two different items"
    );
    let ambiguous = captured[4].1.clone();
    let target = executor
        .read(move |conn| {
            crate::owl::get_iri_property(conn, &ambiguous, "foundation:inReplyToMessage")
                .map_err(|e| e.to_string())
        })
        .await
        .unwrap();
    assert!(target.is_none(), "ambiguous parent must not be guessed");
    let raw = captured[0].0.clone();
    let (links, status, _) = stored_entities(&executor, &raw).await;
    assert!(links.iter().any(|iri| iri.contains("Message")));
    assert!(links.iter().any(|iri| iri.contains("Conversation")));
    assert!(links.iter().any(|iri| iri.contains("ConversationThread")));
    assert_eq!(
        status.as_deref(),
        Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED)
    );
    let message = links
        .iter()
        .find(|iri| iri.contains("Message"))
        .unwrap()
        .clone();
    let (receivers, html, thread, reply) = executor
        .read(move |conn| {
            Ok((
                crate::owl::get_all_iri_properties(conn, &message, "foundation:receiver")
                    .map_err(|e| e.to_string())?,
                crate::owl::get_literal_property(conn, &message, "foundation:messageHtmlContent")
                    .map_err(|e| e.to_string())?,
                crate::owl::get_iri_property(conn, &message, "foundation:messageThread")
                    .map_err(|e| e.to_string())?,
                crate::owl::get_iri_property(conn, &message, "foundation:inReplyToMessage")
                    .map_err(|e| e.to_string())?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(receivers.len(), 2);
    assert_eq!(html.as_deref(), Some("<p>Hello</p>"));
    assert!(thread.is_some());
    assert!(
        reply.is_none(),
        "An unknown reply target must not be guessed"
    );

    // Exercise the historical adapter and the packaged transform on the same
    // synthetic DataSource, then replay the page after both records complete.
    let source_for_config = source.clone();
    let config_before = executor.read(move |conn| {
        Ok((
            crate::owl::get_literal_property(conn, &source_for_config, "foundation:integratedLibraryConfig").map_err(|e| e.to_string())?,
            crate::owl::get_iri_property(conn, &source_for_config, "foundation:integratedLibraryCredential").map_err(|e| e.to_string())?,
            crate::owl::get_literal_property(conn, &source_for_config, "foundation:sourceAccountIdentifier").map_err(|e| e.to_string())?,
        ))
    }).await.unwrap();
    assert_eq!(crate::imap::sync_worker::capture_history_transform_fixture(
        &executor, &source, "synthetic-script-account",
    ).await.unwrap(), 2);
    let source_for_read = source.clone();
    let (historical_raw, errors) = executor.read(move |conn| {
        crate::core_ontology::data_sync::list_eligible_raw_iris(
            conn, &source_for_read, 100, chrono::Utc::now(), &std::collections::HashSet::new(),
        )
    }).await.unwrap();
    assert!(errors.is_empty());
    assert_eq!(historical_raw.len(), 2);
    let mut historical_links = Vec::new();
    for raw in &historical_raw {
        run_imap_transform(&executor, raw).await;
        crate::data_sync::integrated_library::acknowledge_item(&executor, raw).await.unwrap();
        let (links, status, _) = stored_entities(&executor, raw).await;
        assert_eq!(status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
        assert!(links.iter().any(|iri| iri.contains("Message")));
        assert!(links.iter().any(|iri| iri.contains("Conversation")));
        historical_links.push(links);
    }
    assert_eq!(crate::imap::sync_worker::capture_history_transform_fixture(
        &executor, &source, "synthetic-script-account",
    ).await.unwrap(), 2);
    for (raw, expected) in historical_raw.iter().zip(historical_links) {
        let (links, status, _) = stored_entities(&executor, raw).await;
        assert_eq!(links, expected);
        assert_eq!(status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
    }
    let source_for_config = source.clone();
    let config_after = executor.read(move |conn| {
        Ok((
            crate::owl::get_literal_property(conn, &source_for_config, "foundation:integratedLibraryConfig").map_err(|e| e.to_string())?,
            crate::owl::get_iri_property(conn, &source_for_config, "foundation:integratedLibraryCredential").map_err(|e| e.to_string())?,
            crate::owl::get_literal_property(conn, &source_for_config, "foundation:sourceAccountIdentifier").map_err(|e| e.to_string())?,
        ))
    }).await.unwrap();
    assert_eq!(config_after, config_before);
}

#[tokio::test]
async fn qa_control_eight_history_one_live_four_reopens_one_conversation() {
    let (_dir, path, mut executor) = temp_executor().await;
    executor.write(|conn| {
        crate::owl::assert_raw_triples_with_tx(conn, &[crate::owl::Triple::new(
            "foundation:ThisUser", "rdf:type", crate::owl::Object::Iri("foundation:Person".into()),
        )], "test").map_err(|e| e.to_string())?;
        crate::core_ontology::semantic_catalog::sync_schema(conn)?;
        Individual::new("foundation:JsonRenderSpec_SoftwareFeature")
            .assert_without_icon(conn, "foundation:JsonRenderSpec", "Fixture feature", "test")
            .map_err(|e| e.to_string())?;
        crate::core_ontology::semantic_catalog::sync(conn).map_err(|e| e.to_string())?;
        crate::core_ontology::shared_conversation::sync_schema(conn)?;
        crate::core_ontology::imap_transform_contract::sync(conn)?;
        Ok(String::new())
    }).await.unwrap();
    let account = "synthetic-qa-control";
    let source = configure_data_source(&executor, account, 1).await;
    let source_for_config = source.clone();
    executor.write(move |conn| {
        let value = crate::owl::get_literal_property(conn, &source_for_config, "foundation:integratedLibraryConfig")
            .map_err(|e| e.to_string())?.ok_or("missing config")?;
        let mut config: serde_json::Value = serde_json::from_str(&value).map_err(|e| e.to_string())?;
        config["username"] = "user@example.test".into();
        crate::owl::replace_all_property_literals(conn, &source_for_config,
            "foundation:integratedLibraryConfig", &[&config.to_string()], "test").map_err(|e| e.to_string())?;
        Ok(String::new())
    }).await.unwrap();
    assert_eq!(crate::imap::sync_worker::qa_control_capture(&executor, &source, account, 8, None).await.unwrap(), 0);
    for page in 0..4 {
        assert_eq!(crate::imap::sync_worker::qa_control_capture(
            &executor, &source, account, 8, Some(&format!("control-{page}")),
        ).await.unwrap(), 2);
        drop(executor);
        executor = DbExecutor::new(crate::owl::Connection::open(&path).unwrap(), path.clone());
    }
    assert_eq!(crate::imap::sync_worker::qa_control_capture(&executor, &source, account, 9, None).await.unwrap(), 1);
    let source_for_read = source.clone();
    let (raw, errors) = executor.read(move |conn| crate::core_ontology::data_sync::list_eligible_raw_iris(
        conn, &source_for_read, 100, chrono::Utc::now(), &std::collections::HashSet::new(),
    )).await.unwrap();
    assert!(errors.is_empty());
    assert_eq!(raw.len(), 9);
    let mut messages = std::collections::HashSet::new();
    let mut conversations = std::collections::HashSet::new();
    for iri in &raw {
        run_imap_transform(&executor, iri).await;
        crate::data_sync::integrated_library::acknowledge_item(&executor, iri).await.unwrap();
        let (links, status, _) = stored_entities(&executor, iri).await;
        assert_eq!(status.as_deref(), Some(crate::core_ontology::data_sync::STATUS_TRANSFORMED));
        let classes = executor.read(move |conn| {
            let mut result = Vec::new();
            for iri in links {
                if crate::owl::is_instance_of(conn, &iri, "foundation:Message") { result.push(("message", iri)); }
                else if crate::owl::is_instance_of(conn, &iri, "foundation:Conversation") { result.push(("conversation", iri)); }
            }
            Ok(result)
        }).await.unwrap();
        for (class, iri) in classes {
            if class == "message" { messages.insert(iri); } else { conversations.insert(iri); }
        }
    }
    assert_eq!(messages.len(), 9);
    assert_eq!(conversations.len(), 1);
    assert_eq!(crate::imap::sync_worker::qa_control_capture(
        &executor, &source, account, 9, Some("control-3"),
    ).await.unwrap(), 2);
    let source_for_read = source.clone();
    let (pending, errors) = executor.read(move |conn| crate::core_ontology::data_sync::list_eligible_raw_iris(
        conn, &source_for_read, 100, chrono::Utc::now(), &std::collections::HashSet::new(),
    )).await.unwrap();
    assert!(errors.is_empty());
    assert!(pending.is_empty());
    println!("QA control: 8 historical + 1 live, 9 messages, 1 conversation, 4 database reopens, no extra RAW on replay");
}

async fn run_imap_transform(executor: &DbExecutor, raw: &str) {
    use crate::process_automation::code_task::{json_value_to_dynamic, register_rhai_json_helpers};
    let runtime = tokio::runtime::Handle::current();
    let executor_for_script = executor.clone();
    let raw_for_script = raw.to_owned();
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
}
