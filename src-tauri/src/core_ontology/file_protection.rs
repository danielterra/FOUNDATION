use std::{
    collections::HashMap,
    fs::File,
    sync::{Mutex, OnceLock},
};

pub const COVERAGE_IRI: &str = "foundation:FileProtectionCoverage_WhatsAppInternal";
pub const COVERAGE_CLASS: &str = "foundation:FileProtectionCoverage";
pub const IDENTITY_PROPERTY: &str = "foundation:internalFilePhysicalIdentity";
pub const PUBLICATION_STATE_PROPERTY: &str = "foundation:internalFilePublicationState";
pub const COVERAGE_PROPERTIES: &[&str] = &[
    "foundation:fileProtectionScope",
    "foundation:fileProtectionSchemaVersion",
    "foundation:fileProtectionPlatform",
    "foundation:fileProtectionVolumeRevision",
    "foundation:fileProtectionCoverageState",
    "foundation:fileProtectionCursor",
];

pub fn is_reserved_property(iri: &str) -> bool {
    iri == IDENTITY_PROPERTY
        || iri == PUBLICATION_STATE_PROPERTY
        || COVERAGE_PROPERTIES.contains(&iri)
}

pub fn is_reserved_entity(iri: &str) -> bool {
    iri == COVERAGE_IRI || iri == COVERAGE_CLASS || is_reserved_property(iri)
}

pub fn has_internal_identity(conn: &crate::owl::Connection, iri: &str) -> Result<bool, String> {
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    let page =
        crate::owl::get_property_values_page(conn, iri, IDENTITY_PROPERTY, 1, snapshot, None)?;
    Ok(!page.items.is_empty() || page.has_more)
}

