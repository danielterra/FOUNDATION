// @story foundation:UserStory_1794857495179
// @ac foundation:AcceptanceCriterion_1798319939853
// @ac foundation:AcceptanceCriterion_1798319939872
// @ac foundation:AcceptanceCriterion_1798319939894
use super::*;
use crate::{
    ai::functions::{self as tools, data_sync as api, ToolCall},
    core_ontology::data_sync as sync,
    owl::{self, Individual},
    whatsapp_store as store,
};
use std::io::Write;
use whatsapp_rust::waproto::protobuf::MessageField;
const CHAT: &str = "12@g.us";
const ACCOUNT: &str = "synthetic-history-account";
const REQUEST: &str = "synthetic-page-1";
const MATERIALIZE: &str = include_str!("../materialize.fixture.rhai");

fn read(conn: &owl::Connection, name: &str, args: Value) -> Value {
    let r = tools::execute_read_only_tool(
        conn,
        &ToolCall {
            name: name.into(),
            arguments: args,
        },
    );
    assert!(r.success, "{name} {:?}", r.error);
    r.result.unwrap()
}
async fn fixture(path: &std::path::Path) -> DbExecutor {
    let db = store::synthetic_whatsapp_executor(path);
    db.write(|conn| {
        sync::sync_schema(conn).unwrap();
        crate::core_ontology::semantic_catalog::sync_schema(conn).unwrap();
        Individual::new("foundation:JsonRenderSpec_SoftwareFeature")
            .assert_without_icon(conn, "foundation:JsonRenderSpec", "Fixture feature", "test")
            .unwrap();
        crate::core_ontology::semantic_catalog::sync(conn).unwrap();
        crate::core_ontology::shared_conversation::sync_schema(conn).unwrap();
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
            if owl::Property::get(conn, iri).unwrap().is_none() {
                owl::Property::new(iri)
                    .assert(
                        conn,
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
        Ok(String::new())
    })
    .await
    .unwrap();
    db
}

async fn capture(db: &DbExecutor) -> (OfficialWhatsAppCapture, String) {
    let adapter = OfficialWhatsAppCapture::new(db.clone(), Arc::new(tokio::sync::Notify::new()));
    let source = adapter.data_source_for_account(ACCOUNT).await.unwrap();
    *adapter.authenticated_account.write().unwrap() = Some(ACCOUNT.into());
    (adapter, source)
}

// Simulate the outgoing transport boundary after the durable reservation.
async fn reserve(executor: &DbExecutor, data_source_iri: &str) {
    let baseline_key = CHAT.to_owned();
    crate::whatsapp_store::persist_received_messages(
        executor,
        vec![crate::whatsapp_store::IncomingWhatsAppMessage {
            conversation_key: baseline_key.clone(),
            conversation_name: None,
            message_key: "anchor-message|synthetic-sender|false".into(),
            sender: "synthetic-sender@s.whatsapp.net".into(),
            sender_identity: "synthetic-sender@s.whatsapp.net".into(),
            sender_name: None,
            sender_is_self: false,
            direction_observed: Some(false),
            recipient_identity: "synthetic-self".into(),
            recipient_name: None,
            recipient_is_self: true,
            recipient_is_conversation: false,
            content: "synthetic baseline".into(),
            payload_type: "conversation".into(),
            extraction_status: "available".into(),
            raw_payload: None,
            timestamp_seconds: 200,
            media_type: None,
            media: None,
            origin: "history",
        }],
    )
    .await
    .unwrap();
    let baseline = crate::whatsapp_store::WhatsAppRecoveryCheckpoint {
        message_id: "anchor-message".into(),
        timestamp_ms: 200_000,
        from_me: false,
        state: crate::whatsapp_store::WhatsAppRecoveryCheckpointState::LegacyRevalidation,
    };
    let conversation_iri = crate::whatsapp_store::stable_iri("WhatsAppConversation", &baseline_key);
    executor
        .write(move |conn| {
            crate::core_ontology::status::transition_entity_status(
                conn,
                &conversation_iri,
                crate::core_ontology::whatsapp::CONVERSATION_RECOVERING_MESSAGES_STATUS,
                "test",
            )
            .map(|_| String::new())
        })
        .await
        .unwrap();
    assert!(crate::whatsapp_store::begin_legacy_revalidation(
        executor,
        baseline_key.clone(),
        baseline.clone(),
    )
    .await
    .unwrap());
    let request = crate::whatsapp_store::prepare_history_request(
        executor,
        baseline_key.clone(),
        REQUEST.into(),
        baseline.clone(),
    )
    .await
    .unwrap();
    crate::whatsapp_store::mark_history_request_sending(executor, request.clone(), REQUEST.into())
        .await
        .unwrap();
    super::register_explicit_history_request(executor, data_source_iri, REQUEST, &baseline_key)
        .await
        .unwrap();
}
async fn page(adapter: &OfficialWhatsAppCapture, request: Option<&str>, ids: &[(&str, u64)]) {
    send_page(adapter, request, ids).await.unwrap();
}

async fn send_page(
    adapter: &OfficialWhatsAppCapture,
    request: Option<&str>,
    ids: &[(&str, u64)],
) -> Result<(), String> {
    let mut history = wa::HistorySync::default();
    history.sync_type = wa::history_sync::HistorySyncType::RECENT;
    let mut conv = wa::Conversation::default();
    conv.id = CHAT.into();
    for (id, time) in ids {
        let mut web = wa::WebMessageInfo::default();
        let mut key = wa::MessageKey::default();
        key.id = Some(id.to_string());
        key.from_me = Some(false);
        if request.is_none() {
            key.remote_jid = Some(CHAT.into());
            key.participant = Some("8@s.whatsapp.net".into());
        } else {
            web.participant = Some("8@s.whatsapp.net".into());
        }
        web.key = MessageField::some(key);
        web.message_timestamp = Some(*time);
        web.push_name = Some("Fixture".into());
        let mut body = wa::Message::default();
        if *id == "photo" {
            let mut photo = wa::message::ImageMessage::default();
            photo.caption = Some("synthetic photo".into());
            body.image_message = MessageField::some(photo);
        } else {
            body.conversation = Some("same content".into());
        }
        if *id != "notice" { web.message = MessageField::some(body); }
        let mut item = wa::HistorySyncMsg::default();
        item.message = MessageField::some(web);
        conv.messages.push(item);
    }
    history.conversations.push(conv);
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&history.encode_to_vec()).unwrap();
    let wire = encoder.finish().unwrap();
    let key = HistorySyncKey::new(CHAT, "fixture", "notification");
    let mut meta = HistorySyncMetadata::default();
    meta.sync_type = Some(3);
    meta.chunk_order = Some(1);
    meta.peer_data_request_session_id = request;
    adapter
        .on_compressed_chunk(&key, &meta, &wire)
        .await
        .map_err(|e| e.to_string())
}

async fn apply(db: &DbExecutor, raw: &str, media: Option<&str>) {
    apply_script(db, raw, media, MATERIALIZE).await
}

async fn apply_script(db: &DbExecutor, raw: &str, media: Option<&str>, materializer: &'static str) {
    let iri = raw.to_owned();
    let db = db.clone();
    let file = media.map(str::to_owned);
    let rt = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let mut engine = rhai::Engine::new();
        register_rhai_json_helpers(&mut engine);
        engine.register_fn("sha256_hex", crate::process_automation::code_task::rhai_sha256_hex);
        engine.register_fn("parse_json", |s: rhai::ImmutableString| {
            json_value_to_dynamic(serde_json::from_str(s.as_str()).unwrap())
        });
        let input = iri.clone();
        engine.register_fn("ctx_get", move |name: rhai::ImmutableString| {
            if name.as_str() == "inputIRIs" {input.clone()} else {"fixture".into()}
        });
        engine.register_fn("mcp", move |tool: rhai::ImmutableString, args: rhai::ImmutableString| {
            let args: Value = serde_json::from_str(&args).unwrap();
            let file = file.clone();
            rt.block_on(db.write(move |conn| {
                let result = match tool.as_str() {
                    "datasync_inspect_raw" => api::datasync_inspect_raw(conn, &args),
                    "datasync_upsert_item" => api::apply_history_fixture_item(conn, &args),
                    "datasync_mark_raw_error" => api::datasync_mark_raw_error(conn, &args),
                    "datasync_materialize_attachment" => {
                        let response = match file {
                            Some(f) => json!({"success": true,"result":{"file_iris":[f]}}),
                            None => json!({"success": false,"error":"deferred_dependency:media_download_failed"}),
                        };
                        return Ok(response.to_string());
                    }
                    _ => panic!("unexpected external call {tool}"),
                };
                Ok(serde_json::to_string(&result).unwrap())
            })).unwrap()
        });
        let encoded = engine.eval::<String>(NORMALIZER).unwrap();
        let value: Value = serde_json::from_str(&encoded).unwrap();
        let script = match value["kind"].as_str() {
            Some("unsupported") => include_str!("../../../core_ontology/contracts/whatsapp_unsupported.rhai"),
            Some("text" | "image") => materializer,
            _ => panic!("unexpected synthetic route"),
        };
        engine.register_fn("owl_get_one", move |_: rhai::ImmutableString, prop: rhai::ImmutableString| {
            if prop.as_str() == "foundation:dataSyncEventKind" {
                value["kind"].as_str().unwrap().to_string()
            } else {
                encoded.clone()
            }
        });
        assert_eq!(engine.eval::<String>(script).unwrap(), iri);
    }).await.unwrap()
}

