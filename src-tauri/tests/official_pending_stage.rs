#![cfg(feature = "synthetic-harness")]

use whatsapp_rust::wacore::store::traits::{PendingInboundLease, PendingInboundPayload};
use FOUNDATION_tauri_app_lib::{core_ontology, owl, paths, whatsapp_pending_index, whatsapp_store};

#[tokio::test]
async fn staged_pending_file_and_metadata_are_durable_in_fixture() {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(home.starts_with("/tmp") || home.starts_with("/private/tmp"));
    let dir = tempfile::tempdir_in(&home).unwrap();
    paths::set_foundation_dir(dir.path().join("foundation"));
    let db_path = dir.path().join("synthetic.sqlite");
    let mut conn = foundation_core::eavto::initialize_db(&db_path).unwrap();
    foundation_core::owl::seed_icon_library(&mut conn);
    if core_ontology::status::resolve_active_status(&conn).is_err() {
        owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "synthetic-test")
            .unwrap();
    }
    owl::Individual::new("foundation:TestLivingStatus")
        .assert_without_icon(&mut conn, "foundation:Status", "Vivo", "synthetic-test")
        .unwrap();
    owl::Individual::new("foundation:ThisUser")
        .assert_without_icon(
            &mut conn,
            "foundation:Person",
            "Synthetic user",
            "synthetic-test",
        )
        .unwrap();
    core_ontology::ingestion::sync_schema(&mut conn).unwrap();
    core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
    core_ontology::file_protection::sync_schema(&mut conn).unwrap();
    owl::Individual::new(core_ontology::whatsapp::SESSION_IRI)
        .assert_without_icon(
            &mut conn,
            "foundation:WhatsAppSession",
            "Synthetic session",
            "synthetic-test",
        )
        .unwrap();
    let executor = owl::DbExecutor::new(conn, db_path);
    FOUNDATION_tauri_app_lib::whatsapp_official_ingress::synthetic_sdk_durability_probe(
        executor.clone(),
        "scope-probe".into(),
    )
    .await
    .unwrap();
    {
        use whatsapp_rust::wacore::store::traits::{PendingInboundKey, PendingInboundMutation, PendingInboundRevision, ProtocolStore};
        let a = whatsapp_store::OntologyWhatsAppBackend::new(executor.clone()).synthetic_with_journal_scope("scope-a".into()).unwrap();
        let b = whatsapp_store::OntologyWhatsAppBackend::new(executor.clone()).synthetic_with_journal_scope("scope-b".into()).unwrap();
        let key = || PendingInboundKey { chat: "777@g.us", sender: "123:1@s.whatsapp.net", id: "same-id" };
        let make = |body: &'static [u8]| PendingInboundPayload::new(bytes::Bytes::from_static(body), PendingInboundLease::new(std::sync::Arc::new(())));
        let a_payload = make(b"account-a"); let a_revision = a_payload.revision();
        assert!(matches!(a.replace_pending_inbound_if(key(), PendingInboundRevision::missing(), a_payload, 128).await.unwrap(), PendingInboundMutation::Applied));
        assert!(b.read_pending_inbound_bounded(key(), 128, PendingInboundLease::new(std::sync::Arc::new(()))).await.unwrap().is_none());
        assert!(matches!(b.replace_pending_inbound_if(key(), PendingInboundRevision::missing(), make(b"account-b"), 128).await.unwrap(), PendingInboundMutation::Applied));
        assert_eq!(a.read_pending_inbound_bounded(key(), 128, PendingInboundLease::new(std::sync::Arc::new(()))).await.unwrap().unwrap().bytes(), b"account-a");
        assert!(matches!(a.replace_pending_inbound_if(key(), PendingInboundRevision::missing(), make(b"account-a"), 128).await.unwrap(), PendingInboundMutation::Applied));
        assert!(matches!(a.replace_pending_inbound_if(key(), PendingInboundRevision::missing(), make(b"other"), 128).await.unwrap(), PendingInboundMutation::Conflict));
        assert!(matches!(a.delete_pending_inbound_if(key(), a_revision, 128, PendingInboundLease::new(std::sync::Arc::new(()))).await.unwrap(), PendingInboundMutation::Applied));
        assert_eq!(b.read_pending_inbound_bounded(key(), 128, PendingInboundLease::new(std::sync::Arc::new(()))).await.unwrap().unwrap().bytes(), b"account-b");
    }
    let lease = PendingInboundLease::new(std::sync::Arc::new(()));
    let payload = PendingInboundPayload::new(
        bytes::Bytes::from_static(b"synthetic-journal"),
        lease.clone(),
    );
    assert!(whatsapp_store::synthetic_stage_and_put_pending(
        executor.clone(),
        "scope-a".into(),
        "group".into(),
        "123:1@s.whatsapp.net".into(),
        "id".into(),
        None,
        None,
        payload,
        128,
        None,
    )
    .await
    .unwrap());
    let row = format!(
        "foundation:WhatsAppPendingRow_{}",
        whatsapp_pending_index::row_key("scope-a", "group", "123:1@s.whatsapp.net", "id").unwrap()
    );
    let json = executor
        .read(move |conn| {
            owl::with_read_snapshot(conn, |conn, snapshot| {
                Ok(owl::bounded_string_literal_state_as_of(
                    conn,
                    &row,
                    "foundation:whatsappStoragePayload",
                    snapshot,
                    4096,
                )
                .map_err(|_| "fixture read failed")?
                .value)
            })
        })
        .await
        .unwrap()
        .unwrap();
    let proof: whatsapp_pending_index::PendingFileRef = serde_json::from_str(&json).unwrap();
    let file_iri = proof.marker.clone();
    let restore_file_iri = file_iri.clone();
    let restore_digest = proof.digest.clone();
    let path = paths::resolve_path(&proof.path);
    assert!(path.starts_with(&home));
    let (sender, via_group) = whatsapp_store::synthetic_read_pending_file(
        executor.clone(),
        "scope-a".into(),
        "group".into(),
        "123@s.whatsapp.net".into(),
        "id".into(),
        128,
        lease.clone(),
        true,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(sender, "123:1@s.whatsapp.net");
    assert_eq!(via_group.bytes(), b"synthetic-journal");
    assert!(whatsapp_store::synthetic_read_pending_file(
        executor.clone(),
        "scope-b".into(),
        "group".into(),
        "123:1@s.whatsapp.net".into(),
        "id".into(),
        128,
        lease.clone(),
        false,
    )
    .await
    .unwrap()
    .is_none());
    let record = whatsapp_store::synthetic_load_pending_file_bounded(
        proof.clone(),
        path.clone(),
        128,
        lease,
    )
    .await
    .unwrap();
    assert_eq!(record.bytes(), b"synthetic-journal");
    executor
        .write(move |conn| {
            owl::with_transaction(conn, |conn| {
                owl::Individual::new(&file_iri)
                    .replace_property_literals(
                        conn,
                        "foundation:fileHash",
                        vec![owl::Object::Literal {
                            value: "sha256:synthetic-conflict".into(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "synthetic-test",
                    )
                    .map_err(|_| "fixture write failed")?;
                Ok(String::new())
            })
        })
        .await
        .unwrap();
    let lease = PendingInboundLease::new(std::sync::Arc::new(()));
    assert!(whatsapp_store::synthetic_read_pending_file(
        executor.clone(),
        "scope-a".into(),
        "group".into(),
        "123:1@s.whatsapp.net".into(),
        "id".into(),
        128,
        lease,
        false,
    )
    .await
    .is_err());
    executor
        .write(move |conn| {
            owl::with_transaction(conn, |conn| {
                owl::Individual::new(&restore_file_iri)
                    .replace_property_literals(
                        conn,
                        "foundation:fileHash",
                        vec![owl::Object::Literal {
                            value: restore_digest,
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "synthetic-test",
                    )
                    .map_err(|_| "fixture write failed")?;
                Ok(String::new())
            })
        })
        .await
        .unwrap();
    let read = executor
        .read(|conn| {
            owl::with_read_snapshot(conn, |conn, _| {
                whatsapp_pending_index::read_pending_metadata(
                    conn,
                    "scope-a",
                    "group",
                    "123:1@s.whatsapp.net",
                    "id",
                )
            })
        })
        .await
        .unwrap();
    let cleanup_proof = proof.clone();
    executor
        .write(move |conn| {
            owl::with_transaction(conn, |conn| {
                whatsapp_pending_index::register_pending_cleanup(conn, &cleanup_proof)?;
                Ok(String::new())
            })
        })
        .await
        .unwrap();
    assert!(!whatsapp_store::synthetic_cleanup_pending_file(
        executor.clone(),
        proof.clone(),
        PendingInboundLease::new(std::sync::Arc::new(())),
        false
    )
    .await
    .unwrap());
    assert!(path.exists());
    let cleanup_proof = proof.clone();
    let row_value = read.row_value.clone();
    let deleted = executor
        .write(move |conn| {
            whatsapp_pending_index::delete_pending_metadata(
                conn,
                "scope-a",
                "group",
                "123:1@s.whatsapp.net",
                "id",
                read.group_revision,
                read.row_revision,
                row_value.as_deref(),
                |conn| whatsapp_pending_index::register_pending_cleanup(conn, &cleanup_proof),
            )
            .map(|done| done.to_string())
        })
        .await
        .unwrap();
    assert_eq!(deleted, "true");
    assert!(whatsapp_store::synthetic_cleanup_pending_file(
        executor.clone(),
        proof.clone(),
        PendingInboundLease::new(std::sync::Arc::new(())),
        true
    )
    .await
    .is_err());
    assert!(!path.exists());
    assert!(whatsapp_store::synthetic_cleanup_pending_file(
        executor.clone(),
        proof.clone(),
        PendingInboundLease::new(std::sync::Arc::new(())),
        false
    )
    .await
    .unwrap());

    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Owner(Arc<AtomicUsize>);
    impl Drop for Owner {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let lease = PendingInboundLease::new(Arc::new(Owner(dropped.clone())));
    let payload = PendingInboundPayload::new(bytes::Bytes::from_static(b"synthetic-cancel"), lease);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (proceed_tx, proceed_rx) = tokio::sync::oneshot::channel();
    let gate = whatsapp_store::SyntheticPendingGate {
        staged: started_tx,
        proceed: proceed_rx,
    };
    let caller = tokio::spawn(whatsapp_store::synthetic_stage_and_put_pending(
        executor.clone(),
        "scope-a".into(),
        "group".into(),
        "123:1@s.whatsapp.net".into(),
        "cancel-id".into(),
        None,
        None,
        payload,
        128,
        Some(gate),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(20), started_rx)
        .await
        .unwrap()
        .unwrap();
    caller.abort();
    let _ = caller.await;
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        0,
        "lease must survive caller cancellation"
    );
    proceed_tx.send(()).unwrap();
    let cancel_row = format!(
        "foundation:WhatsAppPendingRow_{}",
        whatsapp_pending_index::row_key("scope-a", "group", "123:1@s.whatsapp.net", "cancel-id")
            .unwrap()
    );
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let row = cancel_row.clone();
            let found = executor
                .read(move |conn| {
                    owl::with_read_snapshot(conn, |conn, snapshot| {
                        Ok(owl::bounded_string_literal_state_as_of(
                            conn,
                            &row,
                            "foundation:whatsappStoragePayload",
                            snapshot,
                            4096,
                        )
                        .map_err(|_| "fixture read failed")?
                        .value
                        .is_some())
                    })
                })
                .await
                .unwrap();
            if found && dropped.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
