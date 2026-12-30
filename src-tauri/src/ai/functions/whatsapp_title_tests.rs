use super::*;
const GROUP: &str = "12345-67890@g.us";
fn message(source: &str, group: &str, label: &str) -> DataSyncEntityWrite {
    parse_datasync_entity_write(&serde_json::json!({
        "class_iri":"foundation:Conversation",
        "external_id":format!("conversation|{}|{group}",crate::files::sha256_hex(source.as_bytes())),
        "properties":{"label":label,"foundation:hasStatus":"foundation:Status_1773183515321"}
    })).unwrap()
}
fn upsert(conn: &mut Connection, source: &str, raw: &str, entity: DataSyncEntityWrite) -> String {
    let ids: Vec<String> =
        serde_json::from_str(&write_datasync_entities(conn, source, raw, &[entity], true).unwrap())
            .unwrap();
    ids[0].clone()
}
fn labels(conn: &Connection, id: &str) -> Vec<String> {
    crate::owl::query_by_entity_predicate(conn, id, "rdfs:label")
        .unwrap()
        .triples
        .into_iter()
        .filter_map(|t| t.object.as_literal())
        .collect()
}
#[test]
fn whatsapp_title_untitled_message_cannot_replace_official_label() {
    let (mut conn, source, raw) = setup();
    configure_direct_conversation_resolution(&mut conn);
    let target = upsert(
        &mut conn,
        source,
        raw,
        message(source, GROUP, "Clube de leitura"),
    );
    let next = "foundation:RawDataRecord_next";
    add_guard_raw(&mut conn, source, next);
    crate::owl::replace_all_property_literals(
        &mut conn,
        next,
        "foundation:rawSourceRef",
        &["whatsapp-live"],
        "fixture",
    )
    .unwrap();
    let same = upsert(
        &mut conn,
        source,
        next,
        message(source, GROUP, "Grupo do WhatsApp"),
    );
    assert_eq!(target, same);
    assert_eq!(labels(&conn, &same), ["Clube de leitura"]);
}

use crate::core_ontology::data_sync as sync;
use crate::data_sync::staging::{self, StructuredEventInput};
use crate::owl::{self, DbExecutor};
use serde_json::json;
use whatsapp_titles::{capture, recover, Origin};

fn external(source: &str) -> String {
    message(source, GROUP, "").external_id
}

async fn fixture() -> (tempfile::TempDir, DbExecutor, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("whatsapp-titles.db");
    let mut conn = crate::eavto::connection::initialize_db(&path).unwrap();
    owl::seed_icon_library(&mut conn);
    sync::sync_schema(&mut conn).unwrap();
    owl::assert_raw_triples_with_tx(
        &mut conn,
        &[owl::Triple::new(
            "foundation:ThisUser",
            "rdf:type",
            Object::Iri("foundation:Person".into()),
        )],
        "fixture",
    )
    .unwrap();
    crate::core_ontology::semantic_catalog::sync_schema(&mut conn).unwrap();
    Individual::new("foundation:JsonRenderSpec_SoftwareFeature")
        .assert_without_icon(
            &mut conn,
            "foundation:JsonRenderSpec",
            "Fixture feature",
            "test",
        )
        .unwrap();
    crate::core_ontology::semantic_catalog::sync(&mut conn).unwrap();
    crate::core_ontology::shared_conversation::sync_schema(&mut conn).unwrap();
    // Evolve an older base snapshot to the installed DataSync contract.
    for (iri, kind, domain, range) in [
        (
            "foundation:messageScope",
            owl::PropertyType::DatatypeProperty,
            "foundation:Message",
            "xsd:string",
        ),
        (
            "foundation:syncLastAppliedRawRecord",
            owl::PropertyType::ObjectProperty,
            "foundation:SyncRecord",
            "foundation:RawDataRecord",
        ),
    ] {
        if owl::Property::get(&conn, iri).unwrap().is_none() {
            owl::Property::new(iri)
                .assert(
                    &mut conn,
                    kind,
                    iri,
                    None,
                    &[domain],
                    Some(range),
                    None,
                    "fixture",
                )
                .unwrap();
        }
    }
    let db = DbExecutor::new(conn, path);
    let source =
        crate::data_sync::integrated_library::ensure_data_source(&db, "whatsapp", "synthetic-a")
            .await
            .unwrap();
    (dir, db, source)
}
async fn stage(db: &DbExecutor, ds: &str, id: &str, kind: &str, payload: Value) -> String {
    staging::stage_structured_event(
        db,
        StructuredEventInput {
            data_source_iri: ds,
            structured_payload: payload.to_string(),
            external_id: Some(id.into()),
            revision: None,
            source_ref: kind.into(),
        },
    )
    .await
    .unwrap()
}
async fn snapshot(db: &DbExecutor, ds: &str, expected: &str) -> (String, Vec<String>, Vec<String>) {
    let ds = ds.to_owned();
    let name = expected.to_owned();
    db.read(move |conn| {
        let target = sync::lookup_sync_record_target(conn, &ds, &external(&ds))?.unwrap();
        assert_eq!(labels(conn, &target), [name]);
        let participants =
            owl::get_all_iri_properties(conn, &target, "foundation:hasParticipant").unwrap();
        let messages = owl::get_backlinks_page(
            conn,
            &target,
            "foundation:partOfConversation",
            Some("foundation:Message"),
            None,
            10,
            owl::current_snapshot_tx(conn).unwrap(),
        )?
        .into_iter()
        .map(|v| v.0)
        .collect();
        Ok((target, participants, messages))
    })
    .await
    .unwrap()
}

