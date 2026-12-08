use std::{collections::HashMap, fs::File, sync::{Mutex, OnceLock}};

pub const COVERAGE_IRI: &str = "foundation:FileProtectionCoverage_WhatsAppInternal";
pub const COVERAGE_CLASS: &str = "foundation:FileProtectionCoverage";
pub const IDENTITY_PROPERTY: &str = "foundation:internalFilePhysicalIdentity";
pub const PUBLICATION_STATE_PROPERTY: &str = "foundation:internalFilePublicationState";
pub const COVERAGE_PROPERTIES: &[&str] = &[
    "foundation:fileProtectionScope", "foundation:fileProtectionSchemaVersion",
    "foundation:fileProtectionPlatform", "foundation:fileProtectionVolumeRevision",
    "foundation:fileProtectionCoverageState", "foundation:fileProtectionCursor",
];

pub fn is_reserved_property(iri: &str) -> bool {
    iri == IDENTITY_PROPERTY || iri == PUBLICATION_STATE_PROPERTY || COVERAGE_PROPERTIES.contains(&iri)
}

pub fn is_reserved_entity(iri: &str) -> bool {
    iri == COVERAGE_IRI || iri == COVERAGE_CLASS || is_reserved_property(iri)
}

pub fn has_internal_identity(conn: &crate::owl::Connection, iri: &str) -> Result<bool, String> {
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    let page = crate::owl::get_property_values_page(conn, iri, IDENTITY_PROPERTY, 1, snapshot, None)?;
    Ok(!page.items.is_empty() || page.has_more)
}

