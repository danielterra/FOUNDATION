//! One locally packaged helper per active privacy domain. No user-selected executable,
//! external host, persistent text cache, network download, or automatic request replay.
// @story foundation:UserStory_1776021428165
// @ac foundation:AcceptanceCriterion_1798500192048
// @ac foundation:AcceptanceCriterion_1798500192066
use super::super::{
    native_chat::Tool, structured_exchange, GenerateRequest, GenerateResponse, LocalHistory,
    SessionCacheKey,
};
use super::{stream::Stream, DRAFT, QWEN, TABLE};
use futures_util::StreamExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::Emitter;

const RELEASE: &str = "splash-1.9.3-arm64-macos26";
const MODEL: &str = "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ3_XXS";
const MAX_CONTEXT: u32 = 32768;
const UNAVAILABLE: &str = "The private local Splash service is unavailable.";
static CURRENT: Mutex<Option<Server>> = Mutex::new(None);
#[cfg(test)]
pub(super) static FIRST_DELTA: OnceLock<tokio::sync::Notify> = OnceLock::new();
#[cfg(test)]
pub(super) static TEST_BUNDLE: OnceLock<PathBuf> = OnceLock::new();

pub(super) fn hardware() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let Ok(mut sys) = sysinfo::System::new() else {
            return false;
        };
        sys.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
        let version = sysinfo::System::os_version().unwrap_or_default();
        sys.cpus()
            .first()
            .is_some_and(|c| super::supported_mac(c.brand(), &version))
    })
}
// @story foundation:UserStory_1776021428165
// @ac foundation:AcceptanceCriterion_1798500192048
// PM2 starts the debug executable outside an app bundle. Only accept the
// versioned helper staged in this user's private Application Support directory.
#[cfg(debug_assertions)]
fn development_bundle(exe: &Path, data: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    if exe.parent()?.file_name()? != "debug" {
        return None;
    }
    let helpers = data.join("org.w3id.foundation").join("Helpers");
    let bundle = helpers.join(RELEASE);
    for path in [&helpers, &bundle] {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return None;
        }
    }
    Some(bundle)
}

pub(super) fn bundle() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(p) = TEST_BUNDLE.get() {
        return validate_bundle(p.clone());
    }
    let exe = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
    #[cfg(debug_assertions)]
    if let Some(path) = dirs::data_dir().and_then(|dir| development_bundle(&exe, &dir)) {
        return validate_bundle(path);
    }
    let contents = exe
        .parent()
        .filter(|d| d.ends_with("MacOS"))
        .and_then(Path::parent)
        .filter(|d| d.ends_with("Contents"))
        .ok_or(UNAVAILABLE)?;
    validate_bundle(contents.join("Helpers").join(RELEASE))
}

fn validate_bundle(path: PathBuf) -> Result<PathBuf, String> {
    let release = fs::read(path.join("release.json")).map_err(|_| UNAVAILABLE)?;
    let info: Value = serde_json::from_slice(&release).map_err(|_| UNAVAILABLE)?;
    if info["version"] != "1.9.3"
        || info["clean"] != true
        || info["commit"] != "0f6074d4fb75d46f692ba410fe993916ae7b6cec"
        || ![
            "python/bin/python3",
            "engine/splash",
            "engine/splash.metallib",
            "install/launcher.py",
            "LICENSE",
            "THIRD_PARTY_NOTICES",
        ]
        .iter()
        .all(|p| path.join(p).is_file())
    {
        return Err(UNAVAILABLE.into());
    }
    Ok(path)
}

