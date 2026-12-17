#![cfg(feature = "synthetic-harness")]

use std::sync::Arc;
use FOUNDATION_tauri_app_lib::{core_ontology, owl, paths, whatsapp_official_ingress};
use whatsapp_rust::{test_support::CallFixture, types::{durability_hook::InboundMessage, message::MessageInfo}, waproto::whatsapp as wa};
use whatsapp_rust::waproto::protobuf::Message as _;

#[tokio::test]
async fn hook_persists_before_success_and_reports_storage_failure() {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("isolated HOME required"));
    assert!(home.starts_with("/tmp") || home.starts_with("/private/tmp"));
    let fixture_dir = tempfile::tempdir_in(&home).unwrap();
    paths::set_foundation_dir(fixture_dir.path().join("foundation"));
    let db_path = fixture_dir.path().join("synthetic.sqlite");
    let mut conn = foundation_core::eavto::initialize_db(&db_path).unwrap();
    foundation_core::owl::seed_icon_library(&mut conn);
    if core_ontology::status::resolve_active_status(&conn).is_err() {
        owl::Individual::new("foundation:TestActiveStatus").assert_without_icon(&mut conn, "foundation:Status", "Ativo", "synthetic-test").unwrap();
    }
    owl::Individual::new("foundation:TestLivingStatus").assert_without_icon(&mut conn, "foundation:Status", "Vivo", "synthetic-test").unwrap();
    owl::Individual::new("foundation:ThisUser").assert_without_icon(&mut conn, "foundation:Person", "Synthetic user", "synthetic-test").unwrap();
    core_ontology::ingestion::sync_schema(&mut conn).unwrap();
    core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
    core_ontology::file_protection::sync_schema(&mut conn).unwrap();
    owl::Individual::new(core_ontology::whatsapp::SESSION_IRI).assert_without_icon(&mut conn, "foundation:WhatsAppSession", "Synthetic session", "synthetic-test").unwrap();
    let executor = owl::DbExecutor::new(conn, db_path.clone());
    let fixture = CallFixture::new().await.unwrap();
    let mut info = MessageInfo::default();
    info.id = "synthetic-001".into();
    info.source.chat = "15550001111@s.whatsapp.net".parse().unwrap();
    info.source.sender = info.source.chat.clone();
    info.push_name = "Synthetic name".into();
    let mut message = wa::Message::default();
    message.conversation = Some("synthetic only".into());
    let inbound = InboundMessage::builder().message(Arc::new(message)).info(Arc::new(info)).ephemeral_expiration(120).build();
    whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[inbound.clone()]).await.unwrap();
    let (file_iri, actual_locator) = executor.read(|conn| {
        let event = owl::Class::get_instances(conn, "foundation:WhatsAppRawEvent").map_err(|e| e.to_string())?.pop().ok_or("missing event")?;
        let raw = owl::get_iri_property(conn, &event, "foundation:whatsappRawEventSourceRecord").map_err(|e| e.to_string())?.ok_or("missing raw")?;
        let file = owl::get_iri_property(conn, &raw, "foundation:rawFile").map_err(|e| e.to_string())?.ok_or("missing file")?;
        let locator = owl::get_literal_property(conn, &file, "foundation:filePath").map_err(|e| e.to_string())?.ok_or("missing locator")?;
        Ok((file, locator))
    }).await.unwrap();
    let actual_path = paths::resolve_path(&actual_locator);
    let filename = actual_path.file_name().unwrap().to_str().unwrap();
    let legacy_locator = format!("attachments/whatsapp_inbound_envelopes/{filename}");
    let legacy_path = paths::resolve_path(&legacy_locator);
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::copy(&actual_path, &legacy_path).unwrap();
    let legacy_to_write = legacy_locator.clone();
    let file_to_write = file_iri.clone();
    executor.write(move |conn| owl::with_transaction(conn, |conn| {
        owl::Individual::new(&file_to_write).replace_property_literals(conn, "foundation:filePath", vec![owl::Object::Literal { value: legacy_to_write, datatype: Some("xsd:string".into()), language: None }], "synthetic-test").map_err(|e| e.to_string())?;
        Ok(String::new())
    })).await.unwrap();
    let mut retry_info = (*inbound.info).clone();
    retry_info.push_name = "".into();
    let retry = InboundMessage::builder().message(inbound.message.clone()).info(Arc::new(retry_info)).build();
    let mut conflict_payload = wa::Message::default();
    conflict_payload.conversation = Some("conflicting synthetic payload".into());
    let conflict_retry = InboundMessage::builder().message(Arc::new(conflict_payload)).info(inbound.info.clone()).build();
    let failed_migration = whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[retry.clone(), conflict_retry]).await;
    assert!(failed_migration.is_err(), "conflict must roll back the locator migration");
    assert!(legacy_path.exists(), "legacy cleanup must not run after a rollback");
    let file_before_retry = file_iri.clone();
    let unchanged = executor.read(move |conn| owl::get_literal_property(conn, &file_before_retry, "foundation:filePath").map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(unchanged.as_deref(), Some(legacy_locator.as_str()));
    whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[retry]).await.expect("retry with optional metadata omitted must remain idempotent");
    let file_after = file_iri.clone();
    let migrated = executor.read(move |conn| owl::get_literal_property(conn, &file_after, "foundation:filePath").map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(migrated.as_deref(), Some(actual_locator.as_str()));
    assert!(!legacy_path.exists(), "legacy file cleanup occurs only after successful commit");
    let mut group_info = (*inbound.info).clone();
    group_info.id = "synthetic-group-001".into();
    group_info.source.chat = "123456789@g.us".parse().unwrap();
    group_info.source.is_group = true;
    let group_message = InboundMessage::builder().message(inbound.message.clone()).info(Arc::new(group_info)).build();
    whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[group_message]).await.unwrap();
    let rows = executor.read(|conn| owl::Class::get_instances(conn, "foundation:WhatsAppRawEvent").map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(rows.len(), 2, "direct and group RAW events must exist before hook returns success");
    let reopened = rusqlite::Connection::open(&db_path).unwrap();
    let durable_rows = owl::Class::get_instances(&reopened, "foundation:WhatsAppRawEvent").unwrap();
    assert_eq!(rows, durable_rows, "committed RAW must be readable from a fresh connection");
    let scopes: Vec<String> = durable_rows.iter().map(|iri| owl::get_iri_property(&reopened, iri, "foundation:whatsappRawEventScope").unwrap().expect("RAW must retain authenticated account scope")).collect();
    assert_eq!(scopes[0], scopes[1], "both captures belong to the same authenticated fixture account");
    assert_eq!(owl::get_literal_property(&reopened, &scopes[0], "foundation:whatsappImportScopeKind").unwrap().as_deref(), Some("account"));
    drop(reopened);
    let mut fresh_info = (*inbound.info).clone();
    fresh_info.id = "synthetic-batch-first".into();
    let fresh = InboundMessage::builder().message(inbound.message.clone()).info(Arc::new(fresh_info)).build();
    let mut conflicting_payload = wa::Message::default();
    conflicting_payload.conversation = Some("conflicting synthetic payload".into());
    let conflict = InboundMessage::builder().message(Arc::new(conflicting_payload)).info(inbound.info.clone()).build();
    let raw_before = executor.read(|conn| owl::Class::get_instances(conn, "foundation:RawDataRecord").map_err(|e| e.to_string())).await.unwrap();
    let batch_result = whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[fresh.clone(), conflict.clone()]).await;
    assert!(batch_result.is_err(), "conflicting second item must fail the batch");
    let after = executor.read(|conn| owl::Class::get_instances(conn, "foundation:WhatsAppRawEvent").map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(after.len(), 2, "the first event must roll back when the second fails");
    let raw_after = executor.read(|conn| owl::Class::get_instances(conn, "foundation:RawDataRecord").map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(raw_before, raw_after, "failed batch must not publish RAW records");
    let digest = FOUNDATION_tauri_app_lib::files::sha256_hex(&conflict.message.encode_to_vec());
    let dir = paths::whatsapp_private_dir("whatsapp_inbound_envelopes");
    let conflict_path = dir.join(format!("whatsapp_history_{}.pb", digest.trim_start_matches("sha256:")));
    assert!(conflict_path.exists(), "failed batch must preserve its staged bytes");
    let physical = core_ontology::file_protection::physical_identity(&std::fs::File::open(&conflict_path).unwrap()).unwrap();
    let identity_before = physical.clone();
    let marker_before = executor.read(move |conn| {
        let files = owl::Class::get_instances(conn, "foundation:File").map_err(|e| e.to_string())?;
        for file in files {
            if owl::get_literal_property(conn, &file, core_ontology::file_protection::IDENTITY_PROPERTY).map_err(|e| e.to_string())?.as_deref() == Some(identity_before.as_str()) {
                return Ok((file.clone(), owl::get_literal_property(conn, &file, core_ontology::file_protection::PUBLICATION_STATE_PROPERTY).map_err(|e| e.to_string())?));
            }
        }
        Err("synthetic marker missing".into())
    }).await.unwrap();
    assert_eq!(marker_before.1.as_deref(), Some("pending"));
    let mut resolved_info = (*conflict.info).clone();
    resolved_info.id = "synthetic-batch-second".into();
    let resolved = InboundMessage::builder().message(conflict.message.clone()).info(Arc::new(resolved_info)).build();
    whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[fresh, resolved]).await.expect("retry must reuse staged bytes");
    let marker_id = marker_before.0;
    let marker_after = executor.read(move |conn| owl::get_literal_property(conn, &marker_id, core_ontology::file_protection::PUBLICATION_STATE_PROPERTY).map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(marker_after.as_deref(), Some("published"));
    assert!(conflict_path.exists(), "retry must not remove staged bytes");
    let raw_after_retry = executor.read(|conn| owl::Class::get_instances(conn, "foundation:RawDataRecord").map_err(|e| e.to_string())).await.unwrap();
    let before_set: std::collections::HashSet<_> = raw_before.iter().collect();
    let after_set: std::collections::HashSet<_> = raw_after_retry.iter().collect();
    let before_ids = raw_before.clone();
    let after_ids = raw_after_retry.clone();
    let raw_kinds = executor.read(move |conn| {
        let before_set: std::collections::HashSet<_> = before_ids.iter().collect();
        let mut out = Vec::new();
        for id in after_ids.iter().filter(|id| !before_set.contains(id)) {
            out.push((owl::get_literal_property(conn, id, "foundation:externalId").map_err(|e| e.to_string())?, owl::get_iri_property(conn, id, "foundation:rawFile").map_err(|e| e.to_string())?));
        }
        Ok(out)
    }).await.unwrap();
    assert_eq!(raw_kinds.iter().filter(|(_, file)| file.is_some()).count(), 1, "retry publishes exactly one new file-backed record");
    assert_eq!(raw_kinds.iter().filter(|(_, file)| file.is_none()).count(), 2, "RawDataRecord class includes its two new event subclasses");
    assert!(before_set.is_subset(&after_set), "retry must preserve pre-existing RAW records");
    assert!(after_set.len() > before_set.len(), "retry must publish the retained staged RAW");
    let events_after_retry = executor.read(|conn| owl::Class::get_instances(conn, "foundation:WhatsAppRawEvent").map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(events_after_retry.len(), 4, "retry must publish both batch events");

    let dir = paths::whatsapp_private_dir("whatsapp_inbound_envelopes");
    assert!(dir.starts_with(&home), "all filesystem writes must remain in synthetic HOME");
    assert!(std::fs::read_dir(&dir).unwrap().next().is_some(), "durable blob exists on return");
    let moved = dir.with_extension("saved");
    std::fs::rename(&dir, &moved).unwrap();
    std::fs::write(&dir, b"synthetic obstruction").unwrap();
    let mut failure_info = (*inbound.info).clone();
    failure_info.id = "synthetic-002".into();
    let failed = InboundMessage::builder().message(inbound.message.clone()).info(Arc::new(failure_info)).build();
    let result = whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[failed]).await;
    assert!(result.is_err(), "hook must return failure when the RAW storage path cannot be written");
    let after_storage_failure = executor.read(|conn| owl::Class::get_instances(conn, "foundation:WhatsAppRawEvent").map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(after_storage_failure.len(), 4, "storage failure before commit must not enqueue an event");
}