pub fn references_reserved_mutation(args: &serde_json::Value) -> bool {
    match args {
        serde_json::Value::Object(fields) => fields.iter().any(|(key, value)| {
            (matches!(key.as_str(), "iri" | "new_iri" | "class_iri" | "property_iri")
                && value.as_str().is_some_and(is_reserved_entity))
                || references_reserved_mutation(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(references_reserved_mutation),
        serde_json::Value::String(value) => is_reserved_entity(value),
        _ => false,
    }
}

pub fn sync_schema(conn: &mut crate::owl::Connection) -> Result<(), String> {
    use crate::owl::{Class, ClassType, Property, PropertyType};
    const ORIGIN: &str = "file_protection_schema";
    crate::owl::with_transaction(conn, |conn| {
        if Class::exists(conn, COVERAGE_CLASS) {
            let class = Class::get(conn, COVERAGE_CLASS).map_err(|error| error.to_string())?.ok_or("File protection class unavailable")?;
            if !class.super_classes.iter().any(|parent| parent.iri == "foundation:AbstractContinuant") {
                return Err("Incompatible file protection class".into());
            }
        } else {
            Class::new(COVERAGE_CLASS).assert(conn, ClassType::OwlClass, "File Protection Coverage", "shield", Some("foundation:AbstractContinuant"), ORIGIN).map_err(|error| error.to_string())?;
        }
        for (iri, domain, required) in [(IDENTITY_PROPERTY, "foundation:File", false), (PUBLICATION_STATE_PROPERTY, "foundation:File", false)].into_iter().chain(COVERAGE_PROPERTIES.iter().map(|iri| (*iri, COVERAGE_CLASS, *iri != "foundation:fileProtectionCursor"))) {
            if let Some(existing) = Property::get(conn, iri).map_err(|error| error.to_string())? {
                if existing.property_type != PropertyType::DatatypeProperty || existing.domains != [domain] || existing.ranges != ["xsd:string"] {
                    return Err("Incompatible file protection property".into());
                }
            } else {
                Property::new(iri).assert(conn, PropertyType::DatatypeProperty, iri, None, &[domain], Some("xsd:string"), None, ORIGIN).map_err(|error| error.to_string())?;
            }
            if domain == COVERAGE_CLASS {
                crate::owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN).map_err(|error| error.to_string())?;
                if required { crate::owl::cardinality::add_class_min_cardinality(conn, domain, iri, 1, ORIGIN).map_err(|error| error.to_string())?; }
            }
        }
        let coverage = crate::owl::Individual::new(COVERAGE_IRI);
        if !crate::owl::Individual::exists(conn, COVERAGE_IRI).map_err(|error| error.to_string())? {
            coverage.assert_without_icon(conn, COVERAGE_CLASS, "Cobertura de arquivos internos", ORIGIN).map_err(|error| error.to_string())?;
            let active = crate::core_ontology::status::resolve_active_status(conn)?;
            coverage.add_property(conn, "foundation:hasStatus", vec![crate::owl::Object::Iri(active)], ORIGIN).map_err(|error| error.to_string())?;
        }
        for (predicate, value) in [
            ("foundation:fileProtectionScope", "whatsapp-internal"),
            ("foundation:fileProtectionSchemaVersion", "1"),
            ("foundation:fileProtectionPlatform", std::env::consts::OS),
            ("foundation:fileProtectionVolumeRevision", "unverified"),
            ("foundation:fileProtectionCoverageState", "building"),
        ] {
            coverage.replace_property_literals(conn, predicate, vec![crate::owl::Object::Literal { value: value.into(), datatype: Some("xsd:string".into()), language: None }], ORIGIN).map_err(|error| error.to_string())?;
        }
        Ok(())
    })
}

#[derive(Default)]
struct Entry { readers: usize, publisher: bool }

#[derive(Default)]
struct Registry { epoch: u64, entries: HashMap<String, Entry> }

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

pub fn physical_identity(file: &File) -> Result<String, String> {
    let metadata = file.metadata().map_err(|_| "File identity unavailable".to_string())?;
    if !metadata.is_file() { return Err("File identity unavailable".into()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("v1:unix:{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;

        #[repr(C)]
        struct FileIdInfo {
            volume_serial_number: u64,
            file_id: [u8; 16],
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GetFileInformationByHandleEx(
                handle: *mut std::ffi::c_void,
                information_class: i32,
                information: *mut std::ffi::c_void,
                size: u32,
            ) -> i32;
        }

        let mut info = FileIdInfo { volume_serial_number: 0, file_id: [0; 16] };
        // FILE_ID_INFO identifies the opened file, including across hardlinks.
        let result = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle().cast(),
                18, // FileIdInfo
                (&mut info as *mut FileIdInfo).cast(),
                std::mem::size_of::<FileIdInfo>() as u32,
            )
        };
        if result == 0 || info.file_id == [0; 16] {
            return Err("File identity unavailable".into());
        }
        let id = info.file_id.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        Ok(format!("v1:windows:{:016x}:{id}", info.volume_serial_number))
    }
    #[cfg(not(any(unix, windows)))]
    { Err("File identity unavailable".into()) }
}

pub struct InternalPublishLease { identity: String, _file: File }

impl InternalPublishLease {
    pub fn identity(&self) -> &str { &self.identity }
}

pub fn begin_internal_publish(file: &File) -> Result<InternalPublishLease, String> {
    let identity = physical_identity(file)?;
    let held_file = file.try_clone().map_err(|_| "File identity unavailable")?;
    let mut registry = registry().lock().map_err(|_| "File protection unavailable")?;
    let entry = registry.entries.entry(identity.clone()).or_default();
    if entry.publisher || entry.readers != 0 { return Err("File is in use".into()); }
    entry.publisher = true;
    registry.epoch = registry.epoch.wrapping_add(1);
    Ok(InternalPublishLease { identity, _file: held_file })
}

impl Drop for InternalPublishLease {
    fn drop(&mut self) {
        if let Ok(mut registry) = registry().lock() {
            if let Some(entry) = registry.entries.get_mut(&self.identity) { entry.publisher = false; }
            if registry.entries.get(&self.identity).is_some_and(|entry| !entry.publisher && entry.readers == 0) { registry.entries.remove(&self.identity); }
            registry.epoch = registry.epoch.wrapping_add(1);
        }
    }
}

pub struct FileReadLease { identity: String }

pub fn read_epoch() -> Result<u64, String> {
    registry().lock().map(|registry| registry.epoch).map_err(|_| "File protection unavailable".into())
}

pub fn begin_file_read(file: &File, expected_epoch: u64) -> Result<FileReadLease, String> {
    let identity = physical_identity(file)?;
    let mut registry = registry().lock().map_err(|_| "File protection unavailable")?;
    if registry.epoch != expected_epoch { return Err("File protection changed".into()); }
    let entry = registry.entries.entry(identity.clone()).or_default();
    if entry.publisher { return Err("File is in use".into()); }
    entry.readers = entry.readers.checked_add(1).ok_or("File protection unavailable")?;
    Ok(FileReadLease { identity })
}

impl Drop for FileReadLease {
    fn drop(&mut self) {
        if let Ok(mut registry) = registry().lock() {
            if let Some(entry) = registry.entries.get_mut(&self.identity) { entry.readers = entry.readers.saturating_sub(1); }
            if registry.entries.get(&self.identity).is_some_and(|entry| !entry.publisher && entry.readers == 0) { registry.entries.remove(&self.identity); }
        }
    }
}

/// Registers the physical identity of files left in the private WhatsApp
/// directories, including crash orphans. It never opens or removes content.
pub async fn reconcile_private_directories(executor: crate::owl::DbExecutor) -> Result<usize, String> {
    let roots = ["whatsapp_history_raw", "whatsapp_history_notifications", "whatsapp_inbound_envelopes", "whatsapp_quoted_snapshots"]
        .map(|name| crate::paths::attachments_dir().join(name));
    let count = reconcile_private_directories_at(executor.clone(), roots.to_vec()).await?;
    Ok(count + reconcile_legacy_references(&executor).await?)
}

async fn reconcile_private_directories_at(executor: crate::owl::DbExecutor, roots: Vec<std::path::PathBuf>) -> Result<usize, String> {
    let saved = executor.read(|conn| crate::owl::get_literal_property(conn, COVERAGE_IRI, "foundation:fileProtectionCursor").map(|value| value.unwrap_or_default()).map_err(|error| error.to_string())).await?;
    let legacy_in_progress = saved.starts_with("legacy:");
    let cursor = if saved.is_empty() || legacy_in_progress { None } else {
        Some(saved.strip_prefix("dir:").ok_or("Private directory cursor is invalid")?.to_string())
    };
    let count = scan_private_directory_pass(executor.clone(), roots.clone(), cursor, !legacy_in_progress).await?;
    scan_private_directory_pass(executor.clone(), roots, None, !legacy_in_progress).await?;
    if !legacy_in_progress { write_migration_checkpoint(&executor, None).await?; }
    Ok(count)
}

async fn scan_private_directory_pass(executor: crate::owl::DbExecutor, mut roots: Vec<std::path::PathBuf>, cursor: Option<String>, checkpoint: bool) -> Result<usize, String> {
    let (send, mut receive) = tokio::sync::mpsc::channel::<Vec<std::path::PathBuf>>(2);
    let scanner = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut skipping = cursor.as_ref().is_some_and(|path| std::path::Path::new(path).exists());
        roots.sort();
        roots.reverse();
        let mut pending = roots;
        let mut paths = Vec::new();
        while let Some(path) = pending.pop() {
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                _ => return Err("Private directory identity is unverified".into()),
            };
            if metadata.file_type().is_symlink() { return Err("Private directory contains an unverified link".into()); }
            if metadata.is_dir() {
                let mut entries = std::fs::read_dir(&path).map_err(|_| "Private directory cannot be inspected")?
                    .map(|entry| entry.map(|entry| entry.path()).map_err(|_| "Private directory cannot be inspected"))
                    .collect::<Result<Vec<_>, _>>()?;
                entries.sort();
                entries.reverse();
                pending.extend(entries);
            } else if metadata.is_file() {
                let text = path.to_str().ok_or("Private file path is not representable")?;
                if skipping {
                    if cursor.as_deref() == Some(text) { skipping = false; }
                    continue;
                }
                paths.push(path);
                if paths.len() == 64 { send.blocking_send(std::mem::take(&mut paths)).map_err(|_| "Private file scan interrupted")?; }
            } else {
                return Err("Private directory contains an unverified entry".into());
            }
        }
        if skipping { return Err("Private directory changed during resumption".into()); }
        if !paths.is_empty() { send.blocking_send(paths).map_err(|_| "Private file scan interrupted")?; }
        Ok(())
    });
    let mut registered = 0;
    while let Some(paths) = receive.recv().await {
        let next = paths.last().and_then(|path| path.to_str()).ok_or("Private file path is not representable")?.to_string();
        registered += reconcile_private_paths(executor.clone(), paths).await?;
        if checkpoint { write_migration_checkpoint(&executor, Some(format!("dir:{next}"))).await?; }
    }
    scanner.await.map_err(|_| "Private file scan failed")??;
    Ok(registered)
}