struct PrivateDir(PathBuf);
impl PrivateDir {
    fn new() -> Result<Self, String> {
        let path = Path::new("/tmp").join(format!("foundation-ai-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| UNAVAILABLE)?;
        Ok(Self(path))
    }
}
impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Child,
    _dir: PrivateDir,
    domain: Option<SessionCacheKey>,
    model: PathBuf,
    client: reqwest::Client,
    context: u32,
    interrupted: bool,
}
impl Drop for Server {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        // Only this newly created helper process group. Never signal a reused PID.
        let pid = self.child.id() as i32;
        if pid <= 1 {
            return;
        }
        unsafe {
            libc::kill(-pid, libc::SIGINT);
        }
        for _ in 0..100 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

#[cfg(test)]
pub(super) fn has_session_for_test() -> bool {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub(crate) fn shutdown() {
    let previous = CURRENT.lock().unwrap_or_else(|p| p.into_inner()).take();
    drop(previous);
}
pub(crate) fn forget(conversation: &str) {
    let mut current = CURRENT.lock().unwrap_or_else(|p| p.into_inner());
    if current
        .as_ref()
        .and_then(|s| s.domain.as_ref())
        .is_some_and(|k| k.conversation_iri == conversation)
    {
        drop(current.take());
    }
}

fn checked_weights(model: &Path) -> Result<(), String> {
    if !super::available(model) {
        return Err("The selected local Qwen4 package is incomplete.".into());
    }
    let dir = model.parent().ok_or(UNAVAILABLE)?;
    // Cache verification only for the same files and metadata in this process.
    use std::os::unix::fs::MetadataExt;
    static CHECKED: Mutex<Vec<(u64, u64, i64, i64, u64)>> = Mutex::new(Vec::new());
    let files = [
        (
            dir.join(QWEN),
            "0a55bfdb706aef740d138c4d1c4c0ac19ca4d715eaf5c37523bb0a028edc20e4",
        ),
        (
            dir.join(TABLE),
            "419b93856e79a6f2338160d98d3b6b75042c57786af92c3010405b7b808dc4b4",
        ),
        (
            dir.join(DRAFT).join("config.json"),
            "62812584d0cb5a1824a8141d7996cd546a97df952fe785a8e6e0c07e96a0801f",
        ),
        (
            dir.join(DRAFT).join("model.safetensors"),
            "9b707b7f542bedc150929ccaa303f1d9a86214d9ea8dabdb24f09189373881a1",
        ),
    ];
    let stamp = || {
        files
            .iter()
            .map(|(path, _)| {
                path.metadata()
                    .map(|m| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len()))
                    .map_err(|_| UNAVAILABLE)
            })
            .collect::<Result<Vec<_>, _>>()
    };
    let before = stamp()?;
    if *CHECKED.lock().unwrap_or_else(|e| e.into_inner()) == before {
        return Ok(());
    }
    let mut buffer = vec![0; 1024 * 1024];
    for (path, expected) in &files {
        let mut reader = fs::File::open(path).map_err(|_| UNAVAILABLE)?;
        let mut hash = Sha256::new();
        loop {
            let n = reader.read(&mut buffer).map_err(|_| UNAVAILABLE)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        if hex::encode(hash.finalize()) != *expected {
            return Err("Local Qwen4 artifact checksum mismatch.".into());
        }
    }
    if stamp()? != before {
        return Err("The local model changed during verification.".into());
    }
    *CHECKED.lock().unwrap_or_else(|e| e.into_inner()) = before;
    Ok(())
}

impl Server {
    fn launch(model: PathBuf, domain: Option<SessionCacheKey>) -> Result<Self, String> {
        let runtime = bundle()?;
        let tmp = PrivateDir::new()?;
        let socket = tmp.0.join("local.sock");
        let client = reqwest::Client::builder()
            .unix_socket(socket.clone())
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(3))
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|_| UNAVAILABLE)?;
        let draft = model.parent().ok_or(UNAVAILABLE)?.join(DRAFT);
        // The official launcher prepares a tokenizer and hashes the immutable local package.
        // Reuse only that metadata. Conversation cache lives in RAM for this domain.
        #[cfg(not(test))]
        let data = dirs::cache_dir()
            .ok_or(UNAVAILABLE)?
            .join("org.w3id.foundation")
            .join(RELEASE);
        #[cfg(test)]
        let data = tmp.0.join("metadata");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&data)
            .map_err(|_| UNAVAILABLE)?;
        let child = Command::new(runtime.join("python/bin/python3"))
            .args(["-I", "-B"])
            .arg(runtime.join("install/launcher.py"))
            .args(["serve", "--model", MODEL, "--model-dir"])
            .arg(&model)
            .arg("--draft-model")
            .arg(draft)
            .args(["--offline", "--language-only", "--host"])
            .arg(format!("unix:{}", socket.display()))
            .args([
                "--no-webui",
                "--max-context",
                &MAX_CONTEXT.to_string(),
                "--max-memory",
                "11G",
                "--max-concurrent-requests",
                "1",
                "--max-cache-disk",
                "0",
                "--idle-release",
                "2m",
            ])
            .current_dir(&tmp.0)
            .env_clear()
            .env("HOME", &tmp.0)
            .env("TMPDIR", &tmp.0)
            .env("SPLASH_DATA_DIR", data)
            .env("HF_HOME", tmp.0.join("hf"))
            .env("HF_HUB_OFFLINE", "1")
            .env("HF_HUB_DISABLE_TELEMETRY", "1")
            .env("DO_NOT_TRACK", "1")
            .env("LANG", "en_US.UTF-8")
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        Ok(Self {
            child,
            _dir: tmp,
            domain,
            model,
            client,
            context: MAX_CONTEXT,
            interrupted: false,
        })
    }

