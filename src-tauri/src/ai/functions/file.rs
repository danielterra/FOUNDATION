use super::ToolResult;
use rusqlite::Connection;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};

const DEFAULT_MAX_LINE_CHARS: usize = 4096;

fn unavailable_file() -> ToolResult {
    ToolResult {
        success: false,
        result: None,
        error: Some("File is unavailable".to_string()),
        concept: None,
    }
}

fn is_internal_file(conn: &Connection, file_iri: &str, path: &std::path::Path) -> Result<bool, ()> {
    if crate::core_ontology::file_protection::has_internal_identity(conn, file_iri)
        .map_err(|_| ())?
    {
        return Ok(true);
    }
    for predicate in [
        "foundation:whatsappMessageRawPayload",
        "foundation:whatsappStatusRawPayload",
    ] {
        if !crate::owl::query_by_predicate_object(conn, predicate, file_iri)
            .map_err(|_| ())?
            .triples
            .is_empty()
        {
            return Ok(true);
        }
    }
    let raw_links = crate::owl::query_by_predicate_object(conn, "foundation:rawFile", file_iri)
        .map_err(|_| ())?;
    for link in raw_links.triples {
        let external_id =
            crate::owl::get_literal_property(conn, &link.subject, "foundation:externalId")
                .map_err(|_| ())?;
        let source =
            crate::owl::get_literal_property(conn, &link.subject, "foundation:rawSourceRef")
                .map_err(|_| ())?;
        if source.as_deref() == Some("foundation:WhatsAppSession_local")
            && !external_id
                .as_deref()
                .is_some_and(|id| id.starts_with("location-thumbnail-v1:"))
        {
            return Ok(true);
        }
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| ())?;
    let search_dir = dirs::data_local_dir()
        .map(|dir| {
            dir.join(foundation_core::paths::app_namespace())
                .join("search")
        })
        .unwrap_or_else(|| std::path::PathBuf::from("search"));
    if std::fs::canonicalize(search_dir).is_ok_and(|dir| canonical.starts_with(dir)) {
        return Ok(true);
    }
    let db = crate::paths::foundation_dir().join(foundation_core::paths::db_filename());
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = db.as_os_str().to_os_string();
        name.push(suffix);
        if std::fs::canonicalize(name).is_ok_and(|candidate| candidate == canonical) {
            return Ok(true);
        }
    }
    let internal_dir = crate::paths::whatsapp_private_roots()
        .iter()
        .any(|root| crate::paths::is_whatsapp_private_path(&canonical, root))
        || canonical.components().any(|component| {
            matches!(
                component.as_os_str().to_str(),
                Some(
                    "whatsapp_history_raw"
                        | "whatsapp_history_notifications"
                        | "whatsapp_inbound_envelopes"
                        | "whatsapp_quoted_snapshots"
                )
            )
        });
    let internal_name = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.ends_with(".pb")
                && (name.starts_with("whatsapp_message_") || name.starts_with("whatsapp_status_"))
        });
    Ok(internal_dir || internal_name)
}

fn open_checked_path(
    conn: &Connection,
    file_iri: &str,
    path: &std::path::Path,
) -> Result<
    (
        String,
        std::fs::File,
        crate::core_ontology::file_protection::FileReadLease,
    ),
    ToolResult,
> {
    let epoch =
        crate::core_ontology::file_protection::read_epoch().map_err(|_| unavailable_file())?;
    let file = std::fs::File::open(path).map_err(|_| unavailable_file())?;
    let identity = crate::core_ontology::file_protection::physical_identity(&file)
        .map_err(|_| unavailable_file())?;
    let own_transaction = conn.is_autocommit();
    if own_transaction {
        conn.execute_batch("BEGIN")
            .map_err(|_| unavailable_file())?;
    }
    let identity_check = (|| {
        let snapshot = crate::owl::current_snapshot_tx(conn).map_err(|_| ())?;
        let page = crate::owl::literal_subjects_page_as_of(
            conn,
            crate::core_ontology::file_protection::IDENTITY_PROPERTY,
            "xsd:string",
            &identity,
            snapshot,
            None,
            1,
        )
        .map_err(|_| ())?;
        Ok::<_, ()>(page.has_incompatible_datatype || !page.subjects.is_empty())
    })();
    if own_transaction {
        conn.execute_batch("ROLLBACK")
            .map_err(|_| unavailable_file())?;
    }
    if identity_check.map_err(|_| unavailable_file())? {
        return Err(unavailable_file());
    }
    if is_internal_file(conn, file_iri, path).map_err(|_| unavailable_file())? {
        return Err(unavailable_file());
    }
    let canonical = std::fs::canonicalize(path).map_err(|_| unavailable_file())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata().map_err(|_| unavailable_file())?;
        let current = std::fs::metadata(&canonical).map_err(|_| unavailable_file())?;
        if opened.dev() != current.dev() || opened.ino() != current.ino() {
            return Err(unavailable_file());
        }
    }
    #[cfg(windows)]
    {
        let current = std::fs::File::open(&canonical).map_err(|_| unavailable_file())?;
        let current_identity = crate::core_ontology::file_protection::physical_identity(&current)
            .map_err(|_| unavailable_file())?;
        if identity != current_identity {
            return Err(unavailable_file());
        }
    }
    #[cfg(not(any(unix, windows)))]
    return Err(unavailable_file());
    #[cfg(any(unix, windows))]
    {
        let lease = crate::core_ontology::file_protection::begin_file_read(&file, epoch)
            .map_err(|_| unavailable_file())?;
        Ok((canonical.to_string_lossy().into_owned(), file, lease))
    }
}

fn resolve_file_path(
    conn: &Connection,
    file_iri: &str,
) -> Result<
    (
        String,
        std::fs::File,
        crate::core_ontology::file_protection::FileReadLease,
    ),
    ToolResult,
> {
    let stored = match crate::owl::get_literal_property(conn, file_iri, "foundation:filePath") {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Err(ToolResult {
                success: false,
                result: None,
                error: Some(format!("No foundation:filePath found for '{}'", file_iri)),
                concept: None,
            })
        }
        Err(e) => {
            return Err(ToolResult {
                success: false,
                result: None,
                error: Some(format!(
                    "Failed to look up filePath for '{}': {}",
                    file_iri, e
                )),
                concept: None,
            })
        }
    };
    // Accept both portable (relative to foundation_dir), legacy `file://` URIs,
    // and bare absolute paths. See `paths::resolve_path` for the rules.
    open_checked_path(conn, file_iri, &crate::paths::resolve_path(&stored))
}

/// Slice a line's content to [start_char-1 .. end_char] (1-based, inclusive).
/// Returns (sliced_content, total_chars, truncated).
fn slice_line(line: &str, start_char: usize, end_char: usize) -> (String, usize, bool) {
    let total_chars = line.chars().count();
    let start = (start_char.saturating_sub(1)).min(total_chars);
    let end = end_char.min(total_chars);
    let content: String = line
        .chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect();
    let truncated = end < total_chars;
    (content, total_chars, truncated)
}