pub fn references_reserved_mutation(args: &serde_json::Value) -> bool {
    match args {
        serde_json::Value::Object(fields) => fields.iter().any(|(key, value)| {
            (matches!(
                key.as_str(),
                "iri" | "new_iri" | "class_iri" | "property_iri"
            ) && value.as_str().is_some_and(is_reserved_entity))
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
            let class = Class::get(conn, COVERAGE_CLASS)
                .map_err(|error| error.to_string())?
                .ok_or("File protection class unavailable")?;
            if !class
                .super_classes
                .iter()
                .any(|parent| parent.iri == "foundation:AbstractContinuant")
            {
                return Err("Incompatible file protection class".into());
            }
        } else {
            Class::new(COVERAGE_CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "File Protection Coverage",
                    "shield",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        for (iri, domain, required) in [
            (IDENTITY_PROPERTY, "foundation:File", false),
            (PUBLICATION_STATE_PROPERTY, "foundation:File", false),
        ]
        .into_iter()
        .chain(COVERAGE_PROPERTIES.iter().map(|iri| {
            (
                *iri,
                COVERAGE_CLASS,
                *iri != "foundation:fileProtectionCursor",
            )
        })) {
            if let Some(existing) = Property::get(conn, iri).map_err(|error| error.to_string())? {
                if existing.property_type != PropertyType::DatatypeProperty
                    || existing.domains != [domain]
                    || existing.ranges != ["xsd:string"]
                {
                    return Err("Incompatible file protection property".into());
                }
            } else {
                Property::new(iri)
                    .assert(
                        conn,
                        PropertyType::DatatypeProperty,
                        iri,
                        None,
                        &[domain],
                        Some("xsd:string"),
                        None,
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
            }
            if domain == COVERAGE_CLASS {
                crate::owl::cardinality::add_class_max_cardinality(conn, domain, iri, 1, ORIGIN)
                    .map_err(|error| error.to_string())?;
                if required {
                    crate::owl::cardinality::add_class_min_cardinality(
                        conn, domain, iri, 1, ORIGIN,
                    )
                    .map_err(|error| error.to_string())?;
                }
            }
        }
        let coverage = crate::owl::Individual::new(COVERAGE_IRI);
        if !crate::owl::Individual::exists(conn, COVERAGE_IRI).map_err(|error| error.to_string())? {
            coverage
                .assert_without_icon(
                    conn,
                    COVERAGE_CLASS,
                    "Cobertura de arquivos internos",
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
            let active = crate::core_ontology::status::resolve_active_status(conn)?;
            coverage
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![crate::owl::Object::Iri(active)],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        for (predicate, value) in [
            ("foundation:fileProtectionScope", "whatsapp-internal"),
            ("foundation:fileProtectionSchemaVersion", "1"),
            ("foundation:fileProtectionPlatform", std::env::consts::OS),
            ("foundation:fileProtectionVolumeRevision", "unverified"),
            ("foundation:fileProtectionCoverageState", "building"),
        ] {
            coverage
                .replace_property_literals(
                    conn,
                    predicate,
                    vec![crate::owl::Object::Literal {
                        value: value.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod active_status_bootstrap_tests {
    #[test]
    fn bootstrap_accepts_active_fallback_and_existing_ativo() {
        for legacy in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let mut conn =
                foundation_core::eavto::initialize_db(&directory.path().join("fixture.sqlite"))
                    .unwrap();
            crate::owl::seed_icon_library(&mut conn);
            crate::owl::Individual::new("foundation:Status_1781300928499")
                .assert_without_icon(&mut conn, "foundation:Status", "Active", "fixture")
                .unwrap();
            if legacy {
                crate::owl::Individual::new("foundation:Status_1773183515321")
                    .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "fixture")
                    .unwrap();
            }
            super::sync_schema(&mut conn).unwrap();
            crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
            let expected = if legacy {
                "foundation:Status_1773183515321"
            } else {
                "foundation:Status_1781300928499"
            };
            assert_eq!(
                crate::owl::get_iri_property(&conn, super::COVERAGE_IRI, "foundation:hasStatus")
                    .unwrap()
                    .as_deref(),
                Some(expected)
            );
        }
    }
}

#[derive(Default)]
struct Entry {
    readers: usize,
    publisher: bool,
}

#[derive(Default)]
struct Registry {
    epoch: u64,
    entries: HashMap<String, Entry>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

pub fn physical_identity(file: &File) -> Result<String, String> {
    let metadata = file
        .metadata()
        .map_err(|_| "File identity unavailable".to_string())?;
    if !metadata.is_file() {
        return Err("File identity unavailable".into());
    }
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

        let mut info = FileIdInfo {
            volume_serial_number: 0,
            file_id: [0; 16],
        };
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
        let id = info
            .file_id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Ok(format!(
            "v1:windows:{:016x}:{id}",
            info.volume_serial_number
        ))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err("File identity unavailable".into())
    }
}

pub struct InternalPublishLease {
    identity: String,
    _file: File,
}

impl InternalPublishLease {
    pub fn identity(&self) -> &str {
        &self.identity
    }
}

pub fn begin_internal_publish(file: &File) -> Result<InternalPublishLease, String> {
    let identity = physical_identity(file)?;
    let held_file = file.try_clone().map_err(|_| "File identity unavailable")?;
    let mut registry = registry()
        .lock()
        .map_err(|_| "File protection unavailable")?;
    let entry = registry.entries.entry(identity.clone()).or_default();
    if entry.publisher || entry.readers != 0 {
        return Err("File is in use".into());
    }
    entry.publisher = true;
    registry.epoch = registry.epoch.wrapping_add(1);
    Ok(InternalPublishLease {
        identity,
        _file: held_file,
    })
}

impl Drop for InternalPublishLease {
    fn drop(&mut self) {
        if let Ok(mut registry) = registry().lock() {
            if let Some(entry) = registry.entries.get_mut(&self.identity) {
                entry.publisher = false;
            }
            if registry
                .entries
                .get(&self.identity)
                .is_some_and(|entry| !entry.publisher && entry.readers == 0)
            {
                registry.entries.remove(&self.identity);
            }
            registry.epoch = registry.epoch.wrapping_add(1);
        }
    }
}

pub struct FileReadLease {
    identity: String,
}

pub fn read_epoch() -> Result<u64, String> {
    registry()
        .lock()
        .map(|registry| registry.epoch)
        .map_err(|_| "File protection unavailable".into())
}

// @story foundation:UserStory_1794857495179
// @ac foundation:AcceptanceCriterion_1796109836556
pub fn begin_file_read(file: &File, _expected_epoch: u64) -> Result<FileReadLease, String> {
    let identity = physical_identity(file)?;
    let mut registry = registry()
        .lock()
        .map_err(|_| "File protection unavailable")?;
    let entry = registry.entries.entry(identity.clone()).or_default();
    if entry.publisher {
        return Err("File is in use".into());
    }
    entry.readers = entry
        .readers
        .checked_add(1)
        .ok_or("File protection unavailable")?;
    Ok(FileReadLease { identity })
}

impl Drop for FileReadLease {
    fn drop(&mut self) {
        if let Ok(mut registry) = registry().lock() {
            if let Some(entry) = registry.entries.get_mut(&self.identity) {
                entry.readers = entry.readers.saturating_sub(1);
            }
            if registry
                .entries
                .get(&self.identity)
                .is_some_and(|entry| !entry.publisher && entry.readers == 0)
            {
                registry.entries.remove(&self.identity);
            }
        }
    }
}

/// Registers the physical identity of files left in the private WhatsApp
/// directories, including crash orphans. It never opens or removes content.
pub async fn reconcile_private_directories(
    executor: crate::owl::DbExecutor,
) -> Result<usize, String> {
    let mut roots = crate::paths::whatsapp_private_roots()
        .map(|name| crate::paths::whatsapp_private_dir(name))
        .to_vec();
    roots.extend(
        crate::paths::whatsapp_private_roots()
            .map(|name| crate::paths::attachments_dir().join(name)),
    );
    let count = reconcile_private_directories_at(executor.clone(), roots.to_vec()).await?;
    Ok(count + reconcile_legacy_references(&executor).await?)
}

async fn reconcile_private_directories_at(
    executor: crate::owl::DbExecutor,
    roots: Vec<std::path::PathBuf>,
) -> Result<usize, String> {
    let saved = executor
        .read(|conn| {
            crate::owl::get_literal_property(conn, COVERAGE_IRI, "foundation:fileProtectionCursor")
                .map(|value| value.unwrap_or_default())
                .map_err(|error| error.to_string())
        })
        .await?;
    let legacy_in_progress = saved.starts_with("legacy:");
    let cursor = if saved.is_empty() || legacy_in_progress {
        None
    } else {
        Some(
            saved
                .strip_prefix("dir:")
                .ok_or("Private directory cursor is invalid")?
                .to_string(),
        )
    };
    let count =
        scan_private_directory_pass(executor.clone(), roots.clone(), cursor, !legacy_in_progress)
            .await?;
    scan_private_directory_pass(executor.clone(), roots, None, !legacy_in_progress).await?;
    if !legacy_in_progress {
        write_migration_checkpoint(&executor, None).await?;
    }
    Ok(count)
}

async fn scan_private_directory_pass(
    executor: crate::owl::DbExecutor,
    mut roots: Vec<std::path::PathBuf>,
    cursor: Option<String>,
    checkpoint: bool,
) -> Result<usize, String> {
    let (send, mut receive) = tokio::sync::mpsc::channel::<Vec<std::path::PathBuf>>(2);
    let scanner = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut skipping = cursor
            .as_ref()
            .is_some_and(|path| std::path::Path::new(path).exists());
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
            if metadata.file_type().is_symlink() {
                return Err("Private directory contains an unverified link".into());
            }
            if metadata.is_dir() {
                let mut entries = std::fs::read_dir(&path)
                    .map_err(|_| "Private directory cannot be inspected")?
                    .map(|entry| {
                        entry
                            .map(|entry| entry.path())
                            .map_err(|_| "Private directory cannot be inspected")
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                entries.sort();
                entries.reverse();
                pending.extend(entries);
            } else if metadata.is_file() {
                let text = path
                    .to_str()
                    .ok_or("Private file path is not representable")?;
                if skipping {
                    if cursor.as_deref() == Some(text) {
                        skipping = false;
                    }
                    continue;
                }
                paths.push(path);
                if paths.len() == 64 {
                    send.blocking_send(std::mem::take(&mut paths))
                        .map_err(|_| "Private file scan interrupted")?;
                }
            } else {
                return Err("Private directory contains an unverified entry".into());
            }
        }
        if skipping {
            return Err("Private directory changed during resumption".into());
        }
        if !paths.is_empty() {
            send.blocking_send(paths)
                .map_err(|_| "Private file scan interrupted")?;
        }
        Ok(())
    });
    let mut registered = 0;
    while let Some(paths) = receive.recv().await {
        let next = paths
            .last()
            .and_then(|path| path.to_str())
            .ok_or("Private file path is not representable")?
            .to_string();
        registered += reconcile_private_paths(executor.clone(), paths).await?;
        if checkpoint {
            write_migration_checkpoint(&executor, Some(format!("dir:{next}"))).await?;
        }
    }
    scanner.await.map_err(|_| "Private file scan failed")??;
    Ok(registered)
}

async fn write_migration_checkpoint(
    executor: &crate::owl::DbExecutor,
    checkpoint: Option<String>,
) -> Result<(), String> {
    executor
        .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            let values = checkpoint
                .into_iter()
                .map(|value| crate::owl::Object::Literal {
                    value,
                    datatype: Some("xsd:string".into()),
                    language: None,
                })
                .collect();
            crate::owl::Individual::new(COVERAGE_IRI)
                .replace_property_literals(
                    conn,
                    "foundation:fileProtectionCursor",
                    values,
                    "file_protection_migration",
                )
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

async fn reconcile_private_paths(
    executor: crate::owl::DbExecutor,
    paths: Vec<std::path::PathBuf>,
) -> Result<usize, String> {
    use sha2::{Digest, Sha256};
    let mut registered = 0;
    for path in paths {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options
            .open(&path)
            .map_err(|_| "Private file cannot be opened")?;
        let lease = begin_internal_publish(&file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let opened = file
                .metadata()
                .map_err(|_| "Private file identity unavailable")?;
            let at_path = std::fs::symlink_metadata(&path)
                .map_err(|_| "Private file identity unavailable")?;
            if !at_path.file_type().is_file()
                || opened.dev() != at_path.dev()
                || opened.ino() != at_path.ino()
            {
                return Err("Private file changed during migration".into());
            }
        }
        let identity = lease.identity().to_owned();
        let digest = Sha256::digest(format!("File\0internal-file-identity\0{identity}").as_bytes());
        let marker = format!(
            "foundation:File_{}",
            digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        let lookup_identity = identity.clone();
        let marker_state = executor
            .read(move |conn| {
                conn.execute_batch("BEGIN")
                    .map_err(|error| error.to_string())?;
                let result = (|| -> Result<&'static str, String> {
                    let snapshot = crate::owl::current_snapshot_tx(conn)?;
                    let page = crate::owl::literal_subjects_page_as_of(
                        conn,
                        IDENTITY_PROPERTY,
                        "xsd:string",
                        &lookup_identity,
                        snapshot,
                        None,
                        2,
                    )
                    .map_err(|error| error.to_string())?;
                    if page.has_incompatible_datatype {
                        return Err("Private file identity is malformed".into());
                    }
                    if page.has_more {
                        return Err("Private file identity is ambiguous".into());
                    }
                    let Some(subject) = page.subjects.first() else {
                        return Ok("new");
                    };
                    if crate::owl::get_literal_property(conn, subject, IDENTITY_PROPERTY)
                        .map_err(|error| error.to_string())?
                        .as_deref()
                        != Some(lookup_identity.as_str())
                    {
                        return Err("Private file identity conflict".into());
                    }
                    match crate::owl::get_literal_property(
                        conn,
                        subject,
                        PUBLICATION_STATE_PROPERTY,
                    )
                    .map_err(|error| error.to_string())?
                    .as_deref()
                    {
                        Some("pending" | "published") => Ok("ready"),
                        None => Ok("repair"),
                        Some(_) => Err("Private file publication state invalid".into()),
                    }
                })();
                conn.execute_batch("ROLLBACK")
                    .map_err(|error| error.to_string())?;
                result.map(str::to_owned)
            })
            .await?;
        if marker_state == "ready" {
            drop(lease);
            drop(file);
            registered += 1;
            continue;
        }
        executor
            .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
                crate::owl::with_transaction(conn, |conn| {
                    let snapshot = crate::owl::current_snapshot_tx(conn)?;
                    let page = crate::owl::literal_subjects_page_as_of(
                        conn,
                        IDENTITY_PROPERTY,
                        "xsd:string",
                        &identity,
                        snapshot,
                        None,
                        2,
                    )
                    .map_err(|error| error.to_string())?;
                    if page.has_incompatible_datatype {
                        return Err("Private file identity is malformed".into());
                    }
                    if page.has_more {
                        return Err("Private file identity is ambiguous".into());
                    }
                    if page.subjects.is_empty() {
                        let entity = crate::owl::Individual::new(&marker);
                        if crate::owl::Individual::exists(conn, &marker)
                            .map_err(|error| error.to_string())?
                        {
                            return Err("Private file marker conflict".into());
                        }
                        entity
                            .assert_without_icon(
                                conn,
                                "foundation:File",
                                "Arquivo interno",
                                "file_protection_migration",
                            )
                            .map_err(|error| error.to_string())?;
                        let active = crate::core_ontology::status::resolve_active_status(conn)?;
                        entity
                            .add_property(
                                conn,
                                "foundation:hasStatus",
                                vec![crate::owl::Object::Iri(active)],
                                "file_protection_migration",
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                IDENTITY_PROPERTY,
                                vec![crate::owl::Object::Literal {
                                    value: identity,
                                    datatype: Some("xsd:string".into()),
                                    language: None,
                                }],
                                "file_protection_migration",
                            )
                            .map_err(|error| error.to_string())?;
                        entity
                            .add_property(
                                conn,
                                PUBLICATION_STATE_PROPERTY,
                                vec![crate::owl::Object::Literal {
                                    value: "pending".into(),
                                    datatype: Some("xsd:string".into()),
                                    language: None,
                                }],
                                "file_protection_migration",
                            )
                            .map_err(|error| error.to_string())?;
                    } else {
                        for subject in page.subjects {
                            if crate::owl::get_literal_property(conn, &subject, IDENTITY_PROPERTY)
                                .map_err(|error| error.to_string())?
                                .as_deref()
                                != Some(identity.as_str())
                            {
                                return Err("Private file identity conflict".into());
                            }
                            match crate::owl::get_literal_property(
                                conn,
                                &subject,
                                PUBLICATION_STATE_PROPERTY,
                            )
                            .map_err(|error| error.to_string())?
                            .as_deref()
                            {
                                Some("pending" | "published") => {}
                                None => crate::owl::Individual::new(&subject)
                                    .add_property(
                                        conn,
                                        PUBLICATION_STATE_PROPERTY,
                                        vec![crate::owl::Object::Literal {
                                            value: "pending".into(),
                                            datatype: Some("xsd:string".into()),
                                            language: None,
                                        }],
                                        "file_protection_migration",
                                    )
                                    .map_err(|error| error.to_string())?,
                                Some(_) => {
                                    return Err("Private file publication state invalid".into())
                                }
                            }
                        }
                    }
                    Ok(String::new())
                })
            })
            .await?;
        drop(lease);
        drop(file);
        registered += 1;
    }
    Ok(registered)
}

async fn reconcile_legacy_references(executor: &crate::owl::DbExecutor) -> Result<usize, String> {
    let saved = executor
        .read(|conn| {
            crate::owl::get_literal_property(conn, COVERAGE_IRI, "foundation:fileProtectionCursor")
                .map(|value| value.unwrap_or_default())
                .map_err(|error| error.to_string())
        })
        .await?;
    let after = if saved.is_empty() {
        None
    } else {
        Some(
            saved
                .strip_prefix("legacy:")
                .ok_or("Private file migration cursor is invalid")?
                .to_string(),
        )
    };
    let count = reconcile_legacy_reference_pass(executor, after).await?;
    reconcile_legacy_reference_pass(executor, None).await?;
    Ok(count)
}

async fn reconcile_legacy_reference_pass(
    executor: &crate::owl::DbExecutor,
    mut after: Option<String>,
) -> Result<usize, String> {
    let mut registered = 0;
    loop {
        let cursor = after.clone();
        let result = executor.read(move |conn| {
            conn.execute_batch("BEGIN").map_err(|error| error.to_string())?;
            let result = (|| -> Result<serde_json::Value, String> {
                let snapshot = crate::owl::current_snapshot_tx(conn)?;
                let predicates = ["foundation:whatsappMessageRawPayload", "foundation:whatsappStatusRawPayload", "foundation:whatsappQuotedSnapshot", "foundation:rawFile"].map(str::to_owned);
                let page = crate::owl::class_or_predicate_subjects_page_as_of(conn, "rdf:type", COVERAGE_CLASS, &predicates, cursor.as_deref(), 100, snapshot).map_err(|error| error.to_string())?;
        let mut found = Vec::<serde_json::Value>::new();
        let mut found_files = std::collections::HashSet::<String>::new();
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
                            let referenced = value.object.as_iri().ok_or("Legacy private file reference is malformed")?;
                            let file = crate::owl::get_iri_property(conn, referenced, "foundation:rawFile")
                                .map_err(|error| error.to_string())?
                                .unwrap_or_else(|| referenced.to_owned());
                            if !found_files.insert(file.to_owned()) { continue; }
                            let path = crate::owl::get_literal_property(conn, &file, "foundation:filePath").map_err(|error| error.to_string())?.ok_or("Legacy private file path is unavailable")?;
                            let hash = crate::owl::get_literal_property(conn, &file, "foundation:fileHash").map_err(|error| error.to_string())?;
                            let size = crate::owl::get_literal_property(conn, &file, "foundation:fileSize").map_err(|error| error.to_string())?;
                            found.push(serde_json::json!({"file": file, "path": path, "hash": hash, "size": size}));
                        }
                    }
                }
                Ok(serde_json::json!({"paths": found, "next": if page.has_more { page.subjects.last() } else { None }}))
            })();
            conn.execute_batch("ROLLBACK").map_err(|error| error.to_string())?;
            result.and_then(|value| serde_json::to_string(&value).map_err(|error| error.to_string()))
        }).await?;
        let value: serde_json::Value =
            serde_json::from_str(&result).map_err(|error| error.to_string())?;
        for item in value["paths"]
            .as_array()
            .ok_or("Legacy file page malformed")?
        {
            let file = item["file"]
                .as_str()
                .ok_or("Legacy file reference malformed")?
                .to_owned();
            let stored = item["path"]
                .as_str()
                .ok_or("Legacy file path malformed")?
                .to_owned();
            let resolved = crate::paths::resolve_path(&stored);
            if crate::paths::legacy_whatsapp_private_file(&resolved).is_some() {
                migrate_legacy_private_file(
                    executor,
                    file,
                    stored,
                    item["hash"].as_str().map(str::to_owned),
                    item["size"]
                        .as_str()
                        .and_then(|value| value.parse::<u64>().ok())
                        .or_else(|| item["size"].as_u64()),
                )
                .await?;
                registered += 1;
            } else {
                registered += reconcile_private_paths(executor.clone(), vec![resolved]).await?;
            }
        }
        after = value["next"].as_str().map(str::to_owned);
        let checkpoint = after.as_ref().map(|subject| format!("legacy:{subject}"));
        executor
            .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
                let values = checkpoint
                    .into_iter()
                    .map(|value| crate::owl::Object::Literal {
                        value,
                        datatype: Some("xsd:string".into()),
                        language: None,
                    })
                    .collect();
                crate::owl::Individual::new(COVERAGE_IRI)
                    .replace_property_literals(
                        conn,
                        "foundation:fileProtectionCursor",
                        values,
                        "file_protection_migration",
                    )
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await?;
        if after.is_none() {
            break;
        }
    }
    Ok(registered)
}

/// Move one linked private WhatsApp file from the legacy Documents tree to
/// app-local storage. The ontology locator changes only after a verified,
/// durable destination exists; the legacy copy is removed only after readback.
async fn migrate_legacy_private_file(
    executor: &crate::owl::DbExecutor,
    file_iri: String,
    stored_path: String,
    expected_hash: Option<String>,
    expected_size: Option<u64>,
) -> Result<(), String> {
    let source = crate::paths::resolve_path(&stored_path);
    let Some((root, filename)) = crate::paths::legacy_whatsapp_private_file(&source) else {
        return Err("Legacy private file location is invalid".into());
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut source_file = options
        .open(&source)
        .map_err(|_| "Legacy private file cannot be opened")?;
    let lease = begin_internal_publish(&source_file)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = source_file
            .metadata()
            .map_err(|_| "Legacy private file identity unavailable")?;
        let at_path = std::fs::symlink_metadata(&source)
            .map_err(|_| "Legacy private file identity unavailable")?;
        if !at_path.file_type().is_file()
            || opened.dev() != at_path.dev()
            || opened.ino() != at_path.ino()
        {
            return Err("Legacy private file changed during migration".into());
        }
    }
    let mut source_bytes = Vec::new();
    std::io::Read::read_to_end(&mut source_file, &mut source_bytes)
        .map_err(|_| "Legacy private file cannot be read")?;
    let digest = crate::files::sha256_hex(&source_bytes);
    let size = source_bytes.len() as u64;
    if expected_hash
        .as_deref()
        .is_some_and(|expected| expected != digest)
        || expected_size.is_some_and(|expected| expected != size)
    {
        return Err("Legacy private file integrity mismatch".into());
    }

    let target_dir = crate::paths::ensure_whatsapp_private_dir(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        match std::fs::DirBuilder::new().mode(0o700).create(&target_dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err("New private file directory unavailable".into()),
        }
        let metadata = std::fs::symlink_metadata(&target_dir)
            .map_err(|_| "New private file directory unavailable")?;
        if !metadata.file_type().is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err("New private file directory is not private".into());
        }
    }
    let target = target_dir.join(filename);
    if target.exists() {
        verify_private_copy(&target, &digest, size)?;
    } else {
        let cache_dir = crate::paths::ensure_whatsapp_staging_dir()?;
        let cache_stage = cache_dir.join(format!("migration-{}", uuid::Uuid::new_v4()));
        let temporary = target_dir.join(format!(".publish-{}", uuid::Uuid::new_v4()));
        let publish = (|| -> Result<(), String> {
            use std::io::Write;
            let mut cache_options = std::fs::OpenOptions::new();
            cache_options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                cache_options.mode(0o600);
            }
            let mut cache_file = cache_options
                .open(&cache_stage)
                .map_err(|_| "Private migration cache staging failed")?;
            cache_file
                .write_all(&source_bytes)
                .map_err(|_| "Private migration cache write failed")?;
            cache_file
                .sync_all()
                .map_err(|_| "Private migration cache sync failed")?;
            verify_private_copy(&cache_stage, &digest, size)?;
            let mut create = std::fs::OpenOptions::new();
            create.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                create.mode(0o600);
            }
            let mut out = create
                .open(&temporary)
                .map_err(|_| "Private migration staging failed")?;
            let mut cache_source = std::fs::File::open(&cache_stage)
                .map_err(|_| "Private migration cache unavailable")?;
            std::io::copy(&mut cache_source, &mut out)
                .map_err(|_| "Private migration copy failed")?;
            out.sync_all()
                .map_err(|_| "Private migration sync failed")?;
            verify_private_copy(&temporary, &digest, size)?;
            match std::fs::hard_link(&temporary, &target) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    verify_private_copy(&target, &digest, size)?
                }
                Err(_) => return Err("Private migration publication failed".into()),
            }
            std::fs::remove_file(&temporary)
                .map_err(|_| "Private migration staging cleanup failed")?;
            std::fs::File::open(&target_dir)
                .and_then(|directory| directory.sync_all())
                .map_err(|_| "Private migration directory sync failed")?;
            Ok(())
        })();
        if publish.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        let _ = std::fs::remove_file(&cache_stage);
        publish?;
    }
    let locator = crate::paths::to_portable_path(&target);
    let update_iri = file_iri.clone();
    let update_locator = locator.clone();
    let update_hash = digest.clone();
    executor
        .write_with_priority(crate::write_priority::BACKGROUND, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let file = crate::owl::Individual::new(&update_iri);
                let current =
                    crate::owl::get_literal_property(conn, &update_iri, "foundation:filePath")
                        .map_err(|error| error.to_string())?;
                if current.as_deref() != Some(stored_path.as_str())
                    && current.as_deref() != Some(update_locator.as_str())
                {
                    return Err("Private file locator changed during migration".into());
                }
                if current.as_deref() != Some(update_locator.as_str()) {
                    file.replace_property_literals(
                        conn,
                        "foundation:filePath",
                        vec![crate::owl::Object::Literal {
                            value: update_locator.clone(),
                            datatype: Some("xsd:anyURI".into()),
                            language: None,
                        }],
                        "whatsapp_private_file_migration",
                    )
                    .map_err(|error| error.to_string())?;
                }
                let hash =
                    crate::owl::get_literal_property(conn, &update_iri, "foundation:fileHash")
                        .map_err(|error| error.to_string())?;
                if hash.as_deref().is_some_and(|stored| stored != update_hash) {
                    return Err("Private file hash changed during migration".into());
                }
                if hash.is_none() {
                    file.add_property(
                        conn,
                        "foundation:fileHash",
                        vec![crate::owl::Object::Literal {
                            value: update_hash.clone(),
                            datatype: Some("xsd:string".into()),
                            language: None,
                        }],
                        "whatsapp_private_file_migration",
                    )
                    .map_err(|error| error.to_string())?;
                }
                if crate::owl::get_literal_property(conn, &update_iri, "foundation:fileSize")
                    .map_err(|error| error.to_string())?
                    .is_none()
                {
                    file.add_property(
                        conn,
                        "foundation:fileSize",
                        vec![crate::owl::Object::Integer(size as i64)],
                        "whatsapp_private_file_migration",
                    )
                    .map_err(|error| error.to_string())?;
                }
                Ok(String::new())
            })
        })
        .await?;
    let readback_iri = file_iri.clone();
    let readback_locator = locator.clone();
    let confirmed = executor
        .read(move |conn| {
            Ok(
                crate::owl::get_literal_property(conn, &readback_iri, "foundation:filePath")
                    .map_err(|error| error.to_string())?
                    .as_deref()
                    == Some(readback_locator.as_str()),
            )
        })
        .await?;
    if !confirmed {
        return Err("Private file migration readback failed".into());
    }
    // Publisher lease prevents new readers of the old inode, and its acquisition
    // already waited until existing leases had drained.
    if std::fs::remove_file(&source).is_err() {
        crate::commands::log_backend("warn", "[FILE-PROTECTION] Verified legacy WhatsApp copy could not be removed after locator readback");
    }
    drop(lease);
    drop(source_file);
    Ok(())
}