// Run the actual group CodeTask with only the normalized control injected.
// No outbound tools or fixture-specific implementation of DataSync writes.
async fn materialize(
    db: &DbExecutor,
    ds: &str,
    iri: &str,
    kind: &str,
    event: &str,
    script: &'static str,
) {
    use crate::process_automation::code_task::{json_value_to_dynamic, register_rhai_json_helpers};
    let meta=json!({"raw":iri,"source":ds,"source_ref":kind,"kind":"text","chat":GROUP,
        "event_id":event,"from_me":false,"sender":"111@s.whatsapp.net","timestamp":1700000123,"is_status":false}).to_string();
    let rt = tokio::runtime::Handle::current();
    let db = db.clone();
    let returned = tokio::task::spawn_blocking(move || {
        let mut engine = rhai::Engine::new();
        register_rhai_json_helpers(&mut engine);
        engine.register_fn(
            "sha256_hex",
            crate::process_automation::code_task::rhai_sha256_hex,
        );
        engine.register_fn("parse_json", |s: rhai::ImmutableString| {
            json_value_to_dynamic(serde_json::from_str(s.as_str()).unwrap())
        });
        engine.register_fn("ctx_get", |_: rhai::ImmutableString| "fixture".to_string());
        engine.register_fn(
            "owl_get_one",
            move |_: rhai::ImmutableString, _: rhai::ImmutableString| meta.clone(),
        );
        engine.register_fn(
            "mcp",
            move |tool: rhai::ImmutableString, args: rhai::ImmutableString| {
                let tool = tool.to_string();
                let args: Value = serde_json::from_str(&args).unwrap();
                rt.block_on(db.write(move |conn| {
                    if tool == "datasync_inspect_raw" {
                        let raw = datasync_inspect_raw(conn, &args);
                        return Ok(json!({"success":raw.success,"result":raw.result}).to_string());
                    }
                    assert_eq!(tool, "datasync_upsert_item");
                    let entities = parse_datasync_upsert_entities(&args)?;
                    let group = entities
                        .iter()
                        .find(|e| e.class_iri == "foundation:Conversation")
                        .unwrap();
                    assert!(group.properties.get("label").is_none());
                    write_datasync_entities(
                        conn,
                        args["data_source_iri"].as_str().unwrap(),
                        args["raw_record_iri"].as_str().unwrap(),
                        &entities,
                        true,
                    )?;
                    Ok(json!({"success":true}).to_string())
                }))
                .unwrap()
            },
        );
        engine.eval::<String>(script).unwrap()
    })
    .await
    .unwrap();
    assert_eq!(returned, iri)
}
const SCRIPT: &str = include_str!("../../core_ontology/contracts/whatsapp_transform_v2.rhai");
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whatsapp_title_official_roundtrip() {
    let (_dir, db, ds) = fixture().await;
    let old=stage(&db,&ds,"m1","whatsapp-history-message",json!({
        "kind":"history_message","conversation":{"id":GROUP,"name":"Clube de leitura"},
        "history_message":{"push_name":"Remetente","message":{"message":{"conversation":"Livro um"}}}
    })).await;
    materialize(&db, &ds, &old, "whatsapp-history-message", "m1", SCRIPT).await;
    let snapshot1 = snapshot(&db, &ds, "Clube de leitura").await;
    assert_eq!(snapshot1.2.len(), 1);
    assert!(!snapshot1.1.is_empty());
    capture(
        &db,
        &ds,
        GROUP,
        "Clube de música",
        Some(200),
        Origin::Subject,
    )
    .await
    .unwrap();
    assert_eq!(snapshot1, snapshot(&db, &ds, "Clube de música").await);
    capture(
        &db,
        &ds,
        GROUP,
        "Clube de música",
        Some(200),
        Origin::Subject,
    )
    .await
    .unwrap();
    for (name, ts) in [
        ("Velho", Some(100)),
        ("Conflito", Some(200)),
        ("Sem hora", None),
        (" ", Some(300)),
    ] {
        capture(&db, &ds, GROUP, name, ts, Origin::Metadata)
            .await
            .unwrap();
    }
    materialize(&db, &ds, &old, "whatsapp-history-message", "m1", SCRIPT).await;
    assert_eq!(snapshot1, snapshot(&db, &ds, "Clube de música").await);
    let new = stage(
        &db,
        &ds,
        "m2",
        "whatsapp-live",
        json!({"info":{"push_name":"Remetente"},"message":{"conversation":"Livro dois"}}),
    )
    .await;
    materialize(&db, &ds, &new, "whatsapp-live", "m2", SCRIPT).await;
    let snapshot2 = snapshot(&db, &ds, "Clube de música").await;
    assert_eq!(snapshot1.0, snapshot2.0);
    assert_eq!(snapshot2.2.len(), 2);
    capture(&db, &ds, GROUP, "Novo 📚", Some(400), Origin::Metadata)
        .await
        .unwrap();
    assert_eq!((1, 0, 0), recover(&db, &ds, true).await.unwrap());
    assert_eq!(snapshot2, snapshot(&db, &ds, "Novo 📚").await);
    let ds_b =
        crate::data_sync::integrated_library::ensure_data_source(&db, "whatsapp", "synthetic-b")
            .await
            .unwrap();
    capture(&db, &ds_b, GROUP, "Outra conta", Some(500), Origin::Subject)
        .await
        .unwrap();
    assert_ne!(snapshot2.0, snapshot(&db, &ds_b, "Outra conta").await.0);
    assert_eq!(snapshot2, snapshot(&db, &ds, "Novo 📚").await);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whatsapp_title_history_recovery_never_reprocesses_messages() {
    let (_dir, db, ds) = fixture().await;
    let initial = stage(
        &db,
        &ds,
        "m0",
        "whatsapp-live",
        json!({"info":{"push_name":"Remetente"},"message":{"conversation":"Teste"}}),
    )
    .await;
    materialize(&db, &ds, &initial, "whatsapp-live", "m0", SCRIPT).await;
    let before = snapshot(&db, &ds, "Grupo do WhatsApp").await;
    let old=stage(&db,&ds,"m1","explicit-transform:whatsapp-history-message",json!({
        "conversation":{"id":GROUP,"name":" ","display_name":"Leitores"},"history_message":{"push_name":"Remetente"}
    })).await;
    assert_eq!((1, 1, 0), recover(&db, &ds, true).await.unwrap());
    assert_eq!((1, 0, 0), recover(&db, &ds, true).await.unwrap());
    assert_eq!(before, snapshot(&db, &ds, "Leitores").await);
    db.read(move |conn| {
        let raw = sync::inspect_raw_record(conn, &old)?;
        assert_eq!(raw.transform_status.as_deref(), Some(sync::STATUS_PENDING));
        assert!(
            owl::get_all_iri_properties(conn, &old, "foundation:transformedInto")
                .unwrap()
                .is_empty()
        );
        Ok(())
    })
    .await
    .unwrap();
    stage(
        &db,
        &ds,
        "m2",
        "whatsapp-history-message",
        json!({"conversation":{"id":GROUP,"name":"Nome incerto"}}),
    )
    .await;
    assert_eq!((1, 0, 1), recover(&db, &ds, true).await.unwrap());
    assert_eq!(before, snapshot(&db, &ds, "Leitores").await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whatsapp_title_restart_consumes_only_pending_metadata_for_authenticated_account() {
    let (_dir, db, ds) = fixture().await;
    let other =
        crate::data_sync::integrated_library::ensure_data_source(&db, "whatsapp", "synthetic-b")
            .await
            .unwrap();
    let subject = stage(
        &db,
        &ds,
        "title-event",
        "explicit-transform:whatsapp-group-title",
        json!({
            "origin":"Subject","chat":GROUP,"subject":"Notícias","subject_time":700
        }),
    )
    .await;
    let foreign = stage(
        &db,
        &other,
        "title-event",
        "explicit-transform:whatsapp-group-title",
        json!({
            "origin":"Subject","chat":GROUP,"subject":"Outra conta","subject_time":800
        }),
    )
    .await;
    recover(&db, &ds, false).await.unwrap();
    recover(&db, &ds, false).await.unwrap();
    let (id, people, messages) = snapshot(&db, &ds, "Notícias").await;
    assert!(messages.is_empty() && people.is_empty());
    db.read(move |conn| {
        assert_eq!(
            sync::inspect_raw_record(conn, &subject)?
                .transform_status
                .as_deref(),
            Some(sync::STATUS_TRANSFORMED)
        );
        assert_eq!(
            owl::get_all_iri_properties(conn, &subject, "foundation:transformedInto").unwrap(),
            [id]
        );
        assert_eq!(
            sync::inspect_raw_record(conn, &foreign)?
                .transform_status
                .as_deref(),
            Some(sync::STATUS_PENDING)
        );
        assert!(sync::lookup_sync_record_target(conn, &other, &external(&other))?.is_none());
        Ok(())
    })
    .await
    .unwrap();
}

// @solution foundation:Solution_1798584977684
mod direct {
    use super::*;
    const CHAT: &str = "781234567@lid";
    const PN: &str = "5511999990000@s.whatsapp.net";
    fn live(outgoing: bool, push: &str) -> Value {
        let sender = if outgoing { "701@lid" } else { CHAT };
        let mut source = json!({"chat":CHAT,"sender":sender,"is_from_me":outgoing});
        source[if outgoing {
            "recipient_alt"
        } else {
            "sender_alt"
        }] = json!(PN);
        json!({"info":{"source":source,"push_name":push},"message":{"conversation":"sample"}})
    }
    fn event(conn: &mut Connection, ds: &str, raw: &str, payload: Value) -> String {
        add_guard_raw(conn, ds, raw);
        for (property, value) in [
            ("foundation:rawSourceRef", "whatsapp-live".to_owned()),
            ("foundation:rawPayload", payload.to_string()),
        ] {
            owl::replace_all_property_literals(conn, raw, property, &[&value], "fixture").unwrap();
        }
        let key = crate::files::sha256_hex(format!("{ds}|{CHAT}").as_bytes());
        let peer = format!("foundation:DataSyncPerson_{key}");
        let push = payload["info"]["push_name"].as_str().unwrap();
        let name = if payload["info"]["source"]["is_from_me"] == true {
            "Contato WhatsApp"
        } else {
            push
        };
        let person=parse_datasync_entity_write(&json!({
            "class_iri":"foundation:Person","external_id":format!("participant|{CHAT}"),"target_iri":peer,
            "properties":{"label":name,"foundation:name":name,"foundation:hasStatus":"foundation:Status_1797789231006"}
        })).unwrap();
        let conversation=parse_datasync_entity_write(&json!({
            "class_iri":"foundation:Conversation","external_id":format!("conversation|{}|{CHAT}",crate::files::sha256_hex(ds.as_bytes())),
            "properties":{"label":push,"foundation:hasStatus":"foundation:Status_1773183515321","foundation:conversationDirectPeer":{"@iri":peer}},
            "resolve_unique":{"property_iri":"foundation:conversationDirectPeer","value":{"@iri":peer},
              "create_iri":format!("foundation:Conversation_{}",crate::files::sha256_hex(peer.as_bytes())),"require_single_value":true}
        })).unwrap();
        let ids: Vec<String> = serde_json::from_str(
            &write_datasync_entities(conn, ds, raw, &[person, conversation], true).unwrap(),
        )
        .unwrap();
        ids[1].clone()
    }
    #[test]
    fn outbound_uses_peer_phone_and_never_sender() {
        let (mut conn, ds, _) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let id = event(&mut conn, ds, "test:out", live(true, "Own Name"));
        assert_eq!(labels(&conn, &id), ["+55 11 99999-0000"]);
    }
    #[test]
    fn confirmed_peer_can_improve_generated_titles_without_renaming_known_conversations() {
        let (mut conn, ds, _) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let id = event(&mut conn, ds, "test:sent", live(true, "Own"));
        assert_eq!(labels(&conn, &id), ["+55 11 99999-0000"]);
        assert_eq!(
            event(&mut conn, ds, "test:received", live(false, "Amostra")),
            id
        );
        assert_eq!(labels(&conn, &id), ["Amostra"]);
        let tx = owl::query_by_entity_predicate(&conn, &id, "rdfs:label")
            .unwrap()
            .triples[0]
            .tx;
        assert_eq!(
            event(&mut conn, ds, "test:later", live(true, "Still own")),
            id
        );
        assert_eq!(
            event(&mut conn, ds, "test:another", live(false, "Other display")),
            id
        );
        assert_eq!(labels(&conn, &id), ["Amostra"]);
        assert_eq!(
            owl::query_by_entity_predicate(&conn, &id, "rdfs:label")
                .unwrap()
                .triples[0]
                .tx,
            tx
        );
        // Even a manual label that happens to match a fallback is not ours.
        owl::replace_all_property_literals(&mut conn, &id, "rdfs:label", &[CHAT], "manual")
            .unwrap();
        assert_eq!(
            event(&mut conn, ds, "test:recv2", live(false, "New display")),
            id
        );
        assert_eq!(labels(&conn, &id), [CHAT]);
    }

    #[test]
    fn conflicting_or_missing_peer_number_falls_back_to_jid_and_cannot_cross_sources() {
        let (mut conn, ds, _) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let mut payload = live(true, "Own");
        payload["info"]["peer_recipient_pn"] = json!("555499990000@s.whatsapp.net");
        let id = event(&mut conn, ds, "test:conflict", payload);
        assert_eq!(labels(&conn, &id), [CHAT]);
        let peer = owl::get_iri_property(&conn, &id, "foundation:conversationDirectPeer")
            .unwrap()
            .unwrap();
        for prop in ["rdfs:label", "foundation:name"] {
            owl::replace_all_property_literals(
                &mut conn,
                &peer,
                prop,
                &["Contato confirmado"],
                "manual",
            )
            .unwrap();
        }
        event(&mut conn, ds, "test:later", live(true, "Own"));
        assert_eq!(labels(&conn, &id), ["Contato confirmado"]);
        let ds2 = "foundation:DataSource_second";
        add_source_raw(&mut conn, ds2, "test:initial");
        owl::replace_all_property_literals(
            &mut conn,
            ds2,
            "foundation:syncNamespace",
            &["test_secondary"],
            "fixture",
        )
        .unwrap();
        let mut payload = live(true, "Own");
        payload["info"]["source"]["recipient_alt"] = Value::Null;
        payload["info"]["source"]["sender_alt"] = json!(PN);
        let other = event(&mut conn, ds2, "test:other", payload);
        assert_ne!(other, id);
        assert_eq!(labels(&conn, &other), [CHAT]);
        assert_eq!(labels(&conn, &id), ["Contato confirmado"]);
    }

    #[test]
    #[ignore = "Run alone with its own ephemeral Tantivy index"]
    fn find_direct_conversation_by_formatted_number() {
        let (mut conn, ds, _) = setup();
        configure_direct_conversation_resolution(&mut conn);
        let id = event(&mut conn, ds, "test:sent_lookup", live(true, "Own"));
        let dir = tempfile::tempdir().unwrap();
        crate::search::init(&dir.path().join("index"), &conn);
        assert!(crate::search::is_initialized());
        assert!(
            crate::search::search("99999 0000", Some("foundation:Conversation"), 5).contains(&id)
        );
    }
}
