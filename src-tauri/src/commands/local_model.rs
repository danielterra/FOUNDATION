use crate::ai::local::{splash, LocalChatProtocol};
use futures_util::StreamExt;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use tauri::{AppHandle, Emitter, Manager, State};

pub(crate) const MODEL_IDENTIFIER: &str = crate::core_ontology::ai_services::LOCAL_GEMMA_E4B;
pub(crate) const MODEL_12B_IDENTIFIER: &str = crate::core_ontology::ai_services::LOCAL_GEMMA_12B;
const MODEL_EXPECTED_SIZE: u64 = 4_977_171_584;
const MODEL_EXPECTED_SHA256: &str =
    "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87";

#[derive(Clone, Copy)]
pub(crate) struct LocalModelDescriptor {
    pub identifier: &'static str,
    pub protocol: LocalChatProtocol,
    pub download_url: &'static str,
    pub expected_size_bytes: u64,
    pub expected_sha256: &'static str,
    // Upper bound for both FP16 KV caches at the shipped GGUF geometry.
    pub kv_bytes_per_token: u64,
}

impl LocalModelDescriptor {
    pub(crate) fn estimated_memory_bytes(self, context_tokens: u32) -> u64 {
        // The largest measured CPU + Metal compute buffers were 876 MiB (12B).
        const COMPUTE_AND_RUNTIME_BYTES: u64 = 1024 * 1024 * 1024;
        self.expected_size_bytes
            + self.kv_bytes_per_token * u64::from(context_tokens)
            + COMPUTE_AND_RUNTIME_BYTES
    }
}

// Settings compares a short conversation profile. Inference sizes each request separately.
const REFERENCE_CONTEXT_TOKENS: u32 = 4096;

pub(crate) fn physical_memory_bytes() -> Option<u64> {
    let bytes = super::setup_system_info::get_memory_info().capacity_bytes;
    (bytes > 0).then_some(bytes)
}

pub(crate) fn resolve_local_model(identifier: &str) -> Result<LocalModelDescriptor, String> {
    match identifier {
        MODEL_IDENTIFIER => Ok(LocalModelDescriptor {
            identifier: MODEL_IDENTIFIER,
            protocol: LocalChatProtocol::Gemma4V1 { supports_thinking: true },
            download_url: "https://huggingface.co/unsloth/gemma-4-E4B-it-GGUF/resolve/main/gemma-4-E4B-it-Q4_K_M.gguf",
            expected_size_bytes: MODEL_EXPECTED_SIZE,
            expected_sha256: MODEL_EXPECTED_SHA256,
            kv_bytes_per_token: 56 * 1024,
        }),
        MODEL_12B_IDENTIFIER => Ok(LocalModelDescriptor {
            identifier: MODEL_12B_IDENTIFIER,
            protocol: LocalChatProtocol::Gemma4V1 { supports_thinking: false },
            download_url: "https://huggingface.co/unsloth/gemma-4-12B-it-GGUF/resolve/main/gemma-4-12b-it-Q4_K_M.gguf",
            expected_size_bytes: 7_121_861_440,
            expected_sha256: "0a270ec9fe6b34f4a0d33992b6135117b484ebc4766ab76b51d4ae8c457e4c42",
            kv_bytes_per_token: 336 * 1024,
        }),
        _ => Err(format!("Unsupported local model identifier: {identifier}")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalModelAvailability {
    Ready { path: PathBuf, size_bytes: u64 },
    Incomplete { size_bytes: u64 },
    Missing,
}

impl LocalModelAvailability {
    pub(crate) fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    fn status_fields(&self) -> (bool, String, u64) {
        match self {
            Self::Ready { path, size_bytes } => {
                (true, path.to_string_lossy().into_owned(), *size_bytes)
            }
            Self::Incomplete { size_bytes } => (false, String::new(), *size_bytes),
            Self::Missing => (false, String::new(), 0),
        }
    }
}

pub struct LocalModelDownloadState {
    pub active_model: Arc<std::sync::Mutex<Option<String>>>,
    pub cancel_flag: Arc<AtomicBool>,
}

impl Default for LocalModelDownloadState {
    fn default() -> Self {
        Self {
            active_model: Arc::new(std::sync::Mutex::new(None)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
        }
    }
}

fn user_model_path(app: &AppHandle, identifier: &str) -> Option<std::path::PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|p| p.join("models").join(identifier))
}

fn resource_model_path(app: &AppHandle, identifier: &str) -> std::path::PathBuf {
    app.path()
        .resource_dir()
        .ok()
        .filter(|p| p.as_os_str() != "")
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources"))
        .join("models")
        .join(identifier)
}

// @story foundation:UserStory_1776021428165
// @ac foundation:AcceptanceCriterion_1798500192048
pub fn resolve_model_path(app: &AppHandle, identifier: &str) -> Result<PathBuf, String> {
    if identifier == splash::QWEN {
        if let LocalModelAvailability::Ready { path, .. } = local_model_availability(app, identifier)? {
            return Ok(path);
        }
        return Err("Select an installed local model. This Qwen4 package or runtime is unavailable.".into());
    }
    let model = resolve_local_model(identifier)?;
    Ok(resolve_model_path_from_paths(
        user_model_path(app, model.identifier).as_deref(),
        &resource_model_path(app, model.identifier),
    ))
}

fn resolve_model_path_from_paths(user_path: Option<&Path>, resource_path: &Path) -> PathBuf {
    user_path
        .filter(|path| path.exists())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| resource_path.to_path_buf())
}

pub(crate) fn installed_splash(app: &AppHandle) -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && local_model_availability(app, splash::QWEN).is_ok_and(|value| value.is_ready())
}