fn verify_private_copy(
    path: &std::path::Path,
    expected_hash: &str,
    expected_size: u64,
) -> Result<(), String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| "Private migration target unavailable")?;
    if !metadata.file_type().is_file() || metadata.len() != expected_size {
        return Err("Private migration target integrity mismatch".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("Private migration target permissions invalid".into());
        }
    }
    let bytes = std::fs::read(path).map_err(|_| "Private migration target cannot be read")?;
    if crate::files::sha256_hex(&bytes) != expected_hash {
        return Err("Private migration target integrity mismatch".into());
    }
    Ok(())
}

pub fn start_reconciliation(executor: crate::owl::DbExecutor) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        struct RunningGuard;
        impl Drop for RunningGuard {
            fn drop(&mut self) {
                RUNNING.store(false, Ordering::Release);
            }
        }
        let _guard = RunningGuard;
        loop {
            match reconcile_private_directories(executor.clone()).await {
                Ok(_) => {
                    crate::commands::log_backend("info", "[FILE-PROTECTION] Reconciliation pass finished; coverage remains unverified");
                    break;
                }
                Err(error) => crate::commands::log_backend(
                    "warn",
                    &format!("[FILE-PROTECTION] Reconciliation incomplete; retrying: {error}"),
                ),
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

        assert_eq!(
            reconcile_private_directories_at(executor.clone(), vec![private.clone()])
                .await
                .unwrap(),
            1
        );
        let identity_for_read = identity.clone();
        let state_tx = executor
            .read(move |conn| {
                conn.execute_batch("BEGIN")
                    .map_err(|error| error.to_string())?;
                let snapshot = crate::owl::current_snapshot_tx(conn)?;
                let marker = crate::owl::literal_subjects_page_as_of(
                    conn,
                    IDENTITY_PROPERTY,
                    "xsd:string",
                    &identity_for_read,
                    snapshot,
                    None,
                    2,
                )
                .map_err(|error| error.to_string())?
                .subjects
                .into_iter()
                .next()
                .ok_or("Private file marker missing")?;
                let state = crate::owl::get_property_values_page(
                    conn,
                    &marker,
                    PUBLICATION_STATE_PROPERTY,
                    1,
                    snapshot,
                    None,
                )
                .map_err(|error| error.to_string())?;
                conn.execute_batch("ROLLBACK")
                    .map_err(|error| error.to_string())?;
                state
                    .items
                    .first()
                    .map(|triple| triple.tx)
                    .ok_or_else(|| "Publication state missing".to_string())
            })
            .await
            .unwrap();

        assert_eq!(
            reconcile_private_directories_at(executor.clone(), vec![private])
                .await
                .unwrap(),
            1
        );
        let state_tx_after_retry = executor
            .read(move |conn| {
                conn.execute_batch("BEGIN")
                    .map_err(|error| error.to_string())?;
                let snapshot = crate::owl::current_snapshot_tx(conn)?;
                let marker = crate::owl::literal_subjects_page_as_of(
                    conn,
                    IDENTITY_PROPERTY,
                    "xsd:string",
                    &identity,
                    snapshot,
                    None,
                    2,
                )
                .map_err(|error| error.to_string())?
                .subjects
                .into_iter()
                .next()
                .ok_or("Private file marker missing")?;
                let state = crate::owl::get_property_values_page(
                    conn,
                    &marker,
                    PUBLICATION_STATE_PROPERTY,
                    1,
                    snapshot,
                    None,
                )
                .map_err(|error| error.to_string())?;
                conn.execute_batch("ROLLBACK")
                    .map_err(|error| error.to_string())?;
                state
                    .items
                    .first()
                    .map(|triple| triple.tx)
                    .ok_or_else(|| "Publication state missing".to_string())
            })
            .await
            .unwrap();
        assert_eq!(state_tx_after_retry, state_tx);
    }

    #[tokio::test]
    async fn private_orphan_is_registered_idempotently_without_reading_content() {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("migration.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&db).unwrap();
        crate::owl::Individual::new("foundation:TestActiveStatus")
            .assert_without_icon(&mut conn, "foundation:Status", "Ativo", "test")
            .unwrap();
        sync_schema(&mut conn).unwrap();
        let private = directory.path().join("private");
        std::fs::create_dir(&private).unwrap();
        let path = private.join("orphan.bin");
        std::fs::write(&path, b"synthetic orphan").unwrap();
        let identity = physical_identity(&File::open(&path).unwrap()).unwrap();
        let executor = crate::owl::DbExecutor::new(conn, db.clone());
        assert_eq!(
            reconcile_private_directories_at(executor.clone(), vec![private.clone()])
                .await
                .unwrap(),
            1
        );
        let identity_for_state = identity.clone();
        let marker_state_tx = executor
            .read(move |conn| {
                conn.execute_batch("BEGIN")
                    .map_err(|error| error.to_string())?;
                let snapshot = crate::owl::current_snapshot_tx(conn)?;
                let marker = crate::owl::literal_subjects_page_as_of(
                    conn,
                    IDENTITY_PROPERTY,
                    "xsd:string",
                    &identity_for_state,
                    snapshot,
                    None,
                    2,
                )
                .map_err(|error| error.to_string())?
                .subjects
                .into_iter()
                .next()
                .ok_or("Private file marker missing")?;
                let state = crate::owl::get_property_values_page(
                    conn,
                    &marker,
                    PUBLICATION_STATE_PROPERTY,
                    1,
                    snapshot,
                    None,
                )
                .map_err(|error| error.to_string())?;
                conn.execute_batch("ROLLBACK")
                    .map_err(|error| error.to_string())?;
                state
                    .items
                    .first()
                    .map(|triple| triple.tx)
                    .ok_or_else(|| "Publication state missing".to_string())
            })
            .await
            .unwrap();
        assert_eq!(
            reconcile_private_directories_at(executor.clone(), vec![private])
                .await
                .unwrap(),
            1
        );
        let result = executor
            .read(move |conn| {
                conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
                let tx = crate::owl::current_snapshot_tx(conn)?;
                let page = crate::owl::literal_subjects_page_as_of(
                    conn,
                    IDENTITY_PROPERTY,
                    "xsd:string",
                    &identity,
                    tx,
                    None,
                    2,
                )
                .map_err(|e| e.to_string())?;
                let state = page
                    .subjects
                    .first()
                    .map(|subject| {
                        crate::owl::get_literal_property(conn, subject, PUBLICATION_STATE_PROPERTY)
                    })
                    .transpose()
                    .map_err(|e| e.to_string())?
                    .flatten();
                let marker = page.subjects.first().ok_or("Private file marker missing")?;
                let state_page = crate::owl::get_property_values_page(
                    conn,
                    marker,
                    PUBLICATION_STATE_PROPERTY,
                    1,
                    tx,
                    None,
                )
                .map_err(|error| error.to_string())?;
                conn.execute_batch("ROLLBACK").map_err(|e| e.to_string())?;
                let state_tx = state_page
                    .items
                    .first()
                    .map(|triple| triple.tx)
                    .ok_or_else(|| "Publication state missing".to_string())?;
                Ok((page.subjects.len(), state.unwrap_or_default(), state_tx))
            })
            .await
            .unwrap();
        assert_eq!(result.0, 1);
        assert_eq!(result.1, "pending");
        assert_eq!(result.2, marker_state_tx);
        assert_eq!(std::fs::read(path).unwrap(), b"synthetic orphan");

        let legacy = directory.path().join("legacy-outside-private.bin");
        std::fs::write(&legacy, b"legacy private data").unwrap();
        let legacy_identity = physical_identity(&File::open(&legacy).unwrap()).unwrap();
        let legacy_path = legacy.to_string_lossy().to_string();
        executor
            .write(move |conn| {
                crate::core_ontology::whatsapp::sync_schema(conn)?;
                let file = crate::owl::Individual::new("foundation:LegacyRawTestFile");
                file.assert_without_icon(conn, "foundation:File", "Legacy raw", "test")
                    .map_err(|e| e.to_string())?;
                file.add_property(
                    conn,
                    "foundation:filePath",
                    vec![crate::owl::Object::Literal {
                        value: legacy_path,
                        datatype: Some("xsd:anyURI".into()),
                        language: None,
                    }],
                    "test",
                )
                .map_err(|e| e.to_string())?;
                let message = crate::owl::Individual::new("foundation:LegacyRawTestMessage");
                message
                    .assert_without_icon(conn, "foundation:WhatsAppMessage", "Message", "test")
                    .map_err(|e| e.to_string())?;
                message
                    .add_property(
                        conn,
                        "foundation:whatsappMessageRawPayload",
                        vec![crate::owl::Object::Iri(
                            "foundation:LegacyRawTestFile".into(),
                        )],
                        "test",
                    )
                    .map_err(|e| e.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();
        assert!(reconcile_legacy_references(&executor).await.unwrap() >= 1);
        let found = executor
            .read(move |conn| {
                conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
                let tx = crate::owl::current_snapshot_tx(conn)?;
                let page = crate::owl::literal_subjects_page_as_of(
                    conn,
                    IDENTITY_PROPERTY,
                    "xsd:string",
                    &legacy_identity,
                    tx,
                    None,
                    2,
                )
                .map_err(|e| e.to_string())?;
                conn.execute_batch("ROLLBACK").map_err(|e| e.to_string())?;
                Ok(page.subjects.len().to_string())
            })
            .await
            .unwrap();
        assert_eq!(found, "1");
        assert_eq!(std::fs::read(legacy).unwrap(), b"legacy private data");

        let resumed_dir = directory.path().join("resume");
        std::fs::create_dir(&resumed_dir).unwrap();
        let before = resumed_dir.join("a-before.bin");
        let cursor = resumed_dir.join("m-cursor.bin");
        let after = resumed_dir.join("z-after.bin");
        for file in [&cursor, &after] {
            std::fs::write(file, b"resume data").unwrap();
        }
        let after_id = physical_identity(&File::open(&after).unwrap()).unwrap();
        write_migration_checkpoint(&executor, Some(format!("dir:{}", cursor.display())))
            .await
            .unwrap();
        std::fs::write(&before, b"resume data").unwrap();
        let before_id = physical_identity(&File::open(&before).unwrap()).unwrap();
        drop(executor);
        let reopened = crate::owl::DbExecutor::new(rusqlite::Connection::open(&db).unwrap(), db);
        reconcile_private_directories_at(reopened.clone(), vec![resumed_dir])
            .await
            .unwrap();
        for identity in [before_id, after_id] {
            let count = reopened
                .read(move |conn| {
                    conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
                    let tx = crate::owl::current_snapshot_tx(conn)?;
                    let page = crate::owl::literal_subjects_page_as_of(
                        conn,
                        IDENTITY_PROPERTY,
                        "xsd:string",
                        &identity,
                        tx,
                        None,
                        2,
                    )
                    .map_err(|e| e.to_string())?;
                    conn.execute_batch("ROLLBACK").map_err(|e| e.to_string())?;
                    Ok(page.subjects.len().to_string())
                })
                .await
                .unwrap();
            assert_eq!(count, "1");
        }
    }
    #[test]
    fn reserved_metadata_is_not_mutable_through_generic_tools() {
        assert!(references_reserved_mutation(
            &serde_json::json!({"class_iri": COVERAGE_CLASS})
        ));
        assert!(references_reserved_mutation(
            &serde_json::json!({"iri": "foundation:File_1", "properties": [{"property_iri": IDENTITY_PROPERTY}]})
        ));
        assert!(references_reserved_mutation(
            &serde_json::json!({"iri": COVERAGE_IRI})
        ));
        assert!(references_reserved_mutation(
            &serde_json::json!({"iri": "foundation:File", "remove_properties": [IDENTITY_PROPERTY]})
        ));
        assert!(!references_reserved_mutation(
            &serde_json::json!({"iri": "foundation:File_1", "property_iri": "rdfs:label"})
        ));
    }
    #[test]
    fn reader_and_publisher_are_exclusive_per_inode_without_global_false_conflicts() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let epoch = read_epoch().unwrap();
        let reader = begin_file_read(file.as_file(), epoch).unwrap();
        assert!(begin_internal_publish(file.as_file()).is_err());
        drop(reader);
        let publisher = begin_internal_publish(file.as_file()).unwrap();
        assert!(begin_file_read(file.as_file(), epoch).is_err());
        assert!(begin_internal_publish(file.as_file()).is_err());
        drop(publisher);
        assert!(begin_file_read(file.as_file(), epoch).is_ok());

        let other = tempfile::NamedTempFile::new().unwrap();
        let stale_epoch = read_epoch().unwrap();
        let unrelated_publisher = begin_internal_publish(other.as_file()).unwrap();
        drop(unrelated_publisher);
        assert!(begin_file_read(file.as_file(), stale_epoch).is_ok());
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

/// Reject a bulk retraction that would change protected identities or their links.
pub fn check_bulk_retraction(conn: &crate::owl::Connection, iris: &[String]) -> Result<(), String> {
    if iris.iter().any(|iri| is_reserved_entity(iri)) {
        return Err("System file protection metadata cannot be changed by this tool".into());
    }
    let reserved: Vec<&str> = [
        COVERAGE_CLASS, COVERAGE_IRI, IDENTITY_PROPERTY, PUBLICATION_STATE_PROPERTY,
    ].into_iter().chain(COVERAGE_PROPERTIES.iter().copied()).collect();
    for chunk in iris.chunks(400) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM triples WHERE predicate = ? AND is_current = 1 AND retracted = 0 AND subject IN ({placeholders}))"
        );
        let protected = conn.query_row(
            &sql,
            rusqlite::params_from_iter(std::iter::once(IDENTITY_PROPERTY).chain(chunk.iter().map(String::as_str))),
            |row| row.get::<_, bool>(0),
        ).map_err(|error| error.to_string())?;
        if protected {
            return Err("System file protection metadata cannot be changed by this tool".into());
        }
        // Retraction removes incoming links. Preserve protected owners as well.
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM triples edge
             WHERE edge.object IN ({placeholders}) AND edge.object_type = 'iri'
               AND edge.is_current = 1 AND edge.retracted = 0
               AND (EXISTS(SELECT 1 FROM triples identity
                    WHERE identity.subject = edge.subject AND identity.predicate = ?
                      AND identity.is_current = 1 AND identity.retracted = 0)
                    OR edge.subject IN ({reserved})) )",
            reserved = vec!["?"; reserved.len()].join(","),
        );
        let protected_owner = conn.query_row(
            &sql,
            rusqlite::params_from_iter(chunk.iter().map(String::as_str)
                .chain(std::iter::once(IDENTITY_PROPERTY)).chain(reserved.iter().copied())),
            |row| row.get::<_, bool>(0),
        ).map_err(|error| error.to_string())?;
        if protected_owner {
            return Err("Retraction would change protected file metadata".into());
        }
    }
    Ok(())
}
