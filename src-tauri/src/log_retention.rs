use chrono::{DateTime, Duration as ChronoDuration, NaiveDateTime, Utc};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const ARCHIVE_PREFIX: &str = "application-archive-";
const RETENTION_DAYS: i64 = 3;
const DAY_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub fn start() -> Result<(), String> {
    let active_path = crate::diagnostics::get_log_file_path()?;
    let log_directory = active_path
        .parent()
        .ok_or_else(|| "Application log path has no parent directory".to_string())?
        .to_path_buf();

    recover_archive_artifacts(&log_directory).map_err(|error| error.to_string())?;
    rotate_active_log(&active_path).map_err(|error| error.to_string())?;

    thread::Builder::new()
        .name("foundation-log-retention".into())
        .spawn(move || {
            let mut checked_day = Utc::now().date_naive();
            cleanup_archives(&log_directory);

            loop {
                thread::sleep(DAY_CHECK_INTERVAL);
                let now = Utc::now();
                let current_day = now.date_naive();
                if current_day != checked_day {
                    if let Err(error) = rotate_active_log(&log_directory.join("application.log")) {
                        eprintln!("failed to rotate application log: {error}");
                    }
                    checked_day = current_day;
                    cleanup_archives(&log_directory);
                }
            }
        })
        .map_err(|error| format!("Failed to start log retention worker: {error}"))?;

    Ok(())
}

pub fn clear_logs() -> Result<(), String> {
    let active_path = crate::diagnostics::get_log_file_path()?;
    let directory = active_path
        .parent()
        .ok_or_else(|| "Application log path has no parent directory".to_string())?;

    for entry in fs::read_dir(directory).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path == active_path || is_log_artifact(&path) {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("Failed to remove {}: {error}", path.display())),
            }
        }
    }

    Ok(())
}

fn rotate_active_log(active_path: &Path) -> std::io::Result<()> {
    let metadata = match fs::metadata(active_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.len() == 0 {
        return Ok(());
    }

    let parent = active_path
        .parent()
        .ok_or_else(|| std::io::Error::other("Application log path has no parent directory"))?;
    let stamp = Utc::now().timestamp_millis();
    let archive_path = parent.join(format!("{ARCHIVE_PREFIX}{stamp}.log"));
    fs::rename(active_path, archive_path)?;
    File::create(active_path)?;
    Ok(())
}

// @story foundation:UserStory_1775262472844
// @ac foundation:AcceptanceCriterion_1797093901271
fn cleanup_archives(directory: &Path) {
    if let Err(error) = recover_archive_artifacts(directory) {
        eprintln!("failed to recover interrupted log cleanup: {error}");
    }
    let cutoff = Utc::now() - ChronoDuration::days(RETENTION_DAYS);
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            eprintln!("failed to list application log archives: {error}");
            return;
        }
    };

    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                eprintln!("failed to read application log archive entry: {error}");
                continue;
            }
        };
        if !is_archive_path(&path) {
            continue;
        }
        if let Err(error) = compact_archive(&path, cutoff) {
            eprintln!(
                "failed to prune application log {}: {error}",
                path.display()
            );
        }
    }
}

fn is_archive_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(ARCHIVE_PREFIX) && name.ends_with(".log"))
}

fn is_log_artifact(path: &Path) -> bool {
    if is_archive_path(path) {
        return true;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.starts_with(ARCHIVE_PREFIX)
                && (name.ends_with(".log.tmp") || name.ends_with(".log.old"))
        })
}

fn recover_archive_artifacts(directory: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };

        if let Some(target_name) = name.strip_suffix(".log.old") {
            let target_path = path.with_file_name(format!("{target_name}.log"));
            if target_path.exists() {
                fs::remove_file(path)?;
            } else {
                fs::rename(path, target_path)?;
            }
        } else if let Some(target_name) = name.strip_suffix(".tmp") {
            let target_path = path.with_file_name(target_name);
            if target_path.exists() {
                fs::remove_file(path)?;
            } else {
                fs::rename(path, target_path)?;
            }
        }
    }
    Ok(())
}