async fn write_migration_checkpoint(executor: &crate::owl::DbExecutor, checkpoint: Option<String>) -> Result<(), String> {
    executor.write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
        let values = checkpoint.into_iter().map(|value| crate::owl::Object::Literal { value, datatype: Some("xsd:string".into()), language: None }).collect();
        crate::owl::Individual::new(COVERAGE_IRI).replace_property_literals(conn, "foundation:fileProtectionCursor", values, "file_protection_migration").map_err(|error| error.to_string())?;
        Ok(String::new())
    }).await?;
    Ok(())
}

async fn reconcile_private_paths(executor: crate::owl::DbExecutor, paths: Vec<std::path::PathBuf>) -> Result<usize, String> {
    use sha2::{Digest, Sha256};
    let mut registered = 0;
    for path in paths {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)] {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(&path).map_err(|_| "Private file cannot be opened")?;
        let lease = begin_internal_publish(&file)?;
        #[cfg(unix)] {
            use std::os::unix::fs::MetadataExt;
            let opened = file.metadata().map_err(|_| "Private file identity unavailable")?;
            let at_path = std::fs::symlink_metadata(&path).map_err(|_| "Private file identity unavailable")?;
            if !at_path.file_type().is_file() || opened.dev() != at_path.dev() || opened.ino() != at_path.ino() {
                return Err("Private file changed during migration".into());
            }
        }
        let identity = lease.identity().to_owned();
        let digest = Sha256::digest(format!("File\0internal-file-identity\0{identity}").as_bytes());
        let marker = format!("foundation:File_{}", digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
        let lookup_identity = identity.clone();
        let marker_state = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|error| error.to_string())?;
            let result = (|| -> Result<&'static str, String> {
                let snapshot = crate::owl::current_snapshot_tx(conn)?;
                let page = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &lookup_identity, snapshot, None, 2).map_err(|error| error.to_string())?;
                if page.has_incompatible_datatype { return Err("Private file identity is malformed".into()); }
                if page.has_more { return Err("Private file identity is ambiguous".into()); }
                let Some(subject) = page.subjects.first() else { return Ok("new"); };
                if crate::owl::get_literal_property(conn, subject, IDENTITY_PROPERTY).map_err(|error| error.to_string())?.as_deref() != Some(lookup_identity.as_str()) {
                    return Err("Private file identity conflict".into());
                }
                match crate::owl::get_literal_property(conn, subject, PUBLICATION_STATE_PROPERTY).map_err(|error| error.to_string())?.as_deref() {
                    Some("pending" | "published") => Ok("ready"),
                    None => Ok("repair"),
                    Some(_) => Err("Private file publication state invalid".into()),
                }
            })();
            conn.execute_batch("ROLLBACK").map_err(|error| error.to_string())?;
            result.map(str::to_owned)
        }).await?;
        if marker_state == "ready" {
            drop(lease);
            drop(file);
            registered += 1;
            continue;
        }
        executor.write_with_priority(crate::write_priority::BACKGROUND, move |conn| crate::owl::with_transaction(conn, |conn| {
            let snapshot = crate::owl::current_snapshot_tx(conn)?;
            let page = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &identity, snapshot, None, 2).map_err(|error| error.to_string())?;
            if page.has_incompatible_datatype { return Err("Private file identity is malformed".into()); }
            if page.has_more { return Err("Private file identity is ambiguous".into()); }
            if page.subjects.is_empty() {
                let entity = crate::owl::Individual::new(&marker);
                if crate::owl::Individual::exists(conn, &marker).map_err(|error| error.to_string())? {
                    return Err("Private file marker conflict".into());
                }
                entity.assert_without_icon(conn, "foundation:File", "Arquivo interno", "file_protection_migration").map_err(|error| error.to_string())?;
                let active = crate::core_ontology::status::resolve_active_status(conn)?;
                entity.add_property(conn, "foundation:hasStatus", vec![crate::owl::Object::Iri(active)], "file_protection_migration").map_err(|error| error.to_string())?;
                entity.add_property(conn, IDENTITY_PROPERTY, vec![crate::owl::Object::Literal { value: identity, datatype: Some("xsd:string".into()), language: None }], "file_protection_migration").map_err(|error| error.to_string())?;
                entity.add_property(conn, PUBLICATION_STATE_PROPERTY, vec![crate::owl::Object::Literal { value: "pending".into(), datatype: Some("xsd:string".into()), language: None }], "file_protection_migration").map_err(|error| error.to_string())?;
            } else {
                for subject in page.subjects {
                    if crate::owl::get_literal_property(conn, &subject, IDENTITY_PROPERTY).map_err(|error| error.to_string())?.as_deref() != Some(identity.as_str()) {
                        return Err("Private file identity conflict".into());
                    }
                    match crate::owl::get_literal_property(conn, &subject, PUBLICATION_STATE_PROPERTY).map_err(|error| error.to_string())?.as_deref() {
                        Some("pending" | "published") => {}
                        None => crate::owl::Individual::new(&subject).add_property(
                            conn,
                            PUBLICATION_STATE_PROPERTY,
                            vec![crate::owl::Object::Literal { value: "pending".into(), datatype: Some("xsd:string".into()), language: None }],
                            "file_protection_migration",
                        ).map_err(|error| error.to_string())?,
                        Some(_) => return Err("Private file publication state invalid".into()),
                    }
                }
            }
            Ok(String::new())
        })).await?;
        drop(lease);
        drop(file);
        registered += 1;
    }
    Ok(registered)
}