fn detect_mime_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"%PDF") {
        return "application/pdf";
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return "image/jpeg";
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png";
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    "application/octet-stream"
}

pub fn read_binary_file(conn: &Connection, args: &Value) -> ToolResult {
    let file_iri = match args.get("file_iri").and_then(|v| v.as_str()) {
        Some(iri) if !iri.is_empty() => iri,
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: file_iri".to_string()),
                concept: None,
            }
        }
    };

    let (_file_path, mut file, _lease) = match resolve_file_path(conn, file_iri) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let mut raw = Vec::new();
    if file.read_to_end(&mut raw).is_err() {
        return unavailable_file();
    }

    let media_type = detect_mime_type(&raw);

    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD.encode(&raw);

    ToolResult {
        success: true,
        result: Some(serde_json::json!({ "media_type": media_type, "data": data })),
        error: None,
        concept: None,
    }
}

fn pdf_fingerprint(conn: &Connection, file_iri: &str, file_path: &str) -> String {
    if let Ok(Some(hash)) = crate::owl::get_literal_property(conn, file_iri, "foundation:fileHash")
    {
        let hex = hash.split(':').next_back().unwrap_or(&hash);
        let trimmed: String = hex.chars().take(16).collect();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    // Fallback when foundation:fileHash is missing — mtime in milliseconds is enough
    // to invalidate a stale cache entry across re-imports.
    std::fs::metadata(file_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| format!("m{}", d.as_millis()))
        .unwrap_or_else(|| "nofp".to_string())
}

// @ac foundation:AcceptanceCriterion_1798639932251
fn retain_pdf_page(doc: &mut lopdf::Document, page: u32) {
    let to_delete: Vec<u32> = doc.get_pages().into_keys().filter(|n| *n != page).collect();
    doc.delete_pages(&to_delete);
    // The extracted page must not carry document-wide attachments, titles
    // or actions through the trailer. Leave page resources intact for rendering.
    doc.trailer.remove(b"Info");
    if let Ok(catalog) = doc.catalog_mut() {
        for key in ["Metadata", "Names", "Outlines", "OpenAction", "AA", "AF", "AcroForm", "StructTreeRoot"] {
            catalog.remove(key.as_bytes());
        }
    }
    // Deleted pages can leave their content streams in the serialized object
    // table. Remove objects no longer reachable from the retained document.
    doc.prune_objects();
}

pub fn read_pdf_page(conn: &Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1775358937174
    // @ac foundation:AcceptanceCriterion_1780780300399
    // @ac foundation:AcceptanceCriterion_1780780300434
    // @ac foundation:AcceptanceCriterion_1780780300472
    // @ac foundation:AcceptanceCriterion_1780780300507
    // @ac foundation:AcceptanceCriterion_1780780300542
    let file_iri = match args.get("file_iri").and_then(|v| v.as_str()) {
        Some(iri) if !iri.is_empty() => iri,
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: file_iri".to_string()),
                concept: None,
            }
        }
    };

    let page = match args.get("page").and_then(|v| v.as_u64()) {
        Some(p) if p >= 1 => p as u32,
        _ => return ToolResult {
            success: false,
            result: None,
            error: Some(
                "Missing or invalid required parameter: page (must be a positive integer, 1-based)"
                    .to_string(),
            ),
            concept: None,
        },
    };

    let (file_path, file, _lease) = match resolve_file_path(conn, file_iri) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let mut doc = match lopdf::Document::load_from(file) {
        Ok(d) => d,
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(format!("Failed to load PDF '{}': {}", file_path, e)),
                concept: None,
            }
        }
    };

    let pages = doc.get_pages();
    let total_pages = pages.len() as u32;

    if page > total_pages {
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!(
                "Page {} out of range (PDF has {} pages)",
                page, total_pages
            )),
            concept: None,
        };
    }

    retain_pdf_page(&mut doc, page);

    // Inlining the page bytes (base64) in the JSON tool result balloons context for any
    // caller that relays it as text — instead, persist to the OS temp dir (cleared by
    // the OS) and return only the path. Callers that need a content block load lazily.
    let temp_root = std::env::temp_dir().join("foundation-pdf-pages");
    if let Err(e) = std::fs::create_dir_all(&temp_root) {
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!(
                "Failed to create temp dir '{}': {}",
                temp_root.display(),
                e
            )),
            concept: None,
        };
    }

    // Include a content fingerprint in the filename so distinct IRIs that sanitise to
    // the same string don't collide, and so a re-imported PDF (same IRI, new bytes)
    // produces a fresh cache entry instead of serving stale data.
    let fingerprint = pdf_fingerprint(conn, file_iri, &file_path);
    let safe_iri: String = file_iri
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let out_path = temp_root.join(format!("{safe_iri}_{fingerprint}_p{page}.pdf"));

    if let Err(e) = doc.save(&out_path) {
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!(
                "Failed to write single-page PDF '{}': {}",
                out_path.display(),
                e
            )),
            concept: None,
        };
    }

    ToolResult {
        success: true,
        result: Some(serde_json::json!({
            "media_type": "application/pdf",
            "page_path": out_path.to_string_lossy(),
            "page": page,
            "total_pages": total_pages,
        })),
        error: None,
        concept: None,
    }
}

pub fn head_text_file(conn: &Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1775241082110
    // @ac foundation:AcceptanceCriterion_1780780158308
    // @ac foundation:AcceptanceCriterion_1780780158348
    // @ac foundation:AcceptanceCriterion_1780780158389
    // @ac foundation:AcceptanceCriterion_1780780158425
    let file_iri = match args.get("file_iri").and_then(|v| v.as_str()) {
        Some(iri) if !iri.is_empty() => iri,
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: file_iri".to_string()),
                concept: None,
            }
        }
    };

    let n = args.get("n").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
    let start_char = args.get("start_char").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
    let end_char = args
        .get("end_char")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(start_char + DEFAULT_MAX_LINE_CHARS - 1);

    let (file_path, file, _lease) = match resolve_file_path(conn, file_iri) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let reader = BufReader::new(file);
    let mut head_lines: Vec<serde_json::Value> = Vec::new();
    let mut total_lines: usize = 0;

    for line_result in reader.lines() {
        let line = match line_result {
            Ok(l) => l,
            Err(e) => {
                return ToolResult {
                    success: false,
                    result: None,
                    error: Some(format!("Failed to read file '{}': {}", file_path, e)),
                    concept: None,
                }
            }
        };
        total_lines += 1;
        if head_lines.len() < n {
            let (content, total_chars, truncated) = slice_line(&line, start_char, end_char);
            let mut entry = serde_json::json!({
                "number": total_lines,
                "content": content,
                "total_chars": total_chars,
            });
            if truncated {
                entry["truncated"] = serde_json::json!(true);
            }
            head_lines.push(entry);
        }
    }

    ToolResult {
        success: true,
        result: Some(serde_json::json!({
            "lines": head_lines,
            "total_lines": total_lines,
        })),
        error: None,
        concept: None,
    }
}