fn compact_archive(path: &Path, cutoff: DateTime<Utc>) -> std::io::Result<()> {
    let input = File::open(path)?;
    let temp_path = archive_temp_path(path);
    let output = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temp_path)?;

    let mut reader = BufReader::new(input);
    let mut writer = BufWriter::new(output);
    let mut line = Vec::new();
    let mut current_record_is_recent = true;
    let mut kept_any_line = false;
    let mut removed_any_line = false;

    loop {
        line.clear();
        let bytes_read = reader.read_until(b'\n', &mut line)?;
        if bytes_read == 0 {
            break;
        }

        if let Some(timestamp) = parse_log_timestamp(&line) {
            current_record_is_recent = timestamp >= cutoff;
        }

        if current_record_is_recent {
            writer.write_all(&line)?;
            kept_any_line = true;
        } else {
            removed_any_line = true;
        }
    }

    writer.flush()?;
    writer.get_ref().sync_all()?;
    drop(writer);
    drop(reader);

    if !removed_any_line {
        fs::remove_file(&temp_path)?;
        return Ok(());
    }

    if !kept_any_line {
        fs::remove_file(&temp_path)?;
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
    }

    replace_file(&temp_path, path)
}

fn archive_temp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

fn replace_file(temp_path: &Path, original_path: &Path) -> std::io::Result<()> {
    match fs::rename(temp_path, original_path) {
        Ok(()) => Ok(()),
        Err(_error) if original_path.exists() => {
            let backup_path = original_path.with_extension("log.old");
            if backup_path.exists() {
                fs::remove_file(&backup_path)?;
            }
            fs::rename(original_path, &backup_path)?;
            match fs::rename(temp_path, original_path) {
                Ok(()) => {
                    fs::remove_file(backup_path)?;
                    Ok(())
                }
                Err(replace_error) => {
                    let _ = fs::rename(&backup_path, original_path);
                    Err(replace_error)
                }
            }
        }
        Err(error) => Err(error),
    }
}

fn parse_log_timestamp(line: &[u8]) -> Option<DateTime<Utc>> {
    let line = std::str::from_utf8(line).ok()?;
    let closing_bracket = line.find(']')?;
    let timestamp = line.get(1..closing_bracket)?.strip_suffix(" UTC")?;
    NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .map(|timestamp| timestamp.and_utc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use tempfile::tempdir;

    #[test]
    fn archive_cleanup_keeps_only_recent_records_and_their_continuations() {
        let directory = tempdir().unwrap();
        let archive = directory.path().join("application-archive-test.log");
        fs::write(
            &archive,
            concat!(
                "[2026-11-14 10:00:00.000 UTC] [BACKEND] [INFO] expired\n",
                "expired continuation\n",
                "[2026-11-17 10:00:00.000 UTC] [BACKEND] [INFO] retained\n",
                "retained continuation\n"
            ),
        )
        .unwrap();

        compact_archive(
            &archive,
            DateTime::parse_from_rfc3339("2026-11-15T10:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        )
        .unwrap();

        let mut result = String::new();
        File::open(archive)
            .unwrap()
            .read_to_string(&mut result)
            .unwrap();
        assert_eq!(
            result,
            "[2026-11-17 10:00:00.000 UTC] [BACKEND] [INFO] retained\nretained continuation\n"
        );
    }

    #[test]
    fn archive_cleanup_removes_files_with_no_recent_records() {
        let directory = tempdir().unwrap();
        let archive = directory.path().join("application-archive-test.log");
        fs::write(&archive, "[2026-11-10 10:00:00.000 UTC] expired\n").unwrap();

        compact_archive(
            &archive,
            DateTime::parse_from_rfc3339("2026-11-15T10:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        )
        .unwrap();

        assert!(!archive.exists());
    }

    #[test]
    fn rotation_moves_the_current_log_to_an_archive() {
        let directory = tempdir().unwrap();
        let active = directory.path().join("application.log");
        fs::write(&active, "log line\n").unwrap();

        rotate_active_log(&active).unwrap();

        assert!(active.exists());
        assert_eq!(fs::metadata(active).unwrap().len(), 0);
        let archived = fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| is_archive_path(path))
            .unwrap();
        assert_eq!(fs::read_to_string(archived).unwrap(), "log line\n");
    }
}