async fn reconcile_legacy_references(executor: &crate::owl::DbExecutor) -> Result<usize, String> {
    let saved = executor.read(|conn| {
        crate::owl::get_literal_property(conn, COVERAGE_IRI, "foundation:fileProtectionCursor")
            .map(|value| value.unwrap_or_default()).map_err(|error| error.to_string())
    }).await?;
    let after = if saved.is_empty() { None } else {
        Some(saved.strip_prefix("legacy:").ok_or("Private file migration cursor is invalid")?.to_string())
    };
    let count = reconcile_legacy_reference_pass(executor, after).await?;
    reconcile_legacy_reference_pass(executor, None).await?;
    Ok(count)
}

async fn reconcile_legacy_reference_pass(executor: &crate::owl::DbExecutor, mut after: Option<String>) -> Result<usize, String> {
    let mut registered = 0;
    loop {
        let cursor = after.clone();
        let result = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|error| error.to_string())?;
            let result = (|| -> Result<serde_json::Value, String> {
                let snapshot = crate::owl::current_snapshot_tx(conn)?;
                let predicates = ["foundation:whatsappMessageRawPayload", "foundation:whatsappStatusRawPayload", "foundation:rawFile"].map(str::to_owned);
                let page = crate::owl::class_or_predicate_subjects_page_as_of(conn, "rdf:type", COVERAGE_CLASS, &predicates, cursor.as_deref(), 100, snapshot).map_err(|error| error.to_string())?;
                let mut found = Vec::<String>::new();
                for subject in &page.subjects {
                    for predicate in &predicates {
                        if predicate == "foundation:rawFile" {
                            let source = crate::owl::get_literal_property(conn, subject, "foundation:rawSourceRef").map_err(|error| error.to_string())?;
                            let external_id = crate::owl::get_literal_property(conn, subject, "foundation:externalId").map_err(|error| error.to_string())?;
                            if source.as_deref() != Some("foundation:WhatsAppSession_local") || external_id.as_deref().is_some_and(|value| value.starts_with("location-thumbnail-v1:")) { continue; }
                        }
                        let values = crate::owl::get_property_values_page(conn, subject, predicate, 2, snapshot, None).map_err(|error| error.to_string())?;
                        if values.has_more || values.items.len() > 1 { return Err("Legacy private file reference is ambiguous".into()); }
                        if let Some(value) = values.items.first() {
                            let file = value.object.as_iri().ok_or("Legacy private file reference is malformed")?;
                            let path = crate::owl::get_literal_property(conn, file, "foundation:filePath").map_err(|error| error.to_string())?.ok_or("Legacy private file path is unavailable")?;
                            found.push(path);
                        }
                    }
                }
                Ok(serde_json::json!({"paths": found, "next": if page.has_more { page.subjects.last() } else { None }}))
            })();
            conn.execute_batch("ROLLBACK").map_err(|error| error.to_string())?;
            result.and_then(|value| serde_json::to_string(&value).map_err(|error| error.to_string()))
        }).await?;
        let value: serde_json::Value = serde_json::from_str(&result).map_err(|error| error.to_string())?;
        let mut paths = Vec::new();
        for path in value["paths"].as_array().ok_or("Legacy file page malformed")? {
            paths.push(crate::paths::resolve_path(path.as_str().ok_or("Legacy file path malformed")?));
        }
        registered += reconcile_private_paths(executor.clone(), paths).await?;
        after = value["next"].as_str().map(str::to_owned);
        let checkpoint = after.as_ref().map(|subject| format!("legacy:{subject}"));
        executor.write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            let values = checkpoint.into_iter().map(|value| crate::owl::Object::Literal { value, datatype: Some("xsd:string".into()), language: None }).collect();
            crate::owl::Individual::new(COVERAGE_IRI).replace_property_literals(conn, "foundation:fileProtectionCursor", values, "file_protection_migration").map_err(|error| error.to_string())?;
            Ok(String::new())
        }).await?;
        if after.is_none() { break; }
    }
    Ok(registered)
}

