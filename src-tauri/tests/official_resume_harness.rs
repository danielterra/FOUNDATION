#![cfg(feature = "synthetic-harness")]

use std::{path::PathBuf, sync::Arc};
use FOUNDATION_tauri_app_lib::{core_ontology, owl, paths, whatsapp_official_ingress};
use whatsapp_rust::{test_support::CallFixture, types::{durability_hook::InboundMessage, message::MessageInfo}, waproto::whatsapp as wa};

#[test]
fn resume_in_distinct_processes_without_redelivery() {
    let home = PathBuf::from(std::env::var_os("HOME").expect("isolated HOME"));
    assert!(home.starts_with("/tmp") || home.starts_with("/private/tmp"));
    let base = tempfile::tempdir_in(&home).unwrap();
    let exe = std::env::current_exe().unwrap();
    for stage in ["capture", "resume"] {
        let output = std::process::Command::new(&exe)
            .args(["--exact", "synthetic_child", "--nocapture"])
            .env("FOUNDATION_SYNTHETIC_STAGE", stage)
            .env("FOUNDATION_SYNTHETIC_DIR", base.path())
            .output().unwrap();
        assert!(output.status.success(), "synthetic {stage} process failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    let log = foundation_core::diagnostics::get_log_file_path().unwrap();
    let log = std::fs::read_to_string(log).expect("synthetic log must exist");
    let summary = log.lines().find(|line| line.contains("official RAW recovery skipped_invalid reason=header_invalid count=1")).expect("invalid capture reason must be observable");
    assert!(!summary.contains("foundation:") && !summary.contains("synthetic-resume"), "diagnostic must not expose item identifiers");
}

#[test]
fn synthetic_child() {
    let Ok(stage) = std::env::var("FOUNDATION_SYNTHETIC_STAGE") else { return };
    let base = PathBuf::from(std::env::var_os("FOUNDATION_SYNTHETIC_DIR").unwrap());
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(base.starts_with(&home) && (home.starts_with("/tmp") || home.starts_with("/private/tmp")));
    paths::set_foundation_dir(base.join("foundation"));
    let db_path = base.join("synthetic.sqlite");
    let mut conn = foundation_core::eavto::initialize_db(&db_path).unwrap();
    if stage == "capture" {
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
    }
    let executor = owl::DbExecutor::new(conn, db_path);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let fixture = CallFixture::new().await.unwrap();
        if stage == "capture" {
            let mut info = MessageInfo::default();
            info.id = "synthetic-resume-001".into();
            info.source.chat = "15550001111@s.whatsapp.net".parse().unwrap();
            info.source.sender = info.source.chat.clone();
            let mut message = wa::Message::default();
            message.conversation = Some("synthetic resume".into());
            let inbound = InboundMessage::builder().message(Arc::new(message)).info(Arc::new(info)).build();
            let mut info2 = (*inbound.info).clone();
            info2.id = "synthetic-resume-002".into();
            let inbound2 = InboundMessage::builder().message(inbound.message.clone()).info(Arc::new(info2)).build();
            whatsapp_official_ingress::synthetic_inbound_hook(executor.clone(), fixture.client().clone(), &[inbound, inbound2]).await.unwrap();
            let mut events = executor.read(|conn| owl::Class::get_instances(conn, "foundation:WhatsAppRawEvent").map_err(|e| e.to_string())).await.unwrap();
            assert_eq!(events.len(), 2);
            events.sort();
            let invalid = events.remove(0);
            executor.write(move |conn| owl::with_transaction(conn, |conn| {
                owl::Individual::new(&invalid).replace_property_literals(conn, "foundation:whatsappRawEventHeader", vec![owl::Object::Literal { value: "{invalid".into(), datatype: Some("xsd:string".into()), language: None }], "synthetic-test").map_err(|e| e.to_string())?;
                Ok(String::new())
            })).await.unwrap();
            std::process::exit(0); // abrupt post-commit exit, without destructors or worker processing
        }
        assert_eq!(stage, "resume");
        let (first_count, next) = whatsapp_official_ingress::synthetic_scan_page(executor.clone(), fixture.client().clone(), None, 1).await.unwrap();
        assert_eq!(first_count, 0, "the first page contains only the invalid event");
        let (second_count, _) = whatsapp_official_ingress::synthetic_scan_page(executor.clone(), fixture.client().clone(), Some(next.expect("cursor must advance past invalid row")), 1).await.unwrap();
        assert_eq!(second_count, 1, "a valid event on the following page must remain visible");
        let completed = whatsapp_official_ingress::synthetic_consume_pending(executor.clone(), fixture.client().clone()).await.unwrap();
        assert_eq!(completed, 1, "the normal live capture handler must settle the persisted event");
        let repeated = whatsapp_official_ingress::synthetic_consume_pending(executor.clone(), fixture.client().clone()).await.unwrap();
        assert_eq!(repeated, 0, "processing the same queue twice must be idempotent");
        let (events, messages, linked, pending) = executor.read(|conn| {
            let events = owl::Class::get_instances(conn, "foundation:WhatsAppRawEvent").map_err(|e| e.to_string())?;
            let messages = owl::Class::get_instances(conn, "foundation:WhatsAppMessage").map_err(|e| e.to_string())?;
            let mut linked = Vec::new();
            let mut pending = 0;
            for event in &events {
                if let Some(link) = owl::get_iri_property(conn, event, "foundation:transformedInto").map_err(|e| e.to_string())? { linked.push(link); }
                if owl::get_iri_property(conn, event, "foundation:hasStatus").map_err(|e| e.to_string())?.as_deref() == Some("foundation:Pending") { pending += 1; }
            }
            Ok((events.len(), messages, linked, pending))
        }).await.unwrap();
        assert_eq!(events, 2);
        assert_eq!(messages.len(), 1);
        assert_eq!(linked, messages);
        assert_eq!(pending, 1, "invalid RAW remains pending without a false completion");
    });
}