    // Deallocating the HTTP response closes the dedicated Unix connection.
    // The server cancels that job. Wait for its release only after interruption,
    // before admitting another turn for this same privacy domain.
    async fn confirm_idle(&self) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let released = async {
            loop {
                let status = status(&self.client).await?;
                if status["transport"]["pending"] == 0 && status["http"]["requests"]["active"] == 0
                {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        };
        tokio::time::timeout_at(deadline, released)
            .await
            .map_err(|_| "Could not confirm local cancellation. No message was sent.")?
    }

    async fn start(&mut self) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(180) {
            if self.child.try_wait().map_err(|_| UNAVAILABLE)?.is_some() {
                return Err(
                    "Splash could not initialize. Check model files and available memory.".into(),
                );
            }
            if self
                .client
                .get("http://localhost/ready")
                .timeout(Duration::from_secs(2))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                let status = status(&self.client).await?;
                self.context = status["capabilities"]["max_context_tokens"]
                    .as_u64()
                    .or_else(|| status["maximum_context_tokens"].as_u64())
                    .filter(|&v| v > 0)
                    .ok_or("Missing Splash context capacity.")?
                    .min(MAX_CONTEXT as u64) as u32;
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(180)).await;
        }
        Err("Splash startup timed out.".into())
    }
}

async fn status(client: &reqwest::Client) -> Result<Value, String> {
    client
        .get("http://localhost/status")
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?
        .error_for_status()
        .map_err(|_| UNAVAILABLE)?
        .json::<Value>()
        .await
        .map_err(|_| UNAVAILABLE.to_owned())
}

#[cfg(test)]
pub(super) async fn counts_for_test() -> (u64, u64, u64) {
    let client = CURRENT.lock().unwrap().as_ref().unwrap().client.clone();
    let v = status(&client).await.unwrap();
    (
        v["instance"]["pid"].as_u64().unwrap(),
        v["requests"]["cancelled"].as_u64().unwrap(),
        v["transport"]["pending"].as_u64().unwrap(),
    )
}

async fn post(
    client: &reqwest::Client,
    url: &'static str,
    body: &Value,
) -> Result<reqwest::Response, String> {
    let response = client
        .post(url)
        .json(body)
        .timeout(Duration::from_secs(240))
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        200 => Ok(response),
        400 | 413 => Err("The local request exceeds the model limits or is unsupported.".into()),
        503 => Err("Splash has insufficient resources for the local request.".into()),
        _ => Err(UNAVAILABLE.into()),
    }
}

async fn body_for(
    client: &reqwest::Client,
    context: u32,
    request: &GenerateRequest,
    tools: &[Tool],
) -> Result<Value, String> {
    let max = request
        .max_tokens
        .unwrap_or(super::super::LOCAL_MAX_OUTPUT_TOKENS)
        .min(super::super::LOCAL_MAX_OUTPUT_TOKENS);
    let mut history = LocalHistory::new(request.system.clone(), "", &request.messages);
    history.readable_results = request
        .tools
        .as_ref()
        .is_some_and(|v| v.iter().any(|d| d.name == "read_property_page"));
    if let Some(projected) = history.project_historical_results() {
        history = projected
    }
    loop {
        let mut system = history.system.clone().unwrap_or_default();
        if let Some(msg) = history.summary.as_ref() {
            system.push_str("\n\n[Conversation summary]\n");
            system.push_str(&super::super::extract_text_content(&msg.content));
        }
        if let Some(board) = request
            .blackboard_context
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            system.push_str("\n\n");
            system.push_str(board);
        }
        // The shared objective policy has already selected the relevant history.
        // Only the actual size with the model's own template is a hard limit.
        let mut start = 0;
        loop {
            let messages = history.turns[start..]
                .iter()
                .flatten()
                .cloned()
                .collect::<Vec<_>>();
            let prepared = structured_exchange::prepare_messages(
                (!system.is_empty()).then_some(system.as_str()),
                &messages,
                None,
            )?;
            let mut body = json!({"model":MODEL,"messages":prepared,"max_tokens":max,
                "temperature":request.temperature.unwrap_or(1.0),"top_p":0.95,
                "reasoning_effort":if request.thinking.is_some(){"low"}else{"none"},
                "preserve_thinking":false});
            if !tools.is_empty() {
                body["tools"] = super::wire_tools(tools);
                if let Some(choice) = &request.tool_choice {
                    body["tool_choice"] = choice.clone();
                }
            }
            let counted = post(
                client,
                "http://localhost/v1/chat/completions/count_tokens",
                &body,
            )
            .await?
            .json::<Value>()
            .await
            .map_err(|_| "Invalid local token count.")?;
            let input = counted["input_tokens"]
                .as_u64()
                .ok_or("Missing local input token count.")?;
            if input.saturating_add(max as u64) <= context as u64 {
                body["stream"] = json!(true);
                body["stream_options"] = json!({"include_usage":true});
                return Ok(body);
            }
            let last = history.turns.len().saturating_sub(1);
            if start >= last {
                break;
            }
            start += (last - start).div_ceil(2);
        }
        // Count the real rendered input again after every useful reduction.
        // Each successful step consumes a distinct persisted read, so the
        // number of attempts is bounded by the number of eligible results.
        if let Some(smaller) = history.project_result() {
            history = smaller;
            continue;
        }
        return Err(
            "The complete current turn and output reservation exceed the local context.".into(),
        );
    }
}