pub(crate) fn local_model_availability(
    app: &AppHandle,
    identifier: &str,
) -> Result<LocalModelAvailability, String> {
    if identifier == splash::QWEN {
        let path = resolve_model_path_from_paths(
            user_model_path(app, identifier).as_deref(),
            &resource_model_path(app, identifier),
        );
        return Ok(if splash::available(&path) {
            LocalModelAvailability::Ready { path, size_bytes: splash::TOTAL_BYTES }
        } else {
            LocalModelAvailability::Missing
        });
    }
    let model = resolve_local_model(identifier)?;
    Ok(inspect_local_model_paths(
        user_model_path(app, model.identifier).as_deref(),
        &resource_model_path(app, model.identifier),
        model.expected_size_bytes,
    ))
}

fn inspect_local_model_paths(
    user_path: Option<&Path>,
    resource_path: &Path,
    expected_size: u64,
) -> LocalModelAvailability {
    if let Some(path) = user_path {
        if path.exists() {
            let size_bytes = model_file_size(path).unwrap_or_default();
            return if is_valid_gguf_model(path, size_bytes, expected_size) {
                LocalModelAvailability::Ready {
                    path: path.to_path_buf(),
                    size_bytes,
                }
            } else {
                LocalModelAvailability::Incomplete { size_bytes }
            };
        }
    }

    if resource_path.exists() {
        let size_bytes = model_file_size(resource_path).unwrap_or_default();
        if is_valid_gguf_model(resource_path, size_bytes, expected_size) {
            return LocalModelAvailability::Ready {
                path: resource_path.to_path_buf(),
                size_bytes,
            };
        }
        let mut incomplete_size = size_bytes;

        if let Some(path) = user_path {
            let partial_path = path.with_extension("gguf.part");
            if let Some(partial_size) = model_file_size(&partial_path) {
                incomplete_size = incomplete_size.max(partial_size);
            }
        }

        return LocalModelAvailability::Incomplete {
            size_bytes: incomplete_size,
        };
    }

    let mut incomplete_size: Option<u64> = None;

    if let Some(path) = user_path {
        let partial_path = path.with_extension("gguf.part");
        if let Some(size_bytes) = model_file_size(&partial_path) {
            incomplete_size =
                Some(incomplete_size.map_or(size_bytes, |current| current.max(size_bytes)));
        }
    }

    match incomplete_size {
        Some(size_bytes) => LocalModelAvailability::Incomplete { size_bytes },
        None => LocalModelAvailability::Missing,
    }
}

fn model_file_size(path: &Path) -> Option<u64> {
    let metadata = std::fs::metadata(path).ok()?;
    metadata.is_file().then_some(metadata.len())
}