pub fn start_reconciliation(executor: crate::owl::DbExecutor) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() { return; }
    tauri::async_runtime::spawn(async move {
        struct RunningGuard;
        impl Drop for RunningGuard {
            fn drop(&mut self) { RUNNING.store(false, Ordering::Release); }
        }
        let _guard = RunningGuard;
        loop {
            match reconcile_private_directories(executor.clone()).await {
                Ok(_) => {
                    crate::commands::log_backend("info", "[FILE-PROTECTION] Reconciliation pass finished; coverage remains unverified");
                    break;
                }
                Err(error) => crate::commands::log_backend("warn", &format!("[FILE-PROTECTION] Reconciliation incomplete; retrying: {error}")),
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn private_reconciliation_skips_writes_for_valid_marker() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("fast-path.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&db).unwrap();
        crate::owl::Individual::new("foundation:FastPathActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_schema(&mut conn).unwrap();
        let private = directory.path().join("private");
        std::fs::create_dir(&private).unwrap();
        let path = private.join("published.bin");
        std::fs::write(&path, b"already reconciled").unwrap();
        let identity = physical_identity(&File::open(&path).unwrap()).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, db);

        assert_eq!(reconcile_private_directories_at(executor.clone(), vec![private.clone()]).await.unwrap(), 1);
        let identity_for_read = identity.clone();
        let state_tx = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|error| error.to_string())?;
            let snapshot = crate::owl::current_snapshot_tx(conn)?;
            let marker = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &identity_for_read, snapshot, None, 2).map_err(|error| error.to_string())?.subjects.into_iter().next().ok_or("Private file marker missing")?;
            let state = crate::owl::get_property_values_page(conn, &marker, PUBLICATION_STATE_PROPERTY, 1, snapshot, None).map_err(|error| error.to_string())?;
            conn.execute_batch("ROLLBACK").map_err(|error| error.to_string())?;
            state.items.first().map(|triple| triple.tx).ok_or_else(|| "Publication state missing".to_string())
        }).await.unwrap();

        assert_eq!(reconcile_private_directories_at(executor.clone(), vec![private]).await.unwrap(), 1);
        let state_tx_after_retry = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|error| error.to_string())?;
            let snapshot = crate::owl::current_snapshot_tx(conn)?;
            let marker = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &identity, snapshot, None, 2).map_err(|error| error.to_string())?.subjects.into_iter().next().ok_or("Private file marker missing")?;
            let state = crate::owl::get_property_values_page(conn, &marker, PUBLICATION_STATE_PROPERTY, 1, snapshot, None).map_err(|error| error.to_string())?;
            conn.execute_batch("ROLLBACK").map_err(|error| error.to_string())?;
            state.items.first().map(|triple| triple.tx).ok_or_else(|| "Publication state missing".to_string())
        }).await.unwrap();
        assert_eq!(state_tx_after_retry, state_tx);
    }

    #[tokio::test]
    async fn private_orphan_is_registered_idempotently_without_reading_content() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("migration.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&db).unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus").assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test").unwrap();
        sync_schema(&mut conn).unwrap();
        let private = directory.path().join("private");
        std::fs::create_dir(&private).unwrap();
        let path = private.join("orphan.bin");
        std::fs::write(&path, b"synthetic orphan").unwrap();
        let identity = physical_identity(&File::open(&path).unwrap()).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, db.clone());
        assert_eq!(reconcile_private_directories_at(executor.clone(), vec![private.clone()]).await.unwrap(), 1);
        let identity_for_state = identity.clone();
        let marker_state_tx = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|error| error.to_string())?;
            let snapshot = crate::owl::current_snapshot_tx(conn)?;
            let marker = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &identity_for_state, snapshot, None, 2).map_err(|error| error.to_string())?.subjects.into_iter().next().ok_or("Private file marker missing")?;
            let state = crate::owl::get_property_values_page(conn, &marker, PUBLICATION_STATE_PROPERTY, 1, snapshot, None).map_err(|error| error.to_string())?;
            conn.execute_batch("ROLLBACK").map_err(|error| error.to_string())?;
            state.items.first().map(|triple| triple.tx).ok_or_else(|| "Publication state missing".to_string())
        }).await.unwrap();
        assert_eq!(reconcile_private_directories_at(executor.clone(), vec![private]).await.unwrap(), 1);
        let result = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
            let tx = crate::owl::current_snapshot_tx(conn)?;
            let page = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &identity, tx, None, 2).map_err(|e| e.to_string())?;
            let state = page.subjects.first().map(|subject| crate::owl::get_literal_property(conn, subject, PUBLICATION_STATE_PROPERTY)).transpose().map_err(|e| e.to_string())?.flatten();
            let marker = page.subjects.first().ok_or("Private file marker missing")?;
            let state_page = crate::owl::get_property_values_page(conn, marker, PUBLICATION_STATE_PROPERTY, 1, tx, None).map_err(|error| error.to_string())?;
            conn.execute_batch("ROLLBACK").map_err(|e| e.to_string())?;
            let state_tx = state_page.items.first().map(|triple| triple.tx).ok_or_else(|| "Publication state missing".to_string())?;
            Ok((page.subjects.len(), state.unwrap_or_default(), state_tx))
        }).await.unwrap();
        assert_eq!(result.0, 1);
        assert_eq!(result.1, "pending");
        assert_eq!(result.2, marker_state_tx);
        assert_eq!(std::fs::read(path).unwrap(), b"synthetic orphan");

        let legacy = directory.path().join("legacy-outside-private.bin");
        std::fs::write(&legacy, b"legacy private data").unwrap();
        let legacy_identity = physical_identity(&File::open(&legacy).unwrap()).unwrap();
        let legacy_path = legacy.to_string_lossy().to_string();
        executor.write(move |conn| {
            crate::core_ontology::whatsapp::sync_schema(conn)?;
            let file = crate::owl::Individual::new("foundation:LegacyRawTestFile");
            file.assert_without_icon(conn, "foundation:File", "Legacy raw", "test").map_err(|e| e.to_string())?;
            file.add_property(conn, "foundation:filePath", vec![crate::owl::Object::Literal { value: legacy_path, datatype: Some("xsd:anyURI".into()), language: None }], "test").map_err(|e| e.to_string())?;
            let message = crate::owl::Individual::new("foundation:LegacyRawTestMessage");
            message.assert_without_icon(conn, "foundation:WhatsAppMessage", "Message", "test").map_err(|e| e.to_string())?;
            message.add_property(conn, "foundation:whatsappMessageRawPayload", vec![crate::owl::Object::Iri("foundation:LegacyRawTestFile".into())], "test").map_err(|e| e.to_string())?;
            Ok(String::new())
        }).await.unwrap();
        assert!(reconcile_legacy_references(&executor).await.unwrap() >= 1);
        let found = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
            let tx = crate::owl::current_snapshot_tx(conn)?;
            let page = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &legacy_identity, tx, None, 2).map_err(|e| e.to_string())?;
            conn.execute_batch("ROLLBACK").map_err(|e| e.to_string())?;
            Ok(page.subjects.len().to_string())
        }).await.unwrap();
        assert_eq!(found, "1");
        assert_eq!(std::fs::read(legacy).unwrap(), b"legacy private data");

        let resumed_dir = directory.path().join("resume");
        std::fs::create_dir(&resumed_dir).unwrap();
        let before = resumed_dir.join("a-before.bin");
        let cursor = resumed_dir.join("m-cursor.bin");
        let after = resumed_dir.join("z-after.bin");
        for file in [&cursor, &after] { std::fs::write(file, b"resume data").unwrap(); }
        let after_id = physical_identity(&File::open(&after).unwrap()).unwrap();
        write_migration_checkpoint(&executor, Some(format!("dir:{}", cursor.display()))).await.unwrap();
        std::fs::write(&before, b"resume data").unwrap();
        let before_id = physical_identity(&File::open(&before).unwrap()).unwrap();
        drop(executor);
        let reopened = crate::owl::DbExecutor::new(rusqlite::Connection::open(&db).unwrap(), db);
        reconcile_private_directories_at(reopened.clone(), vec![resumed_dir]).await.unwrap();
        for identity in [before_id, after_id] {
            let count = reopened.read(move |conn| {
                conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
                let tx = crate::owl::current_snapshot_tx(conn)?;
                let page = crate::owl::literal_subjects_page_as_of(conn, IDENTITY_PROPERTY, "xsd:string", &identity, tx, None, 2).map_err(|e| e.to_string())?;
                conn.execute_batch("ROLLBACK").map_err(|e| e.to_string())?;
                Ok(page.subjects.len().to_string())
            }).await.unwrap();
            assert_eq!(count, "1");
        }
    }
    #[test]
    fn reserved_metadata_is_not_mutable_through_generic_tools() {
        assert!(references_reserved_mutation(&serde_json::json!({"class_iri": COVERAGE_CLASS})));
        assert!(references_reserved_mutation(&serde_json::json!({"iri": "foundation:File_1", "properties": [{"property_iri": IDENTITY_PROPERTY}]})));
        assert!(references_reserved_mutation(&serde_json::json!({"iri": COVERAGE_IRI})));
        assert!(references_reserved_mutation(&serde_json::json!({"iri": "foundation:File", "remove_properties": [IDENTITY_PROPERTY]})));
        assert!(!references_reserved_mutation(&serde_json::json!({"iri": "foundation:File_1", "property_iri": "rdfs:label"})));
    }
    #[test]
    fn reader_and_publisher_are_exclusive_per_inode_and_epoch() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let epoch = read_epoch().unwrap();
        let reader = begin_file_read(file.as_file(), epoch).unwrap();
        assert!(begin_internal_publish(file.as_file()).is_err());
        drop(reader);
        let publisher = begin_internal_publish(file.as_file()).unwrap();
        assert!(begin_file_read(file.as_file(), epoch).is_err());
        assert!(begin_internal_publish(file.as_file()).is_err());
        drop(publisher);
        assert!(begin_file_read(file.as_file(), epoch).is_err());
        assert!(begin_file_read(file.as_file(), read_epoch().unwrap()).is_ok());
    }

    #[test]
    fn publisher_lease_keeps_handle_alive_until_last_owner_releases_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("staged");
        std::fs::write(&path, b"synthetic").unwrap();
        let file = File::open(&path).unwrap();
        let lease = std::sync::Arc::new(begin_internal_publish(&file).unwrap());
        let identity = lease.identity().to_string();
        let second = lease.clone();
        drop(file);
        std::fs::remove_file(path).unwrap();
        drop(lease);
        assert_eq!(physical_identity(&second._file).unwrap(), identity);
        drop(second);
    }
}
