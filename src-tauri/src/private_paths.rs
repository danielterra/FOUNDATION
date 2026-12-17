//! Foundation application-specific private WhatsApp storage paths.

use std::path::{Component, Path, PathBuf};

fn app_support_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join(foundation_core::paths::app_dir_name())
}

pub fn whatsapp_private_dir(root: &str) -> PathBuf {
    app_support_dir()
        .join("whatsapp")
        .join(whatsapp_root_name(root))
}

pub fn whatsapp_staging_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(foundation_core::paths::app_dir_name())
        .join("whatsapp-staging")
}

pub fn whatsapp_private_roots() -> [&'static str; 4] {
    [
        "whatsapp_history_raw",
        "whatsapp_history_notifications",
        "whatsapp_inbound_envelopes",
        "whatsapp_quoted_snapshots",
    ]
}

pub fn is_whatsapp_private_path(path: &Path, root: &str) -> bool {
    let Some(new_root) = (match root {
        "whatsapp_history_raw"
        | "whatsapp_history_notifications"
        | "whatsapp_inbound_envelopes"
        | "whatsapp_quoted_snapshots" => Some(whatsapp_private_dir(root)),
        _ => None,
    }) else {
        return false;
    };
    path.starts_with(new_root)
        || path.starts_with(foundation_core::paths::attachments_dir().join(root))
}

pub fn legacy_whatsapp_private_file(path: &Path) -> Option<(&'static str, String)> {
    // Older history imports placed quoted snapshots inside the history RAW
    // directory. They belong in the dedicated private snapshots directory.
    let nested_quotes = foundation_core::paths::attachments_dir()
        .join("whatsapp_history_raw")
        .join("whatsapp_quoted_snapshots");
    if let Ok(relative) = path.strip_prefix(nested_quotes) {
        if let Some(filename) = single_legacy_filename(relative) {
            return Some(("whatsapp_quoted_snapshots", filename));
        }
    }
    for root in whatsapp_private_roots() {
        let legacy = foundation_core::paths::attachments_dir().join(root);
        let Ok(relative) = path.strip_prefix(legacy) else {
            continue;
        };
        if let Some(filename) = single_legacy_filename(relative) {
            return Some((root, filename));
        }
    }
    None
}

fn single_legacy_filename(relative: &Path) -> Option<String> {
    let mut components = relative.components();
    let Component::Normal(filename) = components.next()? else {
        return None;
    };
    if components.next().is_some() {
        return None;
    }
    let filename = filename.to_str()?;
    if filename.is_empty() || filename == "." || filename == ".." || filename.contains(':') {
        return None;
    }
    Some(filename.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_nested_legacy_quotes_without_accepting_arbitrary_subdirectories() {
        let base = foundation_core::paths::attachments_dir().join("whatsapp_history_raw");
        assert_eq!(
            legacy_whatsapp_private_file(&base.join("whatsapp_quoted_snapshots").join("quoted.pb")),
            Some(("whatsapp_quoted_snapshots", "quoted.pb".to_owned()))
        );
        assert_eq!(
            legacy_whatsapp_private_file(&base.join("other").join("file.pb")),
            None
        );
        assert_eq!(
            legacy_whatsapp_private_file(
                &base
                    .join("whatsapp_quoted_snapshots")
                    .join("nested")
                    .join("file.pb")
            ),
            None
        );
    }
}

pub fn ensure_whatsapp_private_dir(root: &str) -> Result<PathBuf, String> {
    let app = app_support_dir();
    let whatsapp = app.join("whatsapp");
    let leaf = whatsapp_private_dir(root);
    ensure_private_directory(&app)?;
    ensure_private_directory(&whatsapp)?;
    ensure_private_directory(&leaf)?;
    Ok(leaf)
}

pub fn ensure_whatsapp_staging_dir() -> Result<PathBuf, String> {
    let cache = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(foundation_core::paths::app_dir_name());
    let staging = whatsapp_staging_dir();
    ensure_private_directory(&cache)?;
    ensure_private_directory(&staging)?;
    Ok(staging)
}

pub fn ensure_private_directory(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|_| "Private application directory unavailable".to_string())?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| "Private application directory unavailable".to_string())?;
    if !metadata.file_type().is_dir() {
        return Err("Private application directory is not a directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| "Private application directory permissions unavailable".to_string())?;
        }
        let verified = std::fs::symlink_metadata(path)
            .map_err(|_| "Private application directory unavailable".to_string())?;
        if !verified.file_type().is_dir() || verified.permissions().mode() & 0o077 != 0 {
            return Err("Private application directory permissions invalid".into());
        }
    }
    Ok(())
}

pub fn resolve_path(stored: &str) -> PathBuf {
    if stored.starts_with("appdata://") {
        return resolve_appdata_path(stored)
            .unwrap_or_else(|| PathBuf::from(".foundation-invalid-appdata-locator"));
    }
    if let Some(relative) = stored.strip_prefix("appcache://whatsapp/") {
        if !relative.is_empty()
            && !relative.contains('\\')
            && !relative.contains(':')
            && !relative
                .split('/')
                .any(|part| part == ".." || part.is_empty())
        {
            return whatsapp_staging_dir().join(relative);
        }
        return PathBuf::from(".foundation-invalid-appcache-locator");
    }
    foundation_core::paths::resolve_path(stored)
}

pub fn to_portable_path(path: &Path) -> String {
    if let Ok(relative) = path.strip_prefix(app_support_dir()) {
        let value = relative.to_string_lossy().replace('\\', "/");
        if value.starts_with("whatsapp/") {
            return format!("appdata://{value}");
        }
    }
    foundation_core::paths::to_portable_path(path)
}

fn resolve_appdata_path(locator: &str) -> Option<PathBuf> {
    let mut parts = locator.strip_prefix("appdata://")?.split('/');
    if parts.next()? != "whatsapp" {
        return None;
    }
    let root = match parts.next()? {
        "history_raw" => "whatsapp_history_raw",
        "history_notifications" => "whatsapp_history_notifications",
        "inbound_envelopes" => "whatsapp_inbound_envelopes",
        "quoted_snapshots" => "whatsapp_quoted_snapshots",
        _ => return None,
    };
    let filename = parts.next()?;
    if parts.next().is_some()
        || filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains(['\\', ':'])
    {
        return None;
    }
    Some(whatsapp_private_dir(root).join(filename))
}

fn whatsapp_root_name(root: &str) -> &'static str {
    match root {
        "whatsapp_history_raw" => "history_raw",
        "whatsapp_history_notifications" => "history_notifications",
        "whatsapp_inbound_envelopes" => "inbound_envelopes",
        "whatsapp_quoted_snapshots" => "quoted_snapshots",
        _ => "unknown",
    }
}