fn is_valid_gguf_model(path: &Path, size_bytes: u64, expected_size: u64) -> bool {
    if size_bytes != expected_size {
        return false;
    }
    let mut header = [0; 4];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && &header == b"GGUF"
}

// @story foundation:UserStory_1796920790716
// @ac foundation:AcceptanceCriterion_1796920800024
// @ac foundation:AcceptanceCriterion_1796920800130
fn assess_local_model_memory(physical_memory: Option<u64>, estimated_memory: u64) -> Option<bool> {
    physical_memory
        .filter(|bytes| *bytes > 0)
        .map(|bytes| bytes >= estimated_memory)
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776020468695
// @ac foundation:AcceptanceCriterion_1780672136584
// @ac foundation:AcceptanceCriterion_1780672136616
pub async fn setup__get_local_model_status(
    app: AppHandle,
    model_identifier: String,
    download_state: State<'_, LocalModelDownloadState>,
) -> Result<serde_json::Value, String> {
    // This offline package contains two GGUF shards and a draft model.
    // Never pass it to the single-file downloader.
    if model_identifier == splash::QWEN {
        let (exists, path, size) = local_model_availability(&app, &model_identifier)?.status_fields();
        if !exists { return Err("The offline Qwen4 package or its compatible local runtime is missing.".into()); }
        return Ok(serde_json::json!({
            "identifier": model_identifier, "exists": exists, "path": path,
            "sizeBytes": size, "sizeHuman": format!("{:.1} GiB", splash::TOTAL_BYTES as f64 / 1_073_741_824.0),
            "expectedSizeBytes": splash::TOTAL_BYTES, "partialBytes": 0, "isDownloading": false,
            "physicalMemoryBytes": physical_memory_bytes(), "estimatedMemoryBytes": null,
            "memoryCompatible": null
        }));
    }
    let model = resolve_local_model(&model_identifier)?;
    let (exists, path, size_bytes) =
        local_model_availability(&app, model.identifier)?.status_fields();
    let partial_path =
        user_model_path(&app, model.identifier).map(|p| p.with_extension("gguf.part"));
    let partial_bytes = partial_path
        .as_deref()
        .and_then(model_file_size)
        .unwrap_or(0);
    let is_downloading = download_state
        .active_model
        .lock()
        .map_err(|e| e.to_string())?
        .as_deref()
        == Some(model.identifier);
    let physical_memory_bytes = physical_memory_bytes();
    let estimated_memory_bytes = model.estimated_memory_bytes(REFERENCE_CONTEXT_TOKENS);
    let memory_compatible =
        assess_local_model_memory(physical_memory_bytes, estimated_memory_bytes);
    Ok(serde_json::json!({
        "identifier": model.identifier, "exists": exists, "path": path,
        "sizeBytes": size_bytes, "sizeHuman": format!("{:.1} GB", model.expected_size_bytes as f64 / 1_073_741_824.0),
        "expectedSizeBytes": model.expected_size_bytes, "partialBytes": partial_bytes,
        "isDownloading": is_downloading, "physicalMemoryBytes": physical_memory_bytes,
        "estimatedMemoryBytes": estimated_memory_bytes, "memoryCompatible": memory_compatible,
    }))
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776020468695
// @ac foundation:AcceptanceCriterion_1780672136616
// @ac foundation:AcceptanceCriterion_1780672136648
pub async fn setup__download_local_model(
    app: AppHandle,
    model_identifier: String,
    download_state: State<'_, LocalModelDownloadState>,
) -> Result<(), String> {
    let model = resolve_local_model(&model_identifier)?;
    let download_path = user_model_path(&app, model.identifier)
        .ok_or_else(|| "Could not determine the data directory".to_string())?;
    {
        let mut active = download_state
            .active_model
            .lock()
            .map_err(|e| e.to_string())?;
        if active.is_some() {
            return Err("Outro download de modelo está em andamento".into());
        }
        *active = Some(model.identifier.to_string());
    }
    download_state.cancel_flag.store(false, Ordering::SeqCst);
    let active_model = download_state.active_model.clone();
    let cancel_flag = download_state.cancel_flag.clone();
    tokio::spawn(async move {
        let result = do_download(&app, &download_path, cancel_flag, model).await;
        if let Ok(mut active) = active_model.lock() {
            *active = None;
        }
        match result {
            Ok(_) => {
                let _ = app.emit("local-model-download-complete", serde_json::json!({"identifier": model.identifier, "path": download_path.to_string_lossy()}));
            }
            Err(ref e) if e == "cancelled" => {
                let _ = app.emit("local-model-download-error", serde_json::json!({"identifier": model.identifier, "error": "Download cancelado", "cancelled": true}));
            }
            Err(e) => {
                let _ = app.emit(
                    "local-model-download-error",
                    serde_json::json!({"identifier": model.identifier, "error": e}),
                );
            }
        }
    });
    Ok(())
}

async fn do_download(
    app: &AppHandle,
    dest: &std::path::Path,
    cancel_flag: Arc<AtomicBool>,
    model: LocalModelDescriptor,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Error creating directory: {}", e))?;
    }

    // Keep partial file alongside final path to support resume
    let partial_path = dest.with_extension("gguf.part");

    let path_to_verify = partial_path.clone();
    let (existing_size, complete) = tokio::task::spawn_blocking(move || {
        prepare_partial_download(
            &path_to_verify,
            model.expected_size_bytes,
            model.expected_sha256,
        )
    })
    .await
    .map_err(|e| format!("Error verifying local model: {e}"))??;

    if complete {
        std::fs::rename(&partial_path, dest)
            .map_err(|e| format!("Error moving file to destination: {e}"))?;
        return Ok(());
    }

    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| format!("Error creating HTTP client: {}", e))?;

    let mut req = client.get(model.download_url);
    if existing_size > 0 {
        req = req.header("Range", format!("bytes={}-", existing_size));
    }

    let response = req
        .send()
        .await
        .map_err(|e| format!("Connection error: {}", e))?;

    let status = response.status();
    if !status.is_success() && status.as_u16() != 206 {
        return Err(format!("Server returned: {}", status));
    }

    let is_resume = status.as_u16() == 206;
    if is_resume {
        let expected_start = format!("bytes {existing_size}-");
        let content_range = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if !content_range.starts_with(&expected_start) {
            return Err("Invalid download resume range; partial file preserved".into());
        }
    }
    let content_len = response.content_length().unwrap_or(0);
    let total_bytes = if is_resume {
        existing_size + content_len
    } else if content_len > 0 {
        content_len
    } else {
        model.expected_size_bytes
    };

    let mut file = if is_resume && existing_size > 0 {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&partial_path)
            .map_err(|e| format!("Error opening partial file: {}", e))?
    } else {
        std::fs::File::create(&partial_path).map_err(|e| format!("Error creating file: {}", e))?
    };

    let mut downloaded = if is_resume { existing_size } else { 0 };
    let mut stream = response.bytes_stream();
    let mut last_emit = std::time::Instant::now();

    use std::io::Write;
    while let Some(chunk) = stream.next().await {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }

        let chunk = chunk.map_err(|e| format!("Error receiving data: {}", e))?;
        file.write_all(&chunk)
            .map_err(|e| format!("Error writing file: {}", e))?;
        downloaded += chunk.len() as u64;

        if last_emit.elapsed().as_millis() >= 250 {
            let percentage = if total_bytes > 0 {
                (downloaded as f64 / total_bytes as f64 * 100.0).min(100.0)
            } else {
                0.0
            };
            let _ = app.emit(
                "local-model-download-progress",
                serde_json::json!({
                    "identifier": model.identifier,
                    "downloadedBytes": downloaded,
                    "totalBytes": total_bytes,
                    "percentage": percentage,
                }),
            );
            last_emit = std::time::Instant::now();
        }
    }

    file.flush()
        .map_err(|e| format!("Error finalizing write: {}", e))?;
    drop(file);

    // Validate the complete file before exposing it as installed. An invalid
    // complete partial is discarded on the next retry, not resumed forever.
    let path_to_verify = partial_path.clone();
    let valid = tokio::task::spawn_blocking(move || {
        verify_downloaded_model(
            &path_to_verify,
            model.expected_size_bytes,
            model.expected_sha256,
        )
    })
    .await
    .map_err(|e| format!("Error verifying local model: {e}"))??;
    if !valid {
        return Err(
            "O arquivo baixado está incompleto ou inválido. Tente baixar novamente.".into(),
        );
    }

    std::fs::rename(&partial_path, dest)
        .map_err(|e| format!("Error moving file to destination: {}", e))?;

    Ok(())
}