async fn ordinary(db: &DbExecutor, ds: &str) -> Vec<String> {
    let ds = ds.to_owned();
    db.read(move |conn| {
        Ok(sync::list_eligible_raw_iris(conn, &ds, 100, chrono::Utc::now(), &HashSet::new())?.0)
    })
    .await
    .unwrap()
}

async fn verified(db: &DbExecutor, ds: &str, ids: &'static [&'static str]) {
    let ds = ds.to_owned();
    db.read(move |conn| {
        let rows = read(
            conn,
            "search",
            json!({"type":"individual","class_iri":"foundation:Message","limit":10}),
        );
        assert_eq!(rows["total"], ids.len());
        let hash = crate::files::sha256_hex(ds.as_bytes());
        let target = |external: String| {
            read(
                conn,
                "datasync_lookup_sync_target",
                json!({"data_source_iri":ds,"external_id":external}),
            )["entity_iri"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let chat = target(format!("conversation|{hash}|{CHAT}"));
        let mut unique = HashSet::new();
        for id in ids {
            let entity = target(format!("message|{hash}|{CHAT}|{id}|8@s.whatsapp.net|false"));
            assert!(unique.insert(entity.clone()));
            assert_eq!(
                owl::get_iri_property(conn, &entity, "foundation:partOfConversation").unwrap(),
                Some(chat.clone())
            );
        }
        Ok(())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn captured_page_survives_crash_before_wake_and_replays_once() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("synthetic.db");
    let db = fixture(&path).await;
    let (adapter, ds) = capture(&db).await;
    let first = [("A", 201), ("B", 199)];
    let next = [("B", 199), ("C", 198)];
    page(&adapter, None, &first).await;
    let initial = ordinary(&db, &ds).await;
    assert_eq!(initial.len(), 2);
    for raw in &initial {
        apply(&db, raw, None).await;
    }
    verified(&db, &ds, &["A", "B"]).await;
    reserve(&db, &ds).await;
    // Guarantee that there is no pending notification from the initial batch.
    let mut adapter = adapter;
    adapter.worker_wake = Arc::new(tokio::sync::Notify::new());
    adapter.stop_after_page_commit = true;
    assert_eq!(
        send_page(&adapter, Some(REQUEST), &next).await.unwrap_err(),
        "fixture: stopped immediately after DataSync commit"
    );
    assert!(tokio::time::timeout(
        std::time::Duration::from_millis(5),
        adapter.worker_wake.notified()
    )
    .await
    .is_err());
    assert_eq!(
        store::load_recovery_checkpoint(&db, CHAT.into())
            .await
            .unwrap()
            .unwrap()
            .message_id,
        "C"
    );
    drop(adapter);
    drop(db);
    let db = store::synthetic_whatsapp_executor(&path);
    assert!(ordinary(&db, &ds).await.is_empty());
    db.read(|conn| {
        let iri = store::stable_iri("WhatsAppConversation", CHAT);
        assert_eq!(
            owl::get_literal_property(conn, &iri, "foundation:whatsappHistoryCoverageState")
                .map_err(|e| e.to_string())?
                .as_deref(),
            Some("unknown_signal")
        );
        Ok(())
    })
    .await
    .unwrap();
    let before = import_cursor(&db, &ds).await;
    assert!(before["imported_through"].is_null());
    assert_eq!(before["pending"][0]["request"], REQUEST);
    let pages = resume_pages(&db, &ds).await.unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].len(), 2);
    verified(&db, &ds, &["A", "B"]).await;
    apply(&db, &pages[0][1], None).await;
    progress::refresh(&db, &ds, CHAT).await.unwrap();
    assert!(import_cursor(&db, &ds).await["imported_through"].is_null());
    apply(&db, &pages[0][0], None).await;
    progress::refresh(&db, &ds, CHAT).await.unwrap();
    let done = import_cursor(&db, &ds).await;
    assert_eq!(done["imported_through"]["message_id"], "C");
    assert_eq!(done["imported_pages"], 1);
    assert_eq!(done["pending"], json!([]));
    verified(&db, &ds, &["A", "B", "C"]).await;
    let (adapter, same) = capture(&db).await;
    assert_eq!(same, ds);
    page(&adapter, None, &first).await;
    page(&adapter, Some(REQUEST), &next).await;
    assert!(ordinary(&db, &ds).await.is_empty());
    assert!(resume_pages(&db, &ds).await.unwrap().is_empty());
    verified(&db, &ds, &["A", "B", "C"]).await;
}

async fn import_cursor(db: &DbExecutor, ds: &str) -> Value {
    let key = format!(
        "whatsapp-import:{}",
        crate::files::sha256_hex(CHAT.as_bytes())
    );
    let raw = load_checkpoint(db, ds, &key)
        .await
        .unwrap()
        .expect("missing durable import boundary");
    serde_json::from_str(&raw).unwrap()
}

#[tokio::test]
async fn missing_media_keeps_import_open_while_live_and_targeted_retry_work() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("media.db");
    let db = fixture(&path).await;
    let (adapter, ds) = capture(&db).await;
    reserve(&db, &ds).await;
    page(&adapter, Some(REQUEST), &[("photo", 190)]).await;
    let pages = resume_pages(&db, &ds).await.unwrap();
    let photo = &pages[0][0];
    apply(&db, photo, None).await;
    finish_page(&db, &ds, photo).await.unwrap();
    let state = import_cursor(&db, &ds).await;
    assert!(state["imported_through"].is_null() && state["recapture_from"].is_null());
    let raw = photo.clone();
    db.write(move |conn| {
        let record = inspect_raw_record(conn, &raw)?;
        assert_eq!(record.transform_status.as_deref(), Some(STATUS_PENDING));
        assert_eq!(record.raw_source_ref.as_deref(), Some(RECOVERY_RAW_SOURCE));
        assert_eq!(record.retry_count, Some(0), "media deferral did not start a workflow");
        assert!(record
            .transform_error
            .as_deref()
            .is_some_and(|s| s.contains("media_download_failed")));
        assert!(authorized_chat(conn, "foundation:other", &raw).is_err());
        Ok(String::new())
    })
    .await
    .unwrap();

    let live=stage_structured_event(&db,StructuredEventInput{
        data_source_iri:&ds,external_id:Some("L".into()),revision:None,source_ref:"whatsapp-live".into(),
        structured_payload:json!({"info":{"id":"L","source":{"chat":CHAT,"sender":"8@s.whatsapp.net","is_from_me":false},"timestamp":220},
            "message":{"conversation":"live"}}).to_string()
    }).await.unwrap();
    assert_eq!(ordinary(&db, &ds).await, vec![live.clone()]);
    apply(&db, &live, None).await;
    verified(&db, &ds, &["photo", "L"]).await;
    let raw = photo.clone();
    db.write(move |conn| {
        // Simulate elapsed backoff and a successful connector response without network I/O.
        Individual::clear_property(conn, &raw, "foundation:rawNextRetryAt", "fixture")
            .map_err(|e| e.to_string())?;
        Individual::new("foundation:fixture_photo")
            .assert_without_icon(conn, "foundation:File", "Synthetic file", "fixture")
            .map_err(|e| e.to_string())?;
        Ok(String::new())
    })
    .await
    .unwrap();
    assert!(ordinary(&db, &ds).await.is_empty());
    assert_eq!(resume_pages(&db, &ds).await.unwrap(), pages);
    apply(&db, photo, Some("foundation:fixture_photo")).await;
    // Lose the final worker wakeup too. Durable proof is rediscovered on restart.
    assert!(resume_pages(&db, &ds).await.unwrap().is_empty());
    verified(&db, &ds, &["photo", "L"]).await;
    assert_eq!(
        import_cursor(&db, &ds).await["imported_through"]["message_id"],
        "photo"
    );
    let hash = crate::files::sha256_hex(ds.as_bytes());
    db.read(move |conn| {
        let msg = sync::lookup_sync_record_target(
            conn,
            &ds,
            &format!("message|{hash}|{CHAT}|photo|8@s.whatsapp.net|false"),
        )?
        .unwrap();
        assert_eq!(
            owl::get_all_property_values(conn, &msg, "foundation:attachments").unwrap(),
            vec!["foundation:fixture_photo"]
        );
        Ok(())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn proof_requires_links_and_only_lost_raw_allows_recapture() {
    let tmp = tempfile::tempdir().unwrap();
    let db = fixture(&tmp.path().join("missing.db")).await;
    let (adapter, ds) = capture(&db).await;
    reserve(&db, &ds).await;
    page(&adapter, Some(REQUEST), &[("C", 198)]).await;
    let original = resume_pages(&db, &ds).await.unwrap()[0][0].clone();
    let raw = original.clone();
    let source = ds.clone();
    db.write(move |conn| {
        assert_eq!(authorized_chat(conn, &source, &raw)?, CHAT);
        // A transformed flag or an arbitrary destination alone cannot satisfy the receipt.
        sync::mark_raw_transformed(conn, &raw, &["foundation:ThisUser"])?;
        Ok(String::new())
    })
    .await
    .unwrap();
    finish_page(&db, &ds, &original).await.unwrap();
    let current = import_cursor(&db, &ds).await;
    assert!(current["recapture_from"].is_null());
    assert!(current["imported_through"].is_null());
    store::repair_history_anchor(&db, ds.clone(), CHAT.to_owned())
        .await
        .unwrap();
    assert_eq!(
        store::load_recovery_checkpoint(&db, CHAT.into())
            .await
            .unwrap()
            .unwrap()
            .message_id,
        "C"
    );
    // Simulate lost payload in this temporary database only.
    let raw = original.clone();
    db.write(move |conn| {
        Individual::clear_property(conn, &raw, "foundation:rawPayload", "fixture")
            .map_err(|e| e.to_string())?;
        Ok(String::new())
    })
    .await
    .unwrap();
    assert!(resume_pages(&db, &ds).await.unwrap().is_empty());
    let gap = import_cursor(&db, &ds).await;
    assert_eq!(gap["recapture_from"]["message_id"], "anchor-message");
    for _ in 0..2 {
        store::repair_history_anchor(&db, ds.clone(), CHAT.into())
            .await
            .unwrap();
    }
    let anchor = store::load_recovery_checkpoint(&db, CHAT.into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(anchor.message_id, "anchor-message");
    let r = "replacement";
    let request = store::prepare_history_request(&db, CHAT.into(), r.into(), anchor)
        .await
        .unwrap();
    store::mark_history_request_sending(&db, request, r.into())
        .await
        .unwrap();
    register_explicit_history_request(&db, &ds, r, CHAT)
        .await
        .unwrap();
    // An overlapping range with the same end anchor does not prove identity.
    let mismatch = send_page(&adapter, Some(r), &[("wrong", 199), ("C", 198)])
        .await
        .unwrap_err();
    assert!(mismatch.contains("Recaptured range does not match"));
    assert!(resume_pages(&db, &ds).await.unwrap().is_empty());
    assert!(import_cursor(&db, &ds).await["imported_through"].is_null());
    page(&adapter, Some(r), &[("C", 198)]).await;
    let replacement = resume_pages(&db, &ds).await.unwrap()[0][0].clone();
    assert_ne!(replacement, original);
    apply(&db, &replacement, None).await;
    finish_page(&db, &ds, &replacement).await.unwrap();
    let complete = import_cursor(&db, &ds).await;
    assert_eq!(complete["imported_through"]["message_id"], "C");
    assert!(complete["recapture_from"].is_null());
    assert_eq!(complete["imported_pages"], 1);
    verified(&db, &ds, &["C"]).await;
}

#[tokio::test]
async fn error_retry_is_scoped_to_a_committed_history_item() {
    use crate::ai::functions::data_sync::{retry_lane, RetryLane};
    let tmp = tempfile::tempdir().unwrap();
    let db = fixture(&tmp.path().join("retry.db")).await;
    let (adapter, ds) = capture(&db).await;
    reserve(&db, &ds).await;
    page(&adapter, Some(REQUEST), &[("page", 198)]).await;
    let raw = resume_pages(&db, &ds).await.unwrap()[0][0].clone();
    let orphan = stage_structured_event(
        &db,
        StructuredEventInput {
            data_source_iri: &ds,
            external_id: Some("not-in-manifest".into()),
            revision: None,
            source_ref: RECOVERY_RAW_SOURCE.into(),
            structured_payload: json!({"conversation":{"id":CHAT},"recovery_request_id":REQUEST})
                .to_string(),
        },
    )
    .await
    .unwrap();
    let source = ds.clone();
    let committed = raw.clone();
    db.write(move |conn| {
        for item in [&committed, &orphan] {
            Individual::new(item.as_str())
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![owl::Object::Iri(sync::STATUS_ERROR.into())],
                    "fixture",
                )
                .map_err(|e| e.to_string())?;
            assert!(retry_lane(conn, item, false, Some(&source)).is_err());
            assert!(retry_lane(conn, item, true, Some("other-source")).is_err());
        }
        assert!(retry_lane(conn, &orphan, true, Some(&source)).is_err());
        assert_eq!(
            retry_lane(conn, &committed, true, Some(&source))?,
            RetryLane::History(source)
        );
        Ok(String::new())
    })
    .await
    .unwrap();
    assert!(ordinary(&db, &ds).await.is_empty());
    assert!(resume_pages(&db, &ds).await.unwrap().is_empty());
    let state = import_cursor(&db, &ds).await;
    assert!(state["imported_through"].is_null() && state["recapture_from"].is_null());
}

#[tokio::test]
async fn unsupported_notice_is_terminal_without_advancing_imported_through() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("ignored.db");
    let db = fixture(&path).await;
    let (adapter, ds) = capture(&db).await;
    reserve(&db, &ds).await;
    page(&adapter, Some(REQUEST), &[("notice", 190)]).await;
    let item = resume_pages(&db, &ds).await.unwrap()[0][0].clone();
    apply(&db, &item, None).await;
    finish_page(&db, &ds, &item).await.unwrap();
    drop(adapter);
    drop(db);
    let db = store::synthetic_whatsapp_executor(&path);
    let source = ds.clone();
    db.read(move |conn| {
        let raw = inspect_raw_record(conn, &item)?;
        assert_eq!(raw.transform_status.as_deref(), Some(sync::STATUS_SKIPPED));
        assert_eq!(raw.transform_error.as_deref(), Some("unsupported:message_payload_missing"));
        assert_eq!(raw.retry_count.unwrap_or_default(), 0);
        assert!(raw.raw_payload.is_some());
        assert!(api::retry_lane(conn, &item, true, Some(&source)).is_err());
        Ok(())
    }).await.unwrap();
    assert!(ordinary(&db, &ds).await.is_empty());
    assert!(resume_pages(&db, &ds).await.unwrap().is_empty());
    let state = import_cursor(&db, &ds).await;
    assert!(state["imported_through"].is_null() && state["recapture_from"].is_null());
}

// @solution foundation:Solution_1798584977684
#[tokio::test]
async fn direct_titles_follow_peer_in_installed_and_distributed_scripts() {
    const BUNDLED: &str =
        include_str!("../../../core_ontology/contracts/whatsapp_transform_v2.rhai");
    let tmp = tempfile::tempdir().unwrap();
    let db = fixture(&tmp.path().join("synthetic.db")).await;
    let (_, ds) = capture(&db).await;
    db.write(|conn| {
        if !owl::is_instance_of(conn, "foundation:ThisUser", "foundation:Person") {
            Individual::new("foundation:ThisUser")
                .assert_without_icon(conn, "foundation:Person", "Synthetic", "fixture")
                .unwrap();
        }
        Ok(String::new())
    })
    .await
    .unwrap();
    for (index, script) in [MATERIALIZE, BUNDLED].into_iter().enumerate() {
        let chat = format!("71{index}@lid");
        let external = format!(
            "conversation|{}|{chat}",
            crate::files::sha256_hex(ds.as_bytes())
        );
        let mut identity = None;
        for (seq, (own, expected)) in [
            (true, "+55 11 4000-0000"),
            (false, "Interlocutor"),
            (true, "Interlocutor"),
        ]
        .into_iter()
        .enumerate()
        {
            let event = format!("direct_{index}_{seq}");
            let alt = json!({"user":"551140000000","server":"s.whatsapp.net"});
            let mut source = json!({"chat":{"user":format!("71{index}"),"server":"lid"},"sender":if own{"8@lid"}else{&chat},"is_from_me":own,"is_group":false});
            source[if own { "recipient_alt" } else { "sender_alt" }] = alt.clone();
            let raw=stage_structured_event(&db,StructuredEventInput{
                data_source_iri:&ds,external_id:Some(event.clone()),revision:None,source_ref:"whatsapp-live".into(),
                structured_payload:json!({"info":{"id":event,"source":source,"timestamp":301+seq,"peer_recipient_pn":if own{alt}else{Value::Null},"push_name":if own{"Remetente local"}else{"Interlocutor"}},"message":{"conversation":"Amostra"}}).to_string()
            }).await.unwrap();
            apply_script(&db, &raw, None, script).await;
            let (key, source) = (external.clone(), ds.clone());
            let target = db
                .read(move |conn| {
                    let target = sync::lookup_sync_record_target(conn, &source, &key)?.unwrap();
                    assert_eq!(
                        owl::get_literal_property(conn, &target, "rdfs:label")
                            .unwrap()
                            .as_deref(),
                        Some(expected)
                    );
                    let status = sync::inspect_raw_record(conn, &raw)?;
                    assert_eq!(
                        status.transform_status.as_deref(),
                        Some(sync::STATUS_TRANSFORMED)
                    );
                    Ok(target)
                })
                .await
                .unwrap();
            assert_eq!(identity.get_or_insert(target.clone()), &target);
        }
    }
}