async fn complete(
    client: &reqwest::Client,
    context: u32,
    request: &GenerateRequest,
    app: Option<&tauri::AppHandle>,
    conversation: &str,
) -> Result<GenerateResponse, String> {
    let started = Instant::now();
    let tools =
        super::super::native_runtime::Exchange::new(request, request.thinking.is_some()).tools;
    let body = body_for(client, context, request, &tools).await?;
    let mut response = post(client, "http://localhost/v1/chat/completions", &body)
        .await?
        .bytes_stream();
    let mut stream = Stream::default();
    let mut first = None;
    while let Some(chunk) = response.next().await {
        stream.push(
            &chunk.map_err(|_| "The local stream disconnected.")?,
            |piece| {
                if !piece.trim().is_empty() {
                    first.get_or_insert(started.elapsed());
                    #[cfg(test)]
                    if let Some(signal) = FIRST_DELTA.get() {
                        signal.notify_one();
                    }
                }
                if let Some(app) = app {
                    let _ = app.emit(
                        "chat-ai-delta",
                        json!({"conversationId":conversation,"type":"text","text":piece}),
                    );
                }
            },
        )?;
    }
    let result = stream.finish(&tools)?;
    #[cfg(test)]
    println!(
        "first_public_text_ms={:?} through_stream_ms={}",
        first.map(|v| v.as_millis()),
        started.elapsed().as_millis()
    );
    if let Some(u) = result.usage.as_ref() {
        crate::commands::log_backend("info",&format!("[LOCAL AI] backend=splash input={} cached={} output={} first_text_ms={:?} elapsed_ms={}",
            u.input_tokens,u.cache_read_input_tokens,u.output_tokens,first.map(|v|v.as_millis()),started.elapsed().as_millis()));
    }
    Ok(result)
}

// RESIDENT_MODEL serializes model switches with llama.cpp. Dropping the
// response closes the Unix stream on cancel. Keep the child only inside
// a verified session and never carry transient agent prompts into it.
pub(in crate::ai::local) async fn generate(
    model: PathBuf,
    domain: Option<SessionCacheKey>,
    request: &GenerateRequest,
    app: Option<&tauri::AppHandle>,
    conversation: &str,
) -> Result<GenerateResponse, String> {
    let mut resident = super::super::RESIDENT_MODEL.lock().await;
    super::super::clear_session_kv_cache();
    *resident = None;
    let path = model.clone();
    tokio::task::spawn_blocking(move || checked_weights(&path))
        .await
        .map_err(|_| UNAVAILABLE)??;
    let prior = CURRENT.lock().unwrap_or_else(|p| p.into_inner()).take();
    let reuse = prior.filter(|s| domain.is_some() && s.domain == domain && s.model == model);
    let mut server = match reuse {
        Some(s) => s,
        None => {
            let mut s = Server::launch(model, domain)?;
            s.start().await?;
            s
        }
    };
    if server.child.try_wait().map_err(|_| UNAVAILABLE)?.is_some() {
        return Err(UNAVAILABLE.into());
    }
    if server.domain.is_none() {
        return complete(&server.client, server.context, request, app, conversation).await;
    }
    if server.interrupted {
        server.confirm_idle().await?;
    }
    // Keep the process resident on cancellation, never the HTTP body. The existing
    // global generation lock prevents another stream from taking this session here.
    let context = server.context;
    let client = server.client.clone();
    server.interrupted = true;
    *CURRENT.lock().unwrap_or_else(|p| p.into_inner()) = Some(server);
    let result = complete(&client, context, request, app, conversation).await;
    if result.is_err() {
        shutdown();
    } else if let Some(s) = CURRENT.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        s.interrupted = false;
    }
    result
}