pub fn read_text_lines(conn: &Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1775241079071
    // @ac foundation:AcceptanceCriterion_1780780157971
    // @ac foundation:AcceptanceCriterion_1780780158011
    // @ac foundation:AcceptanceCriterion_1780780158045
    // @ac foundation:AcceptanceCriterion_1780780158082
    // @ac foundation:AcceptanceCriterion_1780780158118
    let file_iri = match args.get("file_iri").and_then(|v| v.as_str()) {
        Some(iri) if !iri.is_empty() => iri,
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: file_iri".to_string()),
                concept: None,
            }
        }
    };

    let start_line = match args.get("start_line").and_then(|v| v.as_u64()) {
        Some(v) if v >= 1 => v as usize,
        Some(_) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("start_line must be >= 1".to_string()),
                concept: None,
            }
        }
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: start_line".to_string()),
                concept: None,
            }
        }
    };

    let end_line = match args.get("end_line").and_then(|v| v.as_u64()) {
        Some(v) if v as usize >= start_line => v as usize,
        Some(_) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("end_line must be >= start_line".to_string()),
                concept: None,
            }
        }
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: end_line".to_string()),
                concept: None,
            }
        }
    };

    let start_char = args.get("start_char").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
    let end_char = args
        .get("end_char")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(start_char + DEFAULT_MAX_LINE_CHARS - 1);

    let (file_path, file, _lease) = match resolve_file_path(conn, file_iri) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let reader = BufReader::new(file);
    let mut result_lines: Vec<serde_json::Value> = Vec::new();
    let mut total_lines: usize = 0;

    for line_result in reader.lines() {
        let line = match line_result {
            Ok(l) => l,
            Err(e) => {
                return ToolResult {
                    success: false,
                    result: None,
                    error: Some(format!("Failed to read file '{}': {}", file_path, e)),
                    concept: None,
                }
            }
        };
        total_lines += 1;
        if total_lines >= start_line && total_lines <= end_line {
            let (content, total_chars, truncated) = slice_line(&line, start_char, end_char);
            let mut entry = serde_json::json!({
                "number": total_lines,
                "content": content,
                "total_chars": total_chars,
            });
            if truncated {
                entry["truncated"] = serde_json::json!(true);
            }
            result_lines.push(entry);
        }
    }

    ToolResult {
        success: true,
        result: Some(serde_json::json!({
            "lines": result_lines,
            "total_lines": total_lines,
        })),
        error: None,
        concept: None,
    }
}

/// Cap on how much uncompressed text `unzip_file` will pull out of a single
/// entry. A bank statement CSV is a few hundred KB; anything past this is
/// almost certainly the wrong entry, and inlining it would blow the context.
const MAX_UNZIP_TEXT_BYTES: u64 = 5 * 1024 * 1024;

fn mime_from_extension(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "txt" => "text/plain",
        "json" => "application/json",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        "md" => "text/markdown",
        "ofx" | "qfx" => "application/x-ofx",
        _ => return None,
    })
}

/// Decode as UTF-8, falling back to Windows-1252 when the bytes aren't valid
/// UTF-8. Brazilian bank exports are routinely Latin-1, and a lossy UTF-8 read
/// would silently mangle accented descriptions instead of failing loudly.
fn decode_text(bytes: &[u8]) -> (String, &'static str) {
    let (text, _, had_errors) = encoding_rs::UTF_8.decode(bytes);
    if !had_errors {
        return (text.into_owned(), "utf-8");
    }
    let (text, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    (text.into_owned(), "windows-1252")
}

pub fn unzip_file(conn: &Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1787605132393
    // @ac foundation:AcceptanceCriterion_1787607880154
    // @ac foundation:AcceptanceCriterion_1787607880185
    // @ac foundation:AcceptanceCriterion_1787607880196
    let file_iri = match args.get("file_iri").and_then(|v| v.as_str()) {
        Some(iri) if !iri.is_empty() => iri,
        _ => return err("Missing required parameter: file_iri".to_string()),
    };
    let extract_path = args
        .get("extract_path")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let password = args
        .get("password")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());

    let (file_path, file, _lease) = match resolve_file_path(conn, file_iri) {
        Ok(p) => p,
        Err(e) => return e,
    };

    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => {
            return err(format!(
                "'{}' ({}) is not a readable ZIP archive: {}",
                file_iri, file_path, e
            ))
        }
    };

    // Directory entries carry no content, so they're not listable targets.
    // `file_names()` iterates a hash map, so sort for a stable listing.
    let mut entry_names: Vec<String> = match archive
        .file_names()
        .map(|name| name.map(|name| name.into_owned()))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(names) => names
            .into_iter()
            .filter(|name| !name.ends_with('/'))
            .collect(),
        Err(error) => return err(format!("Could not list ZIP entries: {error}")),
    };
    entry_names.sort();

    // Bank archives are routinely password-protected (C6 uses the first 6 CPF
    // digits), and the agent can only know to ask for the password if the
    // listing says so.
    let encrypted = (0..archive.len()).any(|i| {
        archive
            .by_index_raw(i)
            .map(|e| e.encrypted())
            .unwrap_or(false)
    });

    let target = match extract_path {
        None => {
            return ToolResult {
                success: true,
                result: Some(serde_json::json!({
                    "files": entry_names,
                    "encrypted": encrypted,
                })),
                error: None,
                concept: None,
            }
        }
        Some(t) => t,
    };

    // Exact internal path wins; a bare file name is accepted when it identifies
    // exactly one entry, so the agent doesn't have to guess folder prefixes.
    let resolved =
        if entry_names.iter().any(|n| n == target) {
            target.to_string()
        } else {
            let matches: Vec<&String> = entry_names
                .iter()
                .filter(|n| n.rsplit('/').next() == Some(target))
                .collect();
            match matches.len() {
                1 => matches[0].clone(),
                0 => {
                    return err(format!(
                        "No entry '{}' inside the ZIP. Files available: {}",
                        target,
                        entry_names.join(", ")
                    ))
                }
                _ => {
                    return err(format!(
                    "'{}' matches more than one entry; pass the full internal path. Candidates: {}",
                    target,
                    matches.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                ))
                }
            }
        };

    let opened = match password {
        Some(pw) => archive.by_name_decrypt(&resolved, pw.as_bytes()),
        None => archive.by_name(&resolved),
    };
    let mut entry = match opened {
        Ok(e) => e,
        Err(zip::result::ZipError::InvalidPassword) => {
            return err(format!(
                "Wrong password for '{}' inside the ZIP.",
                resolved
            ))
        }
        Err(zip::result::ZipError::UnsupportedArchive(msg))
            if msg == zip::result::ZipError::PASSWORD_REQUIRED =>
        {
            return err(format!(
                "'{}' is password-protected — call unzip_file again with the `password` parameter.                  The password is usually stated in the email that carried the attachment                  (C6 Bank, for example, uses the first 6 digits of the account holder's CPF).",
                resolved
            ))
        }
        Err(e) => return err(format!("Failed to open '{}' inside the ZIP: {}", resolved, e)),
    };

    if entry.size() > MAX_UNZIP_TEXT_BYTES {
        return err(format!(
            "'{}' is {} bytes uncompressed, above the {} byte limit of unzip_file.",
            resolved,
            entry.size(),
            MAX_UNZIP_TEXT_BYTES
        ));
    }

    let mut bytes: Vec<u8> = Vec::with_capacity(entry.size() as usize);
    if let Err(e) = std::io::Read::read_to_end(&mut entry, &mut bytes) {
        return err(format!(
            "Failed to extract '{}' from the ZIP: {}",
            resolved, e
        ));
    }

    if bytes.contains(&0u8) {
        return err(format!(
            "'{}' is binary ({}), not text — unzip_file only returns textual content.",
            resolved,
            detect_mime_type(&bytes)
        ));
    }

    let (content, encoding) = decode_text(&bytes);
    let total_lines = if content.is_empty() {
        0
    } else {
        content.lines().count()
    };
    let file_name = resolved
        .rsplit('/')
        .next()
        .unwrap_or(resolved.as_str())
        .to_string();
    let mime_type = mime_from_extension(&file_name).unwrap_or("text/plain");

    ToolResult {
        success: true,
        result: Some(serde_json::json!({
            "files": entry_names,
            "content": content,
            "file_name": file_name,
            "mime_type": mime_type,
            "total_lines": total_lines,
            "encoding": encoding,
        })),
        error: None,
        concept: None,
    }
}