fn prepare_partial_download(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<(u64, bool), String> {
    let size = match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, false)),
        Err(error) => return Err(format!("Error reading partial model: {error}")),
    };
    if size < expected_size {
        return Ok((size, false));
    }
    if size == expected_size && verify_downloaded_model(path, expected_size, expected_sha256)? {
        return Ok((size, true));
    }
    std::fs::remove_file(path)
        .map_err(|error| format!("Error removing invalid partial model: {error}"))?;
    Ok((0, false))
}

fn verify_downloaded_model(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Result<bool, String> {
    use sha2::{Digest, Sha256};
    let size = model_file_size(path).ok_or("Downloaded model file is unavailable")?;
    if size != expected_size {
        return Ok(false);
    }
    let mut file = File::open(path).map_err(|e| format!("Error reading downloaded model: {e}"))?;
    let mut header = [0u8; 4];
    file.read_exact(&mut header)
        .map_err(|e| format!("Error reading downloaded model: {e}"))?;
    if &header != b"GGUF" {
        return Ok(false);
    }
    let mut hasher = Sha256::new();
    hasher.update(header);
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("Error reading downloaded model: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex::encode(hasher.finalize()) == expected_sha256)
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776020468695
// @ac foundation:AcceptanceCriterion_1780672136683
pub async fn setup__cancel_local_model_download(
    model_identifier: String,
    download_state: State<'_, LocalModelDownloadState>,
) -> Result<(), String> {
    resolve_local_model(&model_identifier)?;
    if download_state
        .active_model
        .lock()
        .map_err(|e| e.to_string())?
        .as_deref()
        == Some(model_identifier.as_str())
    {
        download_state.cancel_flag.store(true, Ordering::SeqCst);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        inspect_local_model_paths, prepare_partial_download, resolve_model_path_from_paths,
        LocalModelAvailability, MODEL_EXPECTED_SIZE, MODEL_IDENTIFIER,
    };
    use std::path::PathBuf;

    fn test_directory(name: &str) -> PathBuf {
        let unique = format!(
            "foundation-local-model-{}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            name
        );
        std::env::temp_dir().join(unique)
    }

    fn write_sparse_model(path: &std::path::Path, size_bytes: u64) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut file = std::fs::File::create(path).unwrap();
        std::io::Write::write_all(&mut file, b"GGUF").unwrap();
        file.set_len(size_bytes).unwrap();
    }

    #[test]
    fn model_catalog_and_memory_assessment_are_model_specific() {
        let e4b = super::resolve_local_model(super::MODEL_IDENTIFIER).unwrap();
        let large = super::resolve_local_model(super::MODEL_12B_IDENTIFIER).unwrap();
        assert_ne!(e4b.identifier, large.identifier);
        assert_ne!(e4b.expected_sha256, large.expected_sha256);
        assert!(large.expected_size_bytes > e4b.expected_size_bytes);
        assert!(super::resolve_local_model("unknown").is_err());
        assert_eq!(
            super::assess_local_model_memory(
                None,
                large.estimated_memory_bytes(super::REFERENCE_CONTEXT_TOKENS)
            ),
            None
        );
        assert_eq!(
            super::assess_local_model_memory(
                Some(7_000_000_000),
                e4b.estimated_memory_bytes(super::REFERENCE_CONTEXT_TOKENS)
            ),
            Some(true)
        );
        assert_eq!(
            super::assess_local_model_memory(
                Some(7_000_000_000),
                large.estimated_memory_bytes(super::REFERENCE_CONTEXT_TOKENS)
            ),
            Some(false)
        );
    }

    #[test]
    fn retry_recovers_corrupt_partial_and_preserves_valid_downloads() {
        use sha2::{Digest, Sha256};
        let directory = test_directory("partial-recovery");
        std::fs::create_dir_all(&directory).unwrap();
        let partial = directory.join("model.gguf.part");
        let bytes = b"GGUFvalid";
        let hash = hex::encode(Sha256::digest(bytes));

        std::fs::write(&partial, b"GGUF").unwrap();
        assert_eq!(
            prepare_partial_download(&partial, bytes.len() as u64, &hash).unwrap(),
            (4, false)
        );
        assert!(partial.exists());

        std::fs::write(&partial, b"GGUFwrong").unwrap();
        assert_eq!(
            prepare_partial_download(&partial, bytes.len() as u64, &hash).unwrap(),
            (0, false)
        );
        assert!(!partial.exists());

        std::fs::write(&partial, bytes).unwrap();
        assert_eq!(
            prepare_partial_download(&partial, bytes.len() as u64, &hash).unwrap(),
            (bytes.len() as u64, true)
        );
        assert_eq!(std::fs::read(&partial).unwrap(), bytes);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn complete_gguf_file_is_ready() {
        let directory = test_directory("ready");
        let user_path = directory.join("models").join(MODEL_IDENTIFIER);
        let resource_path = directory.join("resources").join(MODEL_IDENTIFIER);
        write_sparse_model(&user_path, MODEL_EXPECTED_SIZE);

        let availability =
            inspect_local_model_paths(Some(&user_path), &resource_path, MODEL_EXPECTED_SIZE);

        assert_eq!(
            availability,
            LocalModelAvailability::Ready {
                path: user_path,
                size_bytes: MODEL_EXPECTED_SIZE,
            }
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn invalid_existing_user_model_does_not_fall_back_to_valid_resource_model() {
        let directory = test_directory("invalid-user-model");
        let user_path = directory.join("models").join(MODEL_IDENTIFIER);
        let resource_path = directory.join("resources").join(MODEL_IDENTIFIER);
        write_sparse_model(&user_path, 16);
        write_sparse_model(&resource_path, MODEL_EXPECTED_SIZE);

        let selected_path = resolve_model_path_from_paths(Some(&user_path), &resource_path);
        let availability =
            inspect_local_model_paths(Some(&user_path), &resource_path, MODEL_EXPECTED_SIZE);

        assert_eq!(selected_path, user_path);
        assert_eq!(
            availability,
            LocalModelAvailability::Incomplete { size_bytes: 16 }
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn missing_user_model_uses_valid_resource_model() {
        let directory = test_directory("missing-user-model");
        let user_path = directory.join("models").join(MODEL_IDENTIFIER);
        let resource_path = directory.join("resources").join(MODEL_IDENTIFIER);
        write_sparse_model(&resource_path, MODEL_EXPECTED_SIZE);

        let selected_path = resolve_model_path_from_paths(Some(&user_path), &resource_path);
        let availability =
            inspect_local_model_paths(Some(&user_path), &resource_path, MODEL_EXPECTED_SIZE);

        assert_eq!(selected_path, resource_path);
        assert!(
            matches!(availability, LocalModelAvailability::Ready { path, .. } if path == selected_path)
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn partial_download_is_not_ready() {
        let directory = test_directory("partial");
        let user_path = directory.join("models").join(MODEL_IDENTIFIER);
        let partial_path = user_path.with_extension("gguf.part");
        let resource_path = directory.join("resources").join(MODEL_IDENTIFIER);
        std::fs::create_dir_all(partial_path.parent().unwrap()).unwrap();
        std::fs::write(&partial_path, b"partial GGUF download").unwrap();

        let availability =
            inspect_local_model_paths(Some(&user_path), &resource_path, MODEL_EXPECTED_SIZE);

        assert_eq!(
            availability,
            LocalModelAvailability::Incomplete {
                size_bytes: b"partial GGUF download".len() as u64,
            }
        );
        assert!(!availability.is_ready());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn truncated_installed_model_is_not_ready() {
        let directory = test_directory("truncated");
        let user_path = directory.join("models").join(MODEL_IDENTIFIER);
        let resource_path = directory.join("resources").join(MODEL_IDENTIFIER);
        write_sparse_model(&user_path, 16);

        let availability =
            inspect_local_model_paths(Some(&user_path), &resource_path, MODEL_EXPECTED_SIZE);

        assert_eq!(
            availability,
            LocalModelAvailability::Incomplete { size_bytes: 16 }
        );
        assert!(!availability.is_ready());
        std::fs::remove_dir_all(directory).unwrap();
    }
}