// @ac foundation:AcceptanceCriterion_1798510945453
#[cfg(test)]
mod budget_tests {
    use super::*;
    use crate::ai::{providers::ContentBlock, ChatMessage};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    fn fixture() -> GenerateRequest {
        let mut req = crate::ai::objective_context::parity_fixture();
        req.tools = Some(
            crate::ai::functions::get_tool_definitions()
                .into_iter()
                .filter(|t| t.name == "read_property_page")
                .collect(),
        );
        req.messages = vec![ChatMessage::text("user", "Keep this exact request.")];
        for n in 0..13 {
            let (name, text) = match n {
                0 => ("assert_individual", "receipt-".repeat(3700)),
                1 => ("describe_individual", "a".repeat(23522)),
                2 => ("describe_class", "b".repeat(20752)),
                3 => ("search", "failed-".repeat(3900)),
                4 => ("search", "no-ref-".repeat(3800)),
                _ => ("search", format!("small-{n}")),
            };
            let id = format!("id-{n}");
            req.messages.push(ChatMessage::with_blocks(
                "assistant",
                vec![ContentBlock::ToolUse {
                    id: id.clone(),
                    name: name.into(),
                    input: json!({"n":n}),
                }],
            ));
            let mut result = ChatMessage::with_blocks(
                "user",
                vec![ContentBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content: json!(text),
                    is_error: Some(n == 3),
                }],
            );
            if n != 4 {
                result
                    .tool_result_refs
                    .push((id, format!("anthropic:ToolResultBlock_10_{n}")));
            }
            req.messages.push(result);
        }
        req
    }

    // Exercise the actual Splash request builder over a private test socket.
    // Counts are synthetic and deliberately force two distinct reductions.
    async fn attempt(request: &GenerateRequest, limit: u32) -> (Result<Value, String>, Vec<u64>) {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("count.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let client = reqwest::Client::builder()
            .unix_socket(socket.clone())
            .no_proxy()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap();
        let counts = Arc::new(Mutex::new(Vec::new()));
        let observed = counts.clone();
        let service = std::thread::spawn(move || {
            for incoming in listener.incoming().take(5) {
                let mut stream = incoming.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut path = String::new();
                if reader.read_line(&mut path).unwrap() == 0 || path == "stop\n" {
                    break;
                }
                assert!(path.starts_with("POST /v1/chat/completions/count_tokens "));
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(s) = line.to_lowercase().strip_prefix("content-length:") {
                        len = s.trim().parse::<usize>().unwrap();
                    }
                }
                let mut buf = vec![0; len];
                reader.read_exact(&mut buf).unwrap();
                let wire = String::from_utf8(buf).unwrap();
                let input = 30600
                    + if wire.contains(&"a".repeat(23522)) {
                        8550
                    } else {
                        0
                    }
                    + if wire.contains(&"b".repeat(20752)) {
                        9167
                    } else {
                        0
                    };
                observed.lock().unwrap().push(input);
                let payload = json!({"input_tokens":input}).to_string();
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{}",payload.len(),payload).unwrap();
            }
        });
        let exchange = crate::ai::local::native_runtime::Exchange::new(request, false);
        let response = body_for(&client, limit, request, &exchange.tools).await;
        let mut stop = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        stop.write_all(b"stop\n").unwrap();
        service.join().unwrap();
        let values = counts.lock().unwrap().clone();
        (response, values)
    }

    #[tokio::test]
    async fn live_turn_projects_only_confirmed_reads_and_recounts_until_it_fits() {
        let mut request = fixture();
        let (reply, counts) = attempt(&request, 32768).await;
        assert_eq!(counts, [48317, 39767, 30600]);
        let body = reply.unwrap();
        let wire = body.to_string();
        assert_eq!(body["max_tokens"], 2048);
        assert_eq!(
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .count(),
            13
        );
        for s in [
            "Keep this exact request.",
            "anthropic:ToolResultBlock_10_1",
            "anthropic:ToolResultBlock_10_2",
            "small-12",
        ] {
            assert!(wire.contains(s));
        }
        for text in [
            "receipt-".repeat(3700),
            "failed-".repeat(3900),
            "no-ref-".repeat(3800),
        ] {
            assert!(wire.contains(&text));
        }
        let (reply, counts) = attempt(&request, 32647).await;
        assert!(reply.is_err());
        assert_eq!(counts, [48317, 39767, 30600]);
        let (reply, counts) = attempt(&request, 51000).await;
        assert!(reply.unwrap().to_string().contains(&"a".repeat(23522)));
        assert_eq!(counts, [48317]);
        request.tools = None;
        let (reply, counts) = attempt(&request, 32768).await;
        assert!(reply.is_err());
        assert_eq!(counts, [48317]);
    }
}