fn err(message: String) -> ToolResult {
    ToolResult {
        success: false,
        result: None,
        error: Some(message),
        concept: None,
    }
}

fn target_individual_exists(conn: &Connection, target_iri: &str) -> Result<bool, String> {
    crate::owl::get_iri_property(conn, target_iri, "rdf:type")
        .map(|opt| opt.is_some())
        .map_err(|e| format!("Failed to look up target IRI '{}': {}", target_iri, e))
}

fn log_step(stage: &str, _file_name: &str, detail: &str) {
    crate::commands::log_backend("info", &format!("[MCP attach_file] {} | {}", stage, detail));
}

pub fn attach_file_to_individual(conn: &mut Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1778074850125
    // @ac foundation:AcceptanceCriterion_1780781396913
    // @ac foundation:AcceptanceCriterion_1780781396947
    // @ac foundation:AcceptanceCriterion_1780781396986
    // @ac foundation:AcceptanceCriterion_1780781397021
    // @ac foundation:AcceptanceCriterion_1780781397060
    let target_iri = match args.get("target_iri").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return err("Missing required parameter: target_iri".to_string()),
    };

    let link_property = args
        .get("link_property")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("foundation:hasFile")
        .to_string();

    let file_path_arg = args
        .get("file_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let file_data_b64 = args
        .get("file_data_base64")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let file_name_arg = args
        .get("file_name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let mime_override = args
        .get("mime_type")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());

    let (source_path_opt, raw, file_name) = match (file_path_arg, file_data_b64) {
        (Some(path), _) => {
            let src = std::path::PathBuf::from(path);
            let (_, mut source_file, _lease) = match open_checked_path(conn, "", &src) {
                Ok(result) => result,
                Err(error) => return error,
            };
            let derived_name = file_name_arg
                .map(String::from)
                .or_else(|| src.file_name().and_then(|n| n.to_str()).map(String::from))
                .unwrap_or_else(|| "unnamed".to_string());
            log_step("read", &derived_name, "source=file");
            let mut bytes = Vec::new();
            if source_file.read_to_end(&mut bytes).is_err() {
                return unavailable_file();
            }
            (Some(src), bytes, derived_name)
        }
        (None, Some(b64)) => {
            let name = match file_name_arg {
                Some(n) => n.to_string(),
                None => return err("file_name is required when using file_data_base64".to_string()),
            };
            log_step("decode", &name, &format!("base64_chars={}", b64.len()));
            use base64::Engine;
            let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
                Ok(b) => b,
                Err(e) => return err(format!("Invalid base64 payload: {}", e)),
            };
            (None, bytes, name)
        }
        (None, None) => {
            return err(
                "Either file_path or (file_data_base64 + file_name) is required".to_string(),
            )
        }
    };

    match target_individual_exists(conn, &target_iri) {
        Ok(true) => {}
        Ok(false) => return err(format!("Target individual '{}' not found", target_iri)),
        Err(e) => return err(e),
    }

    let mime_type = mime_override
        .map(String::from)
        .unwrap_or_else(|| crate::files::mime_from_extension(&file_name).to_string());

    let attachments_dir = crate::paths::attachments_dir();
    if let Err(e) = std::fs::create_dir_all(&attachments_dir) {
        return err(format!("Failed to create attachments directory: {}", e));
    }

    let timestamp = chrono::Utc::now().timestamp_millis();
    let safe_name = crate::files::sanitize_filename(&file_name);
    let permanent_path = attachments_dir.join(format!("{}_{}", timestamp, safe_name));

    let hash = crate::files::sha256_hex(&raw);
    let size = raw.len() as i64;
    log_step("hash", &file_name, &format!("size={} hash={}", size, hash));

    if let Err(e) = std::fs::write(&permanent_path, &raw) {
        return err(format!("Failed to write file to attachments dir: {}", e));
    }
    log_step("store", &file_name, "stored");

    let stored_path = crate::paths::to_portable_path(&permanent_path);
    let file_iri = format!("foundation:File_{}", timestamp);

    if let Err(e) = crate::files::assert_file_individual(
        conn,
        &crate::files::FileMetadata {
            iri: &file_iri,
            class_iri: "foundation:File",
            icon: "attach_file",
            file_name: &file_name,
            stored_path: &stored_path,
            size,
            hash: &hash,
            mime_type: &mime_type,
            timestamp_ms: timestamp,
            origin: "mcp",
        },
    ) {
        let _ = std::fs::remove_file(&permanent_path);
        return err(e);
    }
    log_step("assert", &file_name, &format!("file_iri={}", file_iri));

    let target = crate::owl::Individual::new(&target_iri);
    if let Err(e) = target.append_property(
        conn,
        &link_property,
        vec![crate::owl::Object::Iri(file_iri.clone())],
        "mcp",
    ) {
        let _ = crate::owl::Individual::retract(conn, &file_iri, "mcp");
        let _ = std::fs::remove_file(&permanent_path);
        return err(format!(
            "Failed to link file via '{}': {}. The file entity and the copy in attachments/ were rolled back; the source file at the original location is untouched. Retry with a different link_property.",
            link_property, e
        ));
    }
    log_step(
        "link",
        &file_name,
        &format!("{} <{}> {}", target_iri, link_property, file_iri),
    );

    if let Some(src) = &source_path_opt {
        if std::fs::remove_file(src).is_err() {
            log_step("cleanup", &file_name, "source cleanup failed");
        }
    }

    ToolResult {
        success: true,
        result: Some(serde_json::json!({
            "file_iri": file_iri,
            "file_name": file_name,
            "file_path": stored_path,
            "file_size": size,
            "file_hash": hash,
            "mime_type": mime_type,
            "linked_to": target_iri,
            "via_property": link_property,
        })),
        error: None,
        concept: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::functions::{execute_tool, ToolCall};
    use crate::eavto::test_helpers::setup_test_db;
    use crate::owl::{Individual, Object};
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn retained_pdf_page_does_not_contain_other_page_streams() {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let first = doc.add_object(Stream::new(dictionary! {}, b"PRIVATE_PAGE_ONE_QA".to_vec()));
        let second = doc.add_object(Stream::new(dictionary! {}, b"REQUESTED_PAGE_TWO_QA".to_vec()));
        let first_page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => first
        });
        let second_page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => second
        });
        doc.objects.insert(pages, Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => vec![first_page.into(), second_page.into()], "Count" => 2
        }));
        let metadata = doc.add_object(Stream::new(dictionary! {}, b"PRIVATE_METADATA_QA".to_vec()));
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages, "Metadata" => metadata
        });
        doc.trailer.set("Info", dictionary! {"Title" => Object::string_literal("PRIVATE_TITLE_QA")});
        doc.trailer.set("Root", catalog);
        retain_pdf_page(&mut doc, 2);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        assert!(bytes.windows(b"REQUESTED_PAGE_TWO_QA".len()).any(|w| w == b"REQUESTED_PAGE_TWO_QA"));
        assert!(!bytes.windows(b"PRIVATE_".len()).any(|w| w == b"PRIVATE_"));
        assert!(!bytes.windows(b"PRIVATE_PAGE_ONE_QA".len()).any(|w| w == b"PRIVATE_PAGE_ONE_QA"));
        assert_eq!(Document::load_mem(&bytes).unwrap().get_pages().len(), 1);
    }

    fn write_temp_file(lines: &[&str]) -> NamedTempFile {
        let mut f = NamedTempFile::new().expect("create temp file");
        for line in lines {
            writeln!(f, "{}", line).expect("write line");
        }
        f
    }

    fn setup_file_ontology(conn: &mut rusqlite::Connection) {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_cur_pos ON triples(predicate, object, object_value) WHERE is_current = 1 AND retracted = 0;
             CREATE INDEX IF NOT EXISTS idx_pos ON triples(predicate, object, object_value, subject, tx, origin_id)",
        )
        .expect("create file lookup indexes");

        let define_prop = ToolCall {
            name: "define_property".to_string(),
            arguments: serde_json::json!({
                "operations": [{"iri": "foundation:filePath", "label": "file path", "property_type": "datatype", "range": "xsd:anyURI"}]
            }),
        };
        execute_tool(conn, &define_prop, None, None);

        let define_class = ToolCall {
            name: "define_class".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:File",
                    "label": "File",
                    "icon": "https://example.com/icon.png",
                    "super_classes": ["owl:Thing"],
                    "add_properties": ["foundation:filePath"]
                }]
            }),
        };
        execute_tool(conn, &define_class, None, None);
    }

    fn register_file(conn: &mut rusqlite::Connection, file_iri: &str, path: &str) {
        let ind = Individual::new(file_iri);
        ind.assert(
            conn,
            "foundation:File",
            "test file",
            "https://example.com/icon.png",
            "test",
        )
        .expect("assert individual");
        ind.add_property(
            conn,
            "foundation:filePath",
            vec![Object::Literal {
                value: format!("file://{}", path),
                datatype: Some("xsd:anyURI".to_string()),
                language: None,
            }],
            "test",
        )
        .expect("add filePath");
    }

    #[test]
    fn internal_whatsapp_files_are_denied_by_every_generic_reader() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let dir = tempfile::tempdir().unwrap();
        let internal = dir.path().join("whatsapp_inbound_envelopes");
        std::fs::create_dir(&internal).unwrap();
        let path = internal.join("secret.bin");
        std::fs::write(&path, b"synthetic-private-fixture").unwrap();
        register_file(
            &mut conn,
            "foundation:InternalFileFixture",
            path.to_str().unwrap(),
        );
        let args = serde_json::json!({"file_iri":"foundation:InternalFileFixture", "page":1,"start_line":1,"end_line":1});
        for result in [
            read_binary_file(&conn, &args),
            read_pdf_page(&conn, &args),
            head_text_file(&conn, &args),
            read_text_lines(&conn, &args),
            unzip_file(&conn, &args),
        ] {
            assert!(!result.success);
            assert_eq!(result.error.as_deref(), Some("File is unavailable"));
            assert!(result.result.is_none());
        }
        let copied = attach_file_to_individual(
            &mut conn,
            &serde_json::json!({
            "target_iri": "foundation:OrdinaryTargetFixture", "file_path": path.to_str().unwrap()
            }),
        );
        assert!(!copied.success);
        assert_eq!(copied.error.as_deref(), Some("File is unavailable"));
        let ordinary = dir.path().join("ordinary.txt");
        std::fs::write(&ordinary, b"ordinary").unwrap();
        register_file(
            &mut conn,
            "foundation:OrdinaryFileFixture",
            ordinary.to_str().unwrap(),
        );
        assert!(
            read_binary_file(
                &conn,
                &serde_json::json!({"file_iri":"foundation:OrdinaryFileFixture"})
            )
            .success
        );
        #[cfg(any(unix, windows))]
        {
            crate::owl::Property::new(crate::core_ontology::file_protection::IDENTITY_PROPERTY)
                .assert(
                    &mut conn,
                    crate::owl::PropertyType::DatatypeProperty,
                    "Internal identity",
                    None,
                    &["foundation:File"],
                    Some("xsd:string"),
                    None,
                    "test",
                )
                .unwrap();
            let internal_identity = crate::core_ontology::file_protection::physical_identity(
                &std::fs::File::open(&path).unwrap(),
            )
            .unwrap();
            Individual::new("foundation:InternalFileFixture")
                .add_property(
                    &mut conn,
                    crate::core_ontology::file_protection::IDENTITY_PROPERTY,
                    vec![Object::Literal {
                        value: internal_identity,
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "test",
                )
                .unwrap();
            #[cfg(unix)]
            {
                let symlink = dir.path().join("alias.txt");
                std::os::unix::fs::symlink(&path, &symlink).unwrap();
                register_file(
                    &mut conn,
                    "foundation:SymlinkFileFixture",
                    symlink.to_str().unwrap(),
                );
                assert!(
                    !read_binary_file(
                        &conn,
                        &serde_json::json!({"file_iri":"foundation:SymlinkFileFixture"})
                    )
                    .success
                );
            }
            let hardlink = dir.path().join("hardlink.txt");
            std::fs::hard_link(&path, &hardlink).unwrap();
            register_file(
                &mut conn,
                "foundation:HardlinkFileFixture",
                hardlink.to_str().unwrap(),
            );
            assert!(
                !read_binary_file(
                    &conn,
                    &serde_json::json!({"file_iri":"foundation:HardlinkFileFixture"})
                )
                .success
            );
            let ordinary_hardlink = dir.path().join("ordinary-hardlink.txt");
            std::fs::hard_link(&ordinary, &ordinary_hardlink).unwrap();
            register_file(
                &mut conn,
                "foundation:OrdinaryHardlinkFixture",
                ordinary_hardlink.to_str().unwrap(),
            );
            assert!(
                read_binary_file(
                    &conn,
                    &serde_json::json!({"file_iri":"foundation:OrdinaryHardlinkFixture"})
                )
                .success
            );

            let protected = dir.path().join("before-move.bin");
            let moved = dir.path().join("after-move.bin");
            std::fs::write(&protected, b"protected by physical identity").unwrap();
            let opened = std::fs::File::open(&protected).unwrap();
            let identity =
                crate::core_ontology::file_protection::physical_identity(&opened).unwrap();
            Individual::new("foundation:InternalFileFixture")
                .add_property(
                    &mut conn,
                    crate::core_ontology::file_protection::IDENTITY_PROPERTY,
                    vec![Object::Literal {
                        value: identity,
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "test",
                )
                .unwrap();
            std::fs::rename(&protected, &moved).unwrap();
            register_file(
                &mut conn,
                "foundation:MovedFileFixture",
                moved.to_str().unwrap(),
            );
            assert!(
                !read_binary_file(
                    &conn,
                    &serde_json::json!({"file_iri":"foundation:MovedFileFixture"})
                )
                .success
            );
        }
    }

    // ── detect_mime_type ─────────────────────────────────────────────────────

    #[test]
    fn detect_mime_type_identifies_pdf_by_magic_bytes() {
        assert_eq!(detect_mime_type(b"%PDF-1.4 content"), "application/pdf");
    }

    #[test]
    fn detect_mime_type_identifies_jpeg_by_magic_bytes() {
        let jpeg: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0];
        assert_eq!(detect_mime_type(jpeg), "image/jpeg");
    }

    #[test]
    fn detect_mime_type_identifies_png_by_magic_bytes() {
        let png: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(detect_mime_type(png), "image/png");
    }

    #[test]
    fn detect_mime_type_identifies_webp_by_magic_bytes() {
        let mut webp = b"RIFF\x00\x00\x00\x00WEBP".to_vec();
        webp.extend_from_slice(b"extra");
        assert_eq!(detect_mime_type(&webp), "image/webp");
    }

    #[test]
    fn detect_mime_type_identifies_gif_by_magic_bytes() {
        assert_eq!(detect_mime_type(b"GIF89a\x01\x00"), "image/gif");
        assert_eq!(detect_mime_type(b"GIF87a\x01\x00"), "image/gif");
    }

    #[test]
    fn detect_mime_type_returns_octet_stream_for_unknown_bytes() {
        assert_eq!(
            detect_mime_type(&[0x00, 0x01, 0x02, 0x03]),
            "application/octet-stream"
        );
    }

    // ── read_binary_file ─────────────────────────────────────────────────────

    #[test]
    fn read_binary_file_returns_pdf_media_type_for_pdf_content() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let pdf_bytes = b"%PDF-1.4 minimal test content";
        let mut tmp = NamedTempFile::new().expect("create temp file");
        tmp.write_all(pdf_bytes).expect("write pdf");
        register_file(
            &mut conn,
            "foundation:File_bin_pdf",
            tmp.path().to_str().unwrap(),
        );

        let result = read_binary_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_bin_pdf" }),
        );

        assert!(
            result.success,
            "Expected success but got error: {:?}",
            result.error
        );
        let data = result.result.unwrap();
        assert_eq!(data["media_type"].as_str().unwrap(), "application/pdf");
        assert!(data["data"].as_str().is_some());
    }

    #[test]
    fn read_binary_file_returns_jpeg_media_type_for_jpeg_content() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let jpeg: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let mut tmp = NamedTempFile::new().expect("create temp file");
        tmp.write_all(jpeg).expect("write jpeg");
        register_file(
            &mut conn,
            "foundation:File_bin_jpeg",
            tmp.path().to_str().unwrap(),
        );

        let result = read_binary_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_bin_jpeg" }),
        );

        assert!(result.success);
        assert_eq!(
            result.result.unwrap()["media_type"].as_str().unwrap(),
            "image/jpeg"
        );
    }

    #[test]
    fn read_binary_file_base64_decodes_back_to_original_bytes() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let original = b"%PDF-1.4 round-trip test";
        let mut tmp = NamedTempFile::new().expect("create temp file");
        tmp.write_all(original).expect("write bytes");
        register_file(
            &mut conn,
            "foundation:File_bin_rt",
            tmp.path().to_str().unwrap(),
        );

        let result = read_binary_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_bin_rt" }),
        );

        assert!(result.success);
        let encoded = result.result.unwrap()["data"].as_str().unwrap().to_string();
        use base64::Engine;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn read_binary_file_returns_octet_stream_for_unknown_format() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let unknown: &[u8] = &[0x00, 0x01, 0x02, 0x03, 0x04];
        let mut tmp = NamedTempFile::new().expect("create temp file");
        tmp.write_all(unknown).expect("write bytes");
        register_file(
            &mut conn,
            "foundation:File_bin_unk",
            tmp.path().to_str().unwrap(),
        );

        let result = read_binary_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_bin_unk" }),
        );

        assert!(result.success);
        assert_eq!(
            result.result.unwrap()["media_type"].as_str().unwrap(),
            "application/octet-stream"
        );
    }

    #[test]
    fn read_binary_file_returns_error_when_no_file_path_property() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let ind = Individual::new("foundation:File_bin_no_path");
        ind.assert(
            &mut conn,
            "foundation:File",
            "no path",
            "https://example.com/icon.png",
            "test",
        )
        .unwrap();

        let result = read_binary_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_bin_no_path" }),
        );

        assert!(!result.success);
        assert!(result.error.unwrap().contains("foundation:filePath"));
    }

    #[test]
    fn read_binary_file_returns_error_when_file_does_not_exist_on_disk() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let ind = Individual::new("foundation:File_bin_missing");
        ind.assert(
            &mut conn,
            "foundation:File",
            "missing",
            "https://example.com/icon.png",
            "test",
        )
        .unwrap();
        ind.add_property(
            &mut conn,
            "foundation:filePath",
            vec![Object::Literal {
                value: "file:///nonexistent/path/to/file.bin".to_string(),
                datatype: Some("xsd:anyURI".to_string()),
                language: None,
            }],
            "test",
        )
        .unwrap();

        let result = read_binary_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_bin_missing" }),
        );

        assert!(!result.success);
    }

    // ── head_text_file ───────────────────────────────────────────────────────

    #[test]
    fn head_text_file_returns_first_n_lines_with_1_based_numbers() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["alpha", "beta", "gamma", "delta", "epsilon"]);
        register_file(
            &mut conn,
            "foundation:File_h1",
            tmp.path().to_str().unwrap(),
        );

        let result = head_text_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_h1", "n": 3 }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        let lines = data["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["number"].as_u64().unwrap(), 1);
        assert_eq!(lines[0]["content"].as_str().unwrap(), "alpha");
        assert_eq!(lines[2]["number"].as_u64().unwrap(), 3);
        assert_eq!(data["total_lines"].as_u64().unwrap(), 5);
    }

    #[test]
    fn head_text_file_returns_all_lines_when_file_shorter_than_n() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["one", "two", "three", "four"]);
        register_file(
            &mut conn,
            "foundation:File_h2",
            tmp.path().to_str().unwrap(),
        );

        let result = head_text_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_h2", "n": 20 }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        assert_eq!(data["lines"].as_array().unwrap().len(), 4);
        assert_eq!(data["total_lines"].as_u64().unwrap(), 4);
    }

    #[test]
    fn head_text_file_uses_default_n_10_when_omitted() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let content: Vec<String> = (1..=15).map(|i| format!("line{}", i)).collect();
        let refs: Vec<&str> = content.iter().map(|s| s.as_str()).collect();
        let tmp = write_temp_file(&refs);
        register_file(
            &mut conn,
            "foundation:File_h3",
            tmp.path().to_str().unwrap(),
        );

        let result = head_text_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_h3" }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        assert_eq!(data["lines"].as_array().unwrap().len(), 10);
        assert_eq!(data["total_lines"].as_u64().unwrap(), 15);
    }

    #[test]
    fn head_text_file_returns_error_when_no_file_path_property() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let ind = Individual::new("foundation:File_no_path");
        ind.assert(
            &mut conn,
            "foundation:File",
            "no path",
            "https://example.com/icon.png",
            "test",
        )
        .unwrap();

        let result = head_text_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_no_path" }),
        );

        assert!(!result.success);
        assert!(result.error.unwrap().contains("foundation:filePath"));
    }

    // ── read_text_lines ──────────────────────────────────────────────────────

    #[test]
    fn read_text_lines_returns_requested_range_with_correct_line_numbers() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["a", "b", "c", "d", "e", "f"]);
        register_file(
            &mut conn,
            "foundation:File_r1",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r1", "start_line": 2, "end_line": 4
            }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        let lines = data["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["number"].as_u64().unwrap(), 2);
        assert_eq!(lines[0]["content"].as_str().unwrap(), "b");
        assert_eq!(lines[2]["number"].as_u64().unwrap(), 4);
        assert_eq!(data["total_lines"].as_u64().unwrap(), 6);
    }

    #[test]
    fn read_text_lines_clips_to_end_of_file_when_end_line_exceeds_length() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["a", "b", "c", "d", "e"]);
        register_file(
            &mut conn,
            "foundation:File_r2",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r2", "start_line": 3, "end_line": 100
            }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        let lines = data["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 3); // lines 3, 4, 5
        assert_eq!(data["total_lines"].as_u64().unwrap(), 5);
    }

    #[test]
    fn read_text_lines_always_returns_total_lines_for_pagination_planning() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let content: Vec<String> = (1..=10).map(|i| format!("row{}", i)).collect();
        let refs: Vec<&str> = content.iter().map(|s| s.as_str()).collect();
        let tmp = write_temp_file(&refs);
        register_file(
            &mut conn,
            "foundation:File_r3",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r3", "start_line": 1, "end_line": 2
            }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        assert_eq!(data["lines"].as_array().unwrap().len(), 2);
        assert_eq!(data["total_lines"].as_u64().unwrap(), 10);
    }

    #[test]
    fn read_text_lines_returns_empty_lines_when_start_exceeds_file_length() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["a", "b", "c", "d", "e"]);
        register_file(
            &mut conn,
            "foundation:File_r4",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r4", "start_line": 50, "end_line": 60
            }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        assert!(data["lines"].as_array().unwrap().is_empty());
        assert_eq!(data["total_lines"].as_u64().unwrap(), 5);
    }

    #[test]
    fn read_text_lines_returns_error_when_start_line_greater_than_end_line() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["a", "b", "c"]);
        register_file(
            &mut conn,
            "foundation:File_r5",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r5", "start_line": 5, "end_line": 2
            }),
        );

        assert!(!result.success);
        assert!(result.error.unwrap().contains("end_line"));
    }

    #[test]
    fn read_text_lines_truncates_long_lines_and_reports_total_chars() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let long_line = "x".repeat(8000);
        let tmp = write_temp_file(&[&long_line]);
        register_file(
            &mut conn,
            "foundation:File_r6",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r6", "start_line": 1, "end_line": 1
            }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        let lines = data["lines"].as_array().unwrap();
        let line = &lines[0];
        assert_eq!(line["total_chars"].as_u64().unwrap(), 8000);
        assert_eq!(
            line["content"].as_str().unwrap().len(),
            DEFAULT_MAX_LINE_CHARS
        );
        assert_eq!(line["truncated"].as_bool().unwrap(), true);
    }

    #[test]
    fn read_text_lines_returns_char_slice_when_start_char_and_end_char_are_provided() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["abcdefghij"]);
        register_file(
            &mut conn,
            "foundation:File_r7",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r7", "start_line": 1, "end_line": 1,
                "start_char": 5, "end_char": 10
            }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        let line = &data["lines"].as_array().unwrap()[0];
        assert_eq!(line["content"].as_str().unwrap(), "efghij");
        assert_eq!(line["total_chars"].as_u64().unwrap(), 10);
    }

    #[test]
    fn read_text_lines_supports_iterative_reading_of_long_line_via_start_char() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let long_line = (0..10000u32)
            .map(|i| char::from_digit(i % 10, 10).unwrap())
            .collect::<String>();
        let tmp = write_temp_file(&[&long_line]);
        register_file(
            &mut conn,
            "foundation:File_r8",
            tmp.path().to_str().unwrap(),
        );

        let result = read_text_lines(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_r8", "start_line": 1, "end_line": 1,
                "start_char": 4097, "end_char": 8192
            }),
        );

        assert!(result.success);
        let data = result.result.unwrap();
        let line = &data["lines"].as_array().unwrap()[0];
        assert_eq!(line["total_chars"].as_u64().unwrap(), 10000);
        assert_eq!(line["content"].as_str().unwrap().len(), 4096); // 8192 - 4097 + 1
    }

    // ── unzip_file ───────────────────────────────────────────────────────────

    fn write_temp_zip(entries: &[(&str, &[u8])]) -> NamedTempFile {
        write_temp_zip_inner(entries, None)
    }

    fn write_temp_encrypted_zip(entries: &[(&str, &[u8])], password: &str) -> NamedTempFile {
        write_temp_zip_inner(entries, Some(password))
    }

    fn write_temp_zip_inner(entries: &[(&str, &[u8])], password: Option<&str>) -> NamedTempFile {
        use zip::unstable::write::FileOptionsExt;
        let mut f = NamedTempFile::new().expect("create temp zip");
        {
            let mut w = zip::ZipWriter::new(f.as_file_mut());
            let mut opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            if let Some(pw) = password {
                opts = opts
                    .with_deprecated_encryption(pw.as_bytes())
                    .expect("configure encrypted ZIP test entry");
            }
            for (name, data) in entries {
                w.start_file(*name, opts).expect("start entry");
                w.write_all(data).expect("write entry");
            }
            w.finish().expect("finish zip");
        }
        f
    }

    #[test]
    fn unzip_file_lists_entries_when_extract_path_is_omitted() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_zip(&[
            ("extrato.csv", b"Data,Valor\n" as &[u8]),
            ("leia-me.txt", b"ola" as &[u8]),
        ]);
        register_file(
            &mut conn,
            "foundation:File_z1",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_z1" }),
        );

        assert!(result.success, "{:?}", result.error);
        let data = result.result.unwrap();
        let files: Vec<&str> = data["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(files, vec!["extrato.csv", "leia-me.txt"]);
        assert!(
            data.get("content").is_none(),
            "listing must not extract content"
        );
    }

    #[test]
    fn unzip_file_returns_csv_content_with_line_count_and_mime() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let csv = "Data,Valor,Identificador,Descricao\n2026-08-01,-10.50,abc,Padaria\n";
        let tmp = write_temp_zip(&[("extrato.csv", csv.as_bytes())]);
        register_file(
            &mut conn,
            "foundation:File_z2",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z2", "extract_path": "extrato.csv"
            }),
        );

        assert!(result.success, "{:?}", result.error);
        let data = result.result.unwrap();
        assert_eq!(data["content"].as_str().unwrap(), csv);
        assert_eq!(data["file_name"].as_str().unwrap(), "extrato.csv");
        assert_eq!(data["mime_type"].as_str().unwrap(), "text/csv");
        assert_eq!(data["total_lines"].as_u64().unwrap(), 2);
        assert_eq!(data["encoding"].as_str().unwrap(), "utf-8");
    }

    #[test]
    fn unzip_file_resolves_a_bare_file_name_inside_a_folder() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_zip(&[("extrato/2026-08/extrato.csv", b"a,b\n1,2\n" as &[u8])]);
        register_file(
            &mut conn,
            "foundation:File_z3",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z3", "extract_path": "extrato.csv"
            }),
        );

        assert!(result.success, "{:?}", result.error);
        let data = result.result.unwrap();
        assert_eq!(data["file_name"].as_str().unwrap(), "extrato.csv");
        assert_eq!(data["total_lines"].as_u64().unwrap(), 2);
    }

    #[test]
    fn unzip_file_errors_and_lists_available_entries_when_path_is_unknown() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_zip(&[("extrato.csv", b"a\n" as &[u8])]);
        register_file(
            &mut conn,
            "foundation:File_z4",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z4", "extract_path": "nao-existe.csv"
            }),
        );

        assert!(!result.success);
        let msg = result.error.unwrap();
        assert!(msg.contains("nao-existe.csv"), "{}", msg);
        assert!(
            msg.contains("extrato.csv"),
            "error must list what IS inside: {}",
            msg
        );
    }

    #[test]
    fn unzip_file_falls_back_to_windows_1252_for_latin1_statements() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        // "Descrição" encoded as Latin-1: 0xE7 = ç, 0xE3 = ã
        let latin1: Vec<u8> = b"Descri\xE7\xE3o\nPadaria\n".to_vec();
        let tmp = write_temp_zip(&[("extrato.csv", latin1.as_slice())]);
        register_file(
            &mut conn,
            "foundation:File_z5",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z5", "extract_path": "extrato.csv"
            }),
        );

        assert!(result.success, "{:?}", result.error);
        let data = result.result.unwrap();
        assert!(data["content"].as_str().unwrap().starts_with("Descrição"));
        assert_eq!(data["encoding"].as_str().unwrap(), "windows-1252");
    }

    #[test]
    fn unzip_file_rejects_a_file_that_is_not_a_zip() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_file(&["not,a,zip"]);
        register_file(
            &mut conn,
            "foundation:File_z6",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_z6" }),
        );

        assert!(!result.success);
        assert!(result.error.unwrap().contains("not a readable ZIP archive"));
    }

    #[test]
    fn unzip_file_refuses_binary_entries() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let png: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01];
        let tmp = write_temp_zip(&[("scan.png", png)]);
        register_file(
            &mut conn,
            "foundation:File_z7",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z7", "extract_path": "scan.png"
            }),
        );

        assert!(!result.success);
        assert!(result.error.unwrap().contains("binary"));
    }

    #[test]
    fn unzip_file_requires_file_iri() {
        let conn = setup_test_db();
        let result = unzip_file(&conn, &serde_json::json!({}));
        assert!(!result.success);
        assert!(result.error.unwrap().contains("file_iri"));
    }

    #[test]
    fn unzip_file_listing_flags_a_password_protected_archive() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_encrypted_zip(&[("extrato.csv", b"a,b\n" as &[u8])], "segredo123");
        register_file(
            &mut conn,
            "foundation:File_z8",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_z8" }),
        );

        assert!(result.success, "{:?}", result.error);
        let data = result.result.unwrap();
        assert_eq!(data["encrypted"].as_bool().unwrap(), true);
        assert_eq!(data["files"][0].as_str().unwrap(), "extrato.csv");
    }

    #[test]
    fn unzip_file_listing_flags_a_plain_archive_as_not_encrypted() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_zip(&[("extrato.csv", b"a,b\n" as &[u8])]);
        register_file(
            &mut conn,
            "foundation:File_z9",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({ "file_iri": "foundation:File_z9" }),
        );

        assert_eq!(
            result.result.unwrap()["encrypted"].as_bool().unwrap(),
            false
        );
    }

    #[test]
    fn unzip_file_extracts_a_protected_entry_with_the_right_password() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let csv = "Data,Valor\n2026-08-01,-10.50\n";
        let tmp = write_temp_encrypted_zip(&[("extrato.csv", csv.as_bytes())], "123456");
        register_file(
            &mut conn,
            "foundation:File_z10",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z10", "extract_path": "extrato.csv", "password": "123456"
            }),
        );

        assert!(result.success, "{:?}", result.error);
        assert_eq!(result.result.unwrap()["content"].as_str().unwrap(), csv);
    }

    #[test]
    fn unzip_file_says_a_password_is_needed_instead_of_failing_opaquely() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_encrypted_zip(&[("extrato.csv", b"a,b\n" as &[u8])], "123456");
        register_file(
            &mut conn,
            "foundation:File_z11",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z11", "extract_path": "extrato.csv"
            }),
        );

        assert!(!result.success);
        let msg = result.error.unwrap();
        assert!(msg.contains("password-protected"), "{}", msg);
        assert!(msg.contains("password"), "{}", msg);
    }

    #[test]
    fn unzip_file_reports_a_wrong_password() {
        let mut conn = setup_test_db();
        setup_file_ontology(&mut conn);
        let tmp = write_temp_encrypted_zip(&[("extrato.csv", b"a,b\n" as &[u8])], "123456");
        register_file(
            &mut conn,
            "foundation:File_z12",
            tmp.path().to_str().unwrap(),
        );

        let result = unzip_file(
            &conn,
            &serde_json::json!({
                "file_iri": "foundation:File_z12", "extract_path": "extrato.csv", "password": "999999"
            }),
        );

        assert!(!result.success);
        assert!(result.error.unwrap().contains("Wrong password"));
    }
}
