use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::owl::{Individual, Object};

pub fn mime_to_file_type_iri(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "image/jpeg" => Some("foundation:FileType_JPEG"),
        "image/png" => Some("foundation:FileType_PNG"),
        "image/gif" => Some("foundation:FileType_GIF"),
        "image/webp" => Some("foundation:FileType_WEBP"),
        "image/bmp" => Some("foundation:FileType_BMP"),
        "image/tiff" => Some("foundation:FileType_TIFF"),
        "image/svg+xml" => Some("foundation:FileType_SVG"),
        "application/pdf" => Some("foundation:FileType_PDF"),
        "text/plain" => Some("foundation:FileType_TXT"),
        "text/csv" => Some("foundation:FileType_1793272906262"),
        _ => None,
    }
}

pub fn mime_from_extension(file_name: &str) -> &'static str {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("pdf") => "application/pdf",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("tif") | Some("tiff") => "image/tiff",
        Some("svg") => "image/svg+xml",
        Some("txt") | Some("md") | Some("log") => "text/plain",
        Some("csv") => "text/csv",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        _ => "application/octet-stream",
    }
}

pub fn sha256_hex(raw: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(raw)))
}

pub fn sanitize_filename(file_name: &str) -> String {
    file_name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_")
}

#[derive(Clone, Copy)]
pub struct FileMetadata<'a> {
    pub iri: &'a str,
    pub class_iri: &'a str,
    pub icon: &'a str,
    pub file_name: &'a str,
    pub stored_path: &'a str,
    pub size: i64,
    pub hash: &'a str,
    pub mime_type: &'a str,
    pub timestamp_ms: i64,
    pub origin: &'a str,
}

// @story foundation:UserStory_1778074850125
// @ac foundation:AcceptanceCriterion_1780781396947
pub fn assert_file_individual(
    conn: &mut Connection,
    meta: &FileMetadata<'_>,
) -> Result<(), String> {
    let ind = Individual::new(meta.iri);
    let FileMetadata {
        class_iri,
        icon,
        file_name,
        stored_path,
        size,
        hash,
        mime_type,
        timestamp_ms,
        origin,
        ..
    } = *meta;

    ind.assert(conn, class_iri, file_name, icon, origin)
        .map_err(|e| format!("Failed to create File entity: {}", e))?;

    ind.add_property(
        conn,
        "foundation:fileName",
        vec![Object::Literal {
            value: file_name.to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }],
        origin,
    )
    .map_err(|e| format!("Failed to set fileName: {}", e))?;

    ind.add_property(
        conn,
        "foundation:filePath",
        vec![Object::Literal {
            value: stored_path.to_string(),
            datatype: Some("xsd:anyURI".to_string()),
            language: None,
        }],
        origin,
    )
    .map_err(|e| format!("Failed to set filePath: {}", e))?;

    ind.add_property(
        conn,
        "foundation:fileSize",
        vec![Object::Integer(size)],
        origin,
    )
    .map_err(|e| format!("Failed to set fileSize: {}", e))?;

    ind.add_property(
        conn,
        "foundation:fileHash",
        vec![Object::Literal {
            value: hash.to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        }],
        origin,
    )
    .map_err(|e| format!("Failed to set fileHash: {}", e))?;

    if let Some(ft_iri) = mime_to_file_type_iri(mime_type) {
        ind.add_property(
            conn,
            "foundation:hasFileType",
            vec![Object::Iri(ft_iri.to_string())],
            origin,
        )
        .map_err(|e| format!("Failed to set hasFileType: {}", e))?;
    }

    let date = chrono::DateTime::from_timestamp_millis(timestamp_ms)
        .unwrap_or_default()
        .to_rfc3339();
    ind.add_property(
        conn,
        "foundation:uploadDate",
        vec![Object::DateTime(date)],
        origin,
    )
    .map_err(|e| format!("Failed to set uploadDate: {}", e))?;

    Ok(())
}

/// Persist ordinary attachment bytes and upsert the corresponding `File`
/// entity without linking it to a domain entity. Callers can include the
/// returned IRI in their own atomic domain write.
pub async fn persist_attachment_bytes(
    executor: &crate::owl::DbExecutor,
    file_name: &str,
    mime_type: &str,
    bytes: Vec<u8>,
    origin: &str,
) -> Result<String, String> {
    let safe_name = sanitize_filename(file_name).trim().to_string();
    if safe_name.is_empty() || mime_type.trim().is_empty() || bytes.is_empty() {
        return Err("attachment_metadata_invalid".into());
    }
    let digest = sha256_hex(&bytes);
    let digest_hex = digest.strip_prefix("sha256:").unwrap_or(&digest);
    let extension = std::path::Path::new(&safe_name)
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty() && value.len() <= 12 && value.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_ascii_lowercase)
        .or_else(|| mime_extension(mime_type).map(str::to_string))
        .unwrap_or_else(|| "bin".to_string());
    let file_iri = format!("foundation:File_{digest_hex}");
    let name = if std::path::Path::new(&safe_name).extension().is_some() {
        safe_name
    } else {
        format!("{safe_name}.{extension}")
    };
    let directory = crate::paths::attachments_dir();
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|_| "attachment_storage_unavailable".to_string())?;
    let path = directory.join(format!("attachment_{digest_hex}.{extension}"));
    let already_valid = tokio::fs::read(&path)
        .await
        .ok()
        .is_some_and(|existing| sha256_hex(&existing) == digest);
    if !already_valid {
        let temporary = directory.join(format!(".attachment_{}.tmp", uuid::Uuid::new_v4()));
        tokio::fs::write(&temporary, bytes)
            .await
            .map_err(|_| "attachment_storage_unavailable".to_string())?;
        tokio::fs::rename(&temporary, &path)
            .await
            .map_err(|_| "attachment_storage_unavailable".to_string())?;
    }
    let stored_path = crate::paths::to_portable_path(&path);
    let size = tokio::fs::metadata(&path)
        .await
        .map_err(|_| "attachment_storage_unavailable".to_string())?
        .len() as i64;
    let origin = origin.to_string();
    let file_iri_for_write = file_iri.clone();
    let name_for_write = name.clone();
    let stored_path_for_write = stored_path.clone();
    let digest_for_write = digest.clone();
    let mime_type = mime_type.to_string();
    executor.write(move |conn| {
        crate::owl::with_transaction(conn, |conn| {
            assert_file_individual(conn, &FileMetadata {
                iri: &file_iri_for_write,
                class_iri: "foundation:File",
                icon: "attach_file",
                file_name: &name_for_write,
                stored_path: &stored_path_for_write,
                size,
                hash: &digest_for_write,
                mime_type: &mime_type,
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                origin: &origin,
            })?;
            Ok(file_iri_for_write)
        })
    }).await
}

fn mime_extension(mime_type: &str) -> Option<&'static str> {
    match mime_type.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "video/mp4" => Some("mp4"),
        "audio/ogg" => Some("ogg"),
        "audio/mpeg" => Some("mp3"),
        "application/pdf" => Some("pdf"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::mime_to_file_type_iri;

    #[test]
    fn csv_uses_the_canonical_file_type_individual() {
        assert_eq!(
            mime_to_file_type_iri("text/csv"),
            Some("foundation:FileType_1793272906262")
        );
    }
}
