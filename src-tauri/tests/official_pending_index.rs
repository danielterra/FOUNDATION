#![cfg(feature = "synthetic-harness")]

use FOUNDATION_tauri_app_lib::{
    owl,
    whatsapp_pending_index::{
        bucket_key, delete_pending_metadata, put_pending_metadata, read_group_pending_metadata,
        read_pending_metadata, row_key, PendingFileRef, PendingGroupBucket,
    },
};

fn synthetic_proof(sender: &str, digest: &str) -> PendingFileRef {
    let row_hash = row_key("scope-a", "chat", sender, "id").unwrap();
    PendingFileRef {
        marker: format!("foundation:File_{digest}"),
        identity: "v1:unix:1:2".into(),
        path: format!("appdata://whatsapp/inbound_envelopes/journal_{row_hash}_{digest}.pending"),
        row_hash,
        digest: format!("sha256:{digest}"),
        size: 17,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn pending_file_read_is_bounded_private_and_keeps_lease() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use whatsapp_rust::wacore::store::traits::PendingInboundLease;

    struct Owner(Arc<AtomicUsize>);
    impl Drop for Owner {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("synthetic.pb");
    let bytes = b"synthetic-pending";
    std::fs::write(&path, bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(bytes));
    let mut proof = synthetic_proof("123:1@s.whatsapp.net", &digest);
    proof.identity = FOUNDATION_tauri_app_lib::core_ontology::file_protection::physical_identity(
        &std::fs::File::open(&path).unwrap(),
    )
    .unwrap();
    proof.size = bytes.len() as i64;
    let dropped = Arc::new(AtomicUsize::new(0));
    let lease = PendingInboundLease::new(Arc::new(Owner(dropped.clone())));
    assert!(
        FOUNDATION_tauri_app_lib::whatsapp_store::synthetic_load_pending_file_bounded(
            proof.clone(),
            path.clone(),
            bytes.len() - 1,
            lease.clone()
        )
        .await
        .is_err()
    );
    let record = FOUNDATION_tauri_app_lib::whatsapp_store::synthetic_load_pending_file_bounded(
        proof.clone(),
        path.clone(),
        bytes.len(),
        lease.clone(),
    )
    .await
    .unwrap();
    assert_eq!(record.bytes(), bytes);
    drop(lease);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(record);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    let symlink = dir.path().join("link.pb");
    std::os::unix::fs::symlink(&path, &symlink).unwrap();
    let lease = PendingInboundLease::new(Arc::new(()));
    assert!(
        FOUNDATION_tauri_app_lib::whatsapp_store::synthetic_load_pending_file_bounded(
            proof,
            symlink,
            bytes.len(),
            lease
        )
        .await
        .is_err()
    );
}

#[test]
fn scoped_keys_and_group_sender_aliases_fail_closed() {
    assert_ne!(
        bucket_key("account-a", "chat", "id").unwrap(),
        bucket_key("account-b", "chat", "id").unwrap()
    );
    assert_ne!(
        bucket_key("ab", "c", "d").unwrap(),
        bucket_key("a", "bc", "d").unwrap()
    );
    let mut bucket = PendingGroupBucket::empty();
    assert!(bucket.insert("123:1@s.whatsapp.net").unwrap());
    assert!(!bucket.insert("123:1@s.whatsapp.net").unwrap());
    assert_eq!(
        bucket.select("123@s.whatsapp.net").unwrap().as_deref(),
        Some("123:1@s.whatsapp.net")
    );
    assert!(bucket.insert("123:2@s.whatsapp.net").unwrap());
    assert!(bucket.select("123@s.whatsapp.net").is_err());
    assert!(bucket.remove("123:2@s.whatsapp.net"));
    let restored = PendingGroupBucket::decode(&bucket.encode().unwrap()).unwrap();
    assert!(restored.select("456@s.whatsapp.net").unwrap().is_none());
    assert!(PendingGroupBucket::decode("{\"version\":1,\"senders\":[\"bad\",\"bad\"]}").is_err());
}

#[test]
fn group_index_and_file_reference_commit_together_and_reject_stale_revision() {
    let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
    let digest = "a".repeat(64);
    let file = synthetic_proof("123:1@s.whatsapp.net", &digest);
    let file2 = synthetic_proof("123:2@s.whatsapp.net", &digest);
    let registration = file.marker.clone();
    assert!(put_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:1@s.whatsapp.net",
        "id",
        None,
        None,
        &file,
        |conn| {
            let marker = owl::Triple::new(
                &registration,
                "test:marker",
                owl::Object::Literal {
                    value: "synthetic".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            );
            owl::assert_raw_triples_with_tx(conn, &[marker], "synthetic")
                .map_err(|_| "fixture write failed")?;
            Err("synthetic failure after registration".into())
        }
    )
    .is_err());
    conn.execute_batch("BEGIN").unwrap();
    let snapshot = owl::current_snapshot_tx(&conn).unwrap();
    assert!(owl::bounded_string_literal_state_as_of(
        &conn,
        &registration,
        "test:marker",
        snapshot,
        64
    )
    .unwrap()
    .value
    .is_none());
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(put_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:1@s.whatsapp.net",
        "id",
        None,
        None,
        &file,
        |_| Ok(())
    )
    .unwrap());
    let group = format!(
        "foundation:WhatsAppPendingGroup_{}",
        bucket_key("scope-a", "chat", "id").unwrap()
    );
    conn.execute_batch("BEGIN").unwrap();
    let snapshot = owl::current_snapshot_tx(&conn).unwrap();
    let state = owl::bounded_string_literal_state_as_of(
        &conn,
        &group,
        "foundation:whatsappStoragePayload",
        snapshot,
        131072,
    )
    .unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(!put_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:1@s.whatsapp.net",
        "id",
        state.revision_tx,
        None,
        &file,
        |_| Ok(())
    )
    .unwrap());
    assert!(!put_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:2@s.whatsapp.net",
        "id",
        None,
        None,
        &file2,
        |_| Ok(())
    )
    .unwrap());
    assert!(put_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:2@s.whatsapp.net",
        "id",
        state.revision_tx,
        None,
        &file2,
        |_| Ok(())
    )
    .unwrap());
    conn.execute_batch("BEGIN").unwrap();
    let snapshot = owl::current_snapshot_tx(&conn).unwrap();
    let state = owl::bounded_string_literal_state_as_of(
        &conn,
        &group,
        "foundation:whatsappStoragePayload",
        snapshot,
        131072,
    )
    .unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(PendingGroupBucket::decode(state.value.as_deref().unwrap())
        .unwrap()
        .select("123@s.whatsapp.net")
        .is_err());
    conn.execute_batch("BEGIN").unwrap();
    assert!(
        read_group_pending_metadata(&conn, "scope-a", "chat", "123@s.whatsapp.net", "id").is_err()
    );
    assert!(
        read_pending_metadata(&conn, "scope-b", "chat", "123:1@s.whatsapp.net", "id")
            .unwrap()
            .file
            .is_none()
    );
    conn.execute_batch("ROLLBACK").unwrap();
    let row = format!(
        "foundation:WhatsAppPendingRow_{}",
        row_key("scope-a", "chat", "123:2@s.whatsapp.net", "id").unwrap()
    );
    conn.execute_batch("BEGIN").unwrap();
    let snapshot = owl::current_snapshot_tx(&conn).unwrap();
    let row_state = owl::bounded_string_literal_state_as_of(
        &conn,
        &row,
        "foundation:whatsappStoragePayload",
        snapshot,
        4096,
    )
    .unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(delete_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:2@s.whatsapp.net",
        "id",
        state.revision_tx,
        row_state.revision_tx,
        row_state.value.as_deref(),
        |_| Err("synthetic after retraction".into())
    )
    .is_err());
    conn.execute_batch("BEGIN").unwrap();
    let snapshot = owl::current_snapshot_tx(&conn).unwrap();
    let unchanged = owl::bounded_string_literal_state_as_of(
        &conn,
        &row,
        "foundation:whatsappStoragePayload",
        snapshot,
        4096,
    )
    .unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(unchanged, row_state);
    assert!(delete_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:2@s.whatsapp.net",
        "id",
        state.revision_tx,
        row_state.revision_tx,
        row_state.value.as_deref(),
        |_| Ok(())
    )
    .unwrap());
    conn.execute_batch("BEGIN").unwrap();
    let snapshot = owl::current_snapshot_tx(&conn).unwrap();
    let remaining = owl::bounded_string_literal_state_as_of(
        &conn,
        &group,
        "foundation:whatsappStoragePayload",
        snapshot,
        131072,
    )
    .unwrap();
    let removed = owl::bounded_string_literal_state_as_of(
        &conn,
        &row,
        "foundation:whatsappStoragePayload",
        snapshot,
        4096,
    )
    .unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(removed.value.is_none());
    assert_eq!(
        PendingGroupBucket::decode(remaining.value.as_deref().unwrap())
            .unwrap()
            .select("123@s.whatsapp.net")
            .unwrap()
            .as_deref(),
        Some("123:1@s.whatsapp.net")
    );
    conn.execute_batch("BEGIN").unwrap();
    let (sender, _) =
        read_group_pending_metadata(&conn, "scope-a", "chat", "123@s.whatsapp.net", "id")
            .unwrap()
            .unwrap();
    assert_eq!(sender, "123:1@s.whatsapp.net");
    conn.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn inconsistent_index_is_not_silently_repaired() {
    let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
    let digest = "a".repeat(64);
    let file = synthetic_proof("123:1@s.whatsapp.net", &digest);
    let row = format!(
        "foundation:WhatsAppPendingRow_{}",
        row_key("scope-a", "chat", "123:1@s.whatsapp.net", "id").unwrap()
    );
    let json = serde_json::to_string(&file).unwrap();
    let fact = owl::Triple::new(
        &row,
        "foundation:whatsappStoragePayload",
        owl::Object::Literal {
            value: json.clone(),
            datatype: Some("xsd:string".into()),
            language: None,
        },
    );
    owl::assert_raw_triples_with_tx(&mut conn, &[fact], "synthetic").unwrap();
    conn.execute_batch("BEGIN").unwrap();
    let snapshot = owl::current_snapshot_tx(&conn).unwrap();
    let row_state = owl::bounded_string_literal_state_as_of(
        &conn,
        &row,
        "foundation:whatsappStoragePayload",
        snapshot,
        4096,
    )
    .unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(put_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:1@s.whatsapp.net",
        "id",
        None,
        row_state.revision_tx,
        &file,
        |_| Ok(())
    )
    .is_err());
    assert!(delete_pending_metadata(
        &mut conn,
        "scope-a",
        "chat",
        "123:1@s.whatsapp.net",
        "id",
        None,
        row_state.revision_tx,
        Some(&json),
        |_| Ok(())
    )
    .is_err());
    conn.execute_batch("BEGIN").unwrap();
    assert!(read_pending_metadata(&conn, "scope-a", "chat", "123:1@s.whatsapp.net", "id").is_err());
    conn.execute_batch("ROLLBACK").unwrap();
}
