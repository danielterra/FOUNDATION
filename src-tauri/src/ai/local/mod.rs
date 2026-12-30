use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::Emitter;
use tokio::sync::Mutex;

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};

use llama_cpp_2::sampling::LlamaSampler;

use crate::ai::providers::{MessageContent, ToolDefinition, UsageInfo};
use crate::ai::{ChatMessage, GenerateRequest, GenerateResponse, ToolCall};

mod context_window;
mod gemma_thinking;
mod metrics;
mod native_chat;
mod native_runtime;
mod structured_exchange;
mod protocol;
pub(crate) mod splash;
pub(crate) use protocol::LocalChatProtocol;
use protocol::{LoadedChatProtocol, ProtocolCacheIdentity};
mod result_projection;
mod turn_frames;
use crate::commands::local_model::{resolve_local_model, LocalModelDescriptor};

// The guard follows each blocking worker through context destruction, including cancellation.
type ResidentModel = Option<(String, Arc<LlamaModel>)>;
static RESIDENT_MODEL: Mutex<ResidentModel> = Mutex::const_new(None);

lazy_static::lazy_static! {
    static ref LLAMA_BACKEND: std::sync::Mutex<Option<Arc<LlamaBackend>>> =
        std::sync::Mutex::new(None);
}

const LOCAL_CONTEXT_WINDOW: u32 = 65536;
pub(crate) const LOCAL_MAX_OUTPUT_TOKENS: u32 = 2048;
const CACHED_CONTEXT_GROWTH_TOKENS: u32 = 512;
const SESSION_CACHE_IDLE_LIMIT: Duration = Duration::from_secs(120);
const SESSION_CACHE_PRESSURE_INTERVAL: Duration = Duration::from_secs(2);
const LOOKAHEAD_FLUSH_THRESHOLD: usize = 20;
const TOOL_DESC_MAX_LEN: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionCacheKey {
    profile: PathBuf,
    agent_iri: String,
    conversation_iri: String,
    focus: Option<String>,
    policy: Option<String>,
    thinking: bool,
}

impl SessionCacheKey {
    fn same_domain(&self, other: &Self) -> bool {
        self.profile == other.profile && self.agent_iri == other.agent_iri
            && self.conversation_iri == other.conversation_iri && self.policy == other.policy
    }
}

// Keep one active and one most-recently-used inactive context. A domain
// change discards both slots, even if a previous focus later returns.
fn select_context_slots<T>(
    active: &mut Option<T>, parked: &mut Option<T>,
    same_domain: impl Fn(&T) -> bool, matches: impl Fn(&T) -> bool,
) {
    if active.as_ref().is_some_and(|entry| !same_domain(entry)) { *active = None; }
    if parked.as_ref().is_some_and(|entry| !same_domain(entry)) { *parked = None; }
    if active.as_ref().is_some_and(|entry| !matches(entry)) {
        let previous = active.take();
        let matching = parked.take();
        if matching.as_ref().is_some_and(&matches) { *active = matching; }
        *parked = previous;
    } else if active.is_none() && parked.as_ref().is_some_and(matches) {
        *active = parked.take();
    }
}

struct OwnedLlamaContext {
    // Field order drops the native context before releasing its model.
    context: LlamaContext<'static>,
    model: Arc<LlamaModel>,
}

impl OwnedLlamaContext {
    fn new(
        model: Arc<LlamaModel>,
        backend: &LlamaBackend,
        params: LlamaContextParams,
    ) -> Result<Self, String> {
        let context = model
            .new_context(backend, params)
            .map_err(|error| error.to_string())?;
        // SAFETY: The Arc owns the stable model allocation. The private context
        // never escapes its owner and drops before its owning Arc.
        let context =
            unsafe { std::mem::transmute::<LlamaContext<'_>, LlamaContext<'static>>(context) };
        Ok(Self { context, model })
    }
}

/// One context bounded by the current request's memory budget.
struct SessionKvCache {
    owned: OwnedLlamaContext,
    key: SessionCacheKey,
    protocol_identity: ProtocolCacheIdentity,
    tokens: Vec<llama_cpp_2::token::LlamaToken>,
    context_tokens: u32,
    last_used: Instant,
}

impl SessionKvCache {
    fn rewind(&mut self, requested: &[llama_cpp_2::token::LlamaToken]) -> usize {
        let prefix = reusable_prefix(&self.tokens, requested);
        if prefix > 0
            && self.owned.context.kv_cache_seq_pos_min(0) == 0
            && self.owned.context.kv_cache_seq_pos_max(0) >= (prefix - 1) as i32
            && self
                .owned
                .context
                .kv_cache_seq_rm(0, Some(prefix as u32), None)
                .is_ok()
        {
            self.tokens.truncate(prefix);
            return prefix;
        }
        self.owned.context.clear_kv_cache();
        self.tokens.clear();
        0
    }
}

#[derive(Default)]
struct InferenceOptions<'a> {
    cache_key: Option<&'a SessionCacheKey>,
    blackboard_context: Option<&'a str>,
    history: Option<&'a LocalHistory>,
    native: Option<&'a native_runtime::Exchange>,
    metrics_started: Option<Instant>,
    #[cfg(test)]
    deterministic: bool,
}

static SESSION_KV_CACHE: std::sync::Mutex<Option<SessionKvCache>> = std::sync::Mutex::new(None);
// Access only while holding SESSION_KV_CACHE. At most one inactive context.
static PARKED_KV_CACHE: std::sync::Mutex<Option<SessionKvCache>> = std::sync::Mutex::new(None);

static CACHE_MAINTENANCE_RUNNING: AtomicBool = AtomicBool::new(false);
static METRIC_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn evict_context_slots<T>(active: &mut Option<T>, parked: &mut Option<T>, evict: impl Fn(&T) -> bool) {
    if active.as_ref().is_some_and(&evict) { *active = None; }
    if parked.as_ref().is_some_and(evict) { *parked = None; }
}

fn should_evict_idle_context(idle_for: Duration, normal_pressure: bool) -> bool {
    !normal_pressure || idle_for >= SESSION_CACHE_IDLE_LIMIT
}

fn start_cache_maintenance() {
    if CACHE_MAINTENANCE_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let worker = std::thread::Builder::new()
        .name("local-kv-maintenance".into())
        .spawn(|| loop {
            std::thread::sleep(SESSION_CACHE_PRESSURE_INTERVAL);
            let mut cache = match SESSION_KV_CACHE.try_lock() {
                Ok(cache) => cache,
                Err(std::sync::TryLockError::WouldBlock) => continue,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    let mut cache = poisoned.into_inner();
                    *cache = None;
                    CACHE_MAINTENANCE_RUNNING.store(false, Ordering::Release);
                    return;
                }
            };
            let mut parked = PARKED_KV_CACHE.lock().unwrap_or_else(|p| p.into_inner());
            let normal = memory_pressure_is_normal();
            evict_context_slots(&mut *cache, &mut *parked, |entry| {
                should_evict_idle_context(entry.last_used.elapsed(), normal)
            });
            if cache.is_none() && parked.is_none() {
                CACHE_MAINTENANCE_RUNNING.store(false, Ordering::Release);
                return;
            }
        });
    if worker.is_err() {
        CACHE_MAINTENANCE_RUNNING.store(false, Ordering::Release);
    }
}

fn get_or_init_backend() -> Result<Arc<LlamaBackend>, String> {
    let mut guard = LLAMA_BACKEND
        .lock()
        .map_err(|e| format!("Backend lock poisoned: {}", e))?;
    if let Some(b) = guard.as_ref() {
        return Ok(Arc::clone(b));
    }
    let mut backend =
        LlamaBackend::init().map_err(|e| format!("Failed to init llama backend: {}", e))?;
    // Lazy grammar diagnostics can contain sampled token text.
    backend.void_logs();
    let backend = Arc::new(backend);
    *guard = Some(Arc::clone(&backend));
    Ok(backend)
}

// @solution foundation:Solution_1798564647382
// Only committed reads with a unique call, result and persisted reference qualify.
// Receipts, errors, writes and already paged evidence are indivisible.
pub(super) fn project_largest_read(turn: &mut [ChatMessage]) -> Option<()> {
    project_unsent_read(turn, 0)
}

// Verify call and receipt identity against the whole exchange. Never replace
// a read that was already sent in this generation.
pub(super) fn project_unsent_read(turn: &mut [ChatMessage], locked: usize) -> Option<()> {
    let mut positions = Vec::new();
    let mut candidates = Vec::new();
    for (message_index, message) in turn.iter().enumerate().skip(locked) {
        let MessageContent::ContentBlocks(blocks) = &message.content else { continue; };
        for (block_index, block) in blocks.iter().enumerate() {
            let crate::ai::providers::ContentBlock::ToolResult {
                tool_use_id, content, ..
            } = block else { continue; };
            let Some(text) = content.as_str() else { continue; };
            let Some(iri) = verified_read(turn, message_index, tool_use_id) else { continue };
            let reference = result_reference_text(iri);
            if text.len() <= reference.len() || text.starts_with(&reference) { continue; }
            let iri = Some(iri);
            let index = positions.len();
            positions.push((message_index, block_index));
            candidates.push((index, text, iri));
        }
    }
    let (index, iri) = result_projection::largest_readable_result(candidates)?;
    let iri = iri.to_owned();
    let (message_index, block_index) = positions[index];
    if let MessageContent::ContentBlocks(blocks) = &mut turn[message_index].content {
        if let crate::ai::providers::ContentBlock::ToolResult { content, .. } = &mut blocks[block_index] {
            let replacement = compact_result(&iri, content.as_str()?);
            *content = serde_json::Value::String(replacement);
        }
    }
    Some(())
}

fn result_reference_text(iri: &str) -> String {
    let args = serde_json::json!({
        "individual_iri": iri,
        "property_iri": "anthropic:resultContent",
        "paging": {"mode":"legacy","page":1,"page_size":2000,"value_index":0}
    });
    format!(
        "Tool result omitted from this context because it is too large. To read a bounded page, use read_property_page with {}. Do not repeat the original tool call. If has_next_page is true and you need more data, advance paging.page using the same block and page size. Stop at the last page. Report an unavailable page if the read fails.",
        args
    )
}

// @ac foundation:AcceptanceCriterion_1798510945453
// Require one successful, persisted read with a matching earlier call. Never
// let a duplicate ID, an error or a write qualify by the size of its payload.
pub(crate) fn verified_read<'a>(
    turn: &'a [ChatMessage],
    position: usize,
    tool_use_id: &str,
) -> Option<&'a str> {
    use crate::ai::providers::ContentBlock;
    if tool_use_id.is_empty() || turn[position].role != "user" {
        return None;
    }
    let mut calls = 0;
    let mut results = 0;
    for (i, message) in turn.iter().enumerate() {
        let MessageContent::ContentBlocks(blocks) = &message.content else {
            continue;
        };
        for b in blocks {
            match b {
                ContentBlock::ToolUse { id, name, input } if id == tool_use_id => {
                    if i >= position
                        || message.role != "assistant"
                        || !crate::ai::functions::is_read_only_tool(name)
                        || name == "unzip_file"
                        || (name == "read_property_page"
                            && input["property_iri"] == "anthropic:resultContent")
                    {
                        return None;
                    }
                    calls += 1;
                }
                ContentBlock::ToolResult {
                    tool_use_id: id,
                    is_error,
                    ..
                } if id == tool_use_id => {
                    if *is_error != Some(false) {
                        return None;
                    }
                    results += 1;
                }
                _ => {}
            }
        }
    }
    if calls != 1 || results != 1 {
        return None;
    }
    let mut refs = turn[position]
        .tool_result_refs
        .iter()
        .filter(|(id, _)| id == tool_use_id);
    let (_, iri) = refs.next()?;
    if refs.next().is_some()
        || turn
            .iter()
            .flat_map(|m| &m.tool_result_refs)
            .filter(|(_, r)| r == iri)
            .count()
            != 1
    {
        return None;
    }
    Some(iri)
}

fn compact_result(iri: &str, text: &str) -> String {
    let mut reference = result_reference_text(iri);
    // Keep small structured facts without copying unbounded text, bodies or
    // arguments. The original persisted block remains the lossless cursor.
    if let Ok(data) = serde_json::from_str::<serde_json::Value>(text) {
        let mut facts = serde_json::Map::new();
        for key in [
            "total",
            "has_more",
            "next_page",
            "snapshot_tx",
            "has_next_page",
            "page",
        ] {
            if data[key].is_boolean() || data[key].is_u64() {
                facts.insert(key.into(), data[key].clone());
            }
        }
        for key in ["individuals", "classes", "entities"] {
            let Some(items) = data[key].as_array() else {
                continue;
            };
            let ids: Vec<_> = items
                .iter()
                .filter_map(|i| i["iri"].as_str().or_else(|| i["id"].as_str()))
                .filter(|id| {
                    id.len() <= 128
                        && !id.contains(['<', '>'])
                        && id.contains(':')
                        && !id.chars().any(char::is_whitespace)
                })
                .take(4)
                .collect();
            if !ids.is_empty() {
                facts.insert("sample_iris".into(), serde_json::json!(ids));
            }
        }
        if !facts.is_empty() {
            let info = serde_json::Value::Object(facts).to_string();
            if reference.len() + info.len() + 1 < text.len() {
                reference.push('\n');
                reference.push_str(&info);
            }
        }
    }
    reference
}

// Keep tool calls and results in their original turn until the context window
// has been selected. This metadata never changes persisted conversation data.
#[derive(Clone)]
struct LocalHistory {
    system: Option<String>,
    tool_bytes: usize,
    readable_results: bool,
    objective_budget: bool,
    thinking: Option<gemma_thinking::CurrentThoughts>,
    summary: Option<ChatMessage>,
    turns: Vec<Vec<ChatMessage>>,
}

impl LocalHistory {
    fn new(system: Option<String>, tools: &str, messages: &[ChatMessage]) -> Self {
        use crate::ai::providers::ContentBlock;
        let system = if system.is_some() || !tools.is_empty() {
            Some(format!("{}{}", system.unwrap_or_default(), tools))
        } else {
            None
        };
        let mut summary = None;
        let mut turns: Vec<Vec<ChatMessage>> = Vec::new();
        for message in messages {
            if message.is_context_summary {
                summary = Some(message.clone());
                continue;
            }
            // Tool results have the user role but do not start a new turn.
            let user_request = !message.is_context_continuation
                && message.role == "user"
                && match &message.content {
                    MessageContent::Text(_) => true,
                    MessageContent::ContentBlocks(blocks) => !blocks.is_empty()
                        && !blocks.iter().any(|block| matches!(block, ContentBlock::ToolResult { .. })),
                };
            if turns.is_empty() || user_request {
                turns.push(Vec::new());
            }
            turns.last_mut().unwrap().push(message.clone());
        }
        let objective_budget = crate::ai::objective_context::cache_scope(messages).is_some();
        Self { system, tool_bytes: tools.len(), readable_results: false, objective_budget, thinking: None, summary, turns }
    }

    fn fit(&self, fits: impl FnMut(&[(String, String)]) -> bool) -> Vec<(String, String)> {
        self.fit_measured(fits, |_| false, None)
    }

    // @story foundation:UserStory_1798410400966
    // @ac foundation:AcceptanceCriterion_1798410424432
    // @ac foundation:AcceptanceCriterion_1798410424443
    fn fit_measured(
        &self,
        mut fits: impl FnMut(&[(String, String)]) -> bool,
        mut physically_fits: impl FnMut(&[(String, String)]) -> bool,
        sections: Option<&mut metrics::Sections>,
    ) -> Vec<(String, String)> {
        let window = context_window::select_window(
            self.turns.len(),
            self.summary.is_some(),
            |window| fits(&self.render(window)),
        );
        // A small previous turn may preserve continuity when the mandatory
        // current turn already exceeds the soft target. Never override the
        // physical limit, and never force a large optional turn.
        let mut window = window;
        if self.objective_budget && self.turns.len() >= 2
            && window.start == self.turns.len() - 1
            && !fits(&self.render(window))
        {
            let current = self.render(window);
            let mut previous = window;
            previous.start -= 1;
            let candidate = self.render(previous);
            let bytes = |messages: &[(String, String)]| messages.iter().map(|(_, text)| text.len()).sum::<usize>();
            if physically_fits(&current)
                && bytes(&candidate).saturating_sub(bytes(&current)) <= 768
                && physically_fits(&candidate)
            {
                window = previous;
            }
        }
        self.render_measured(window, sections)
    }

    // Project only older turns. The current turn, including its latest tool
    // results, remains intact. References are supplied by the permission-
    // checked history loader. No tool is executed here.
    fn project_historical_results(&self) -> Option<Self> {
        use crate::ai::providers::ContentBlock;
        if !self.readable_results {
            return None;
        }
        let mut changes = Vec::new();
        for (turn_index, turn) in self.turns.iter().enumerate() {
            // A confirmation stays with the pending turn. Large, persisted
            // results before it are historical. Keep the current suffix intact.
            let historical_end = if turn_index + 1 == self.turns.len() {
                let Some(index) = turn.iter().rposition(|m| m.is_context_continuation
                    && crate::ai::objective_context::continuation(m)) else { continue };
                index
            } else {
                turn.len()
            };
            let mut positions = Vec::new();
            let mut candidates = Vec::new();
            for (message_index, message) in turn.iter().take(historical_end).enumerate() {
                let MessageContent::ContentBlocks(blocks) = &message.content else { continue };
                for (block_index, block) in blocks.iter().enumerate() {
                    let ContentBlock::ToolResult { tool_use_id, content, .. } = block else { continue };
                    let Some(text) = content.as_str() else { continue };
                    if text.len() < 4096 { continue; }
                    let iri = verified_read(turn, message_index, tool_use_id);
                    let index = positions.len();
                    positions.push((message_index, block_index));
                    candidates.push((index, text, iri, true));
                }
            }
            for (index, iri) in result_projection::historical_results(candidates) {
                let (message, block) = positions[index];
                changes.push((turn_index, message, block, iri.to_owned()));
            }
        }
        if changes.is_empty() { return None; }
        let mut projected = self.clone();
        for (turn, message, block, iri) in changes {
            if let MessageContent::ContentBlocks(blocks) = &mut projected.turns[turn][message].content {
                if let ContentBlock::ToolResult { content, .. } = &mut blocks[block] {
                    *content = serde_json::Value::String(result_reference_text(&iri));
                }
            }
        }
        Some(projected)
    }

    fn project_result(&self) -> Option<Self> {
        if !self.readable_results {return None;}
        let mut projected = self.clone();
        project_largest_read(projected.turns.last_mut()?)?;
        Some(projected)
    }

    fn render(&self, window: context_window::Window) -> Vec<(String, String)> {
        self.render_measured(window, None)
    }

    fn render_measured(
        &self,
        window: context_window::Window,
        mut sections: Option<&mut metrics::Sections>,
    ) -> Vec<(String, String)> {
        use crate::ai::providers::ContentBlock;
        let mut messages = Vec::new();
        if let Some(system) = &self.system {
            messages.push(("system".to_string(), system.clone()));
            if let Some(s) = sections.as_deref_mut() {
                if system.len() > self.tool_bytes { s.instructions.add(system.len() - self.tool_bytes); }
                if self.tool_bytes > 0 { s.tools.add(self.tool_bytes); }
            }
        }
        let mut append = |msg: &ChatMessage, role: &str, text: String, summary: bool| {
            if text.is_empty() { return; }
            if let Some(s) = sections.as_deref_mut() {
                let tool = matches!(&msg.content, MessageContent::ContentBlocks(blocks)
                    if blocks.iter().any(|b| matches!(b, ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. })));
                if summary { s.summary.add(text.len()); }
                else if tool { s.tool_messages.add(text.len()); }
                else { s.recent.add(text.len()); }
            }
            if let Some((previous_role, previous)) = messages.last_mut() {
                if previous_role == role {
                    if self.thinking.is_none() || role == "user" { previous.push('\n'); }
                    previous.push_str(&text);
                    return;
                }
            }
            messages.push((role.to_owned(), text));
        };
        if window.summary {
            if let Some(summary) = &self.summary {
                if self.thinking.is_some() {
                    for (message, role, text) in gemma_thinking::project_turn(std::slice::from_ref(summary), None) {
                        append(message, role, text, true);
                    }
                } else {
                    append(summary, &summary.role, extract_text_content(&summary.content), true);
                }
            }
        }
        for (index, turn) in self.turns.iter().enumerate().skip(window.start) {
            if let Some(thoughts) = &self.thinking {
                let current = (index + 1 == self.turns.len()).then_some(thoughts);
                for (message, role, text) in gemma_thinking::project_turn(turn, current) {
                    append(message, role, text, false);
                }
            } else {
                for message in turn {
                    if matches!(message.role.as_str(), "user" | "assistant") {
                        append(message, &message.role, extract_text_content(&message.content), false);
                    }
                }
            }
        }
        messages
    }
}

pub struct LocalProvider {
    model_path: String,
    cache_identity: Option<(PathBuf, String)>,
    thoughts: Mutex<gemma_thinking::CurrentThoughts>,
}

impl LocalProvider {
    pub fn new(model_path: String) -> Self {
        Self {
            model_path,
            cache_identity: None,
            thoughts: Mutex::new(gemma_thinking::CurrentThoughts::default()),
        }
    }

    /// Upper bound for task budgeting. The provider still verifies the
    /// rendered input against the loaded model and the actual runtime limit.
    pub(crate) fn context_ceiling(&self) -> u32 {
        if std::path::Path::new(&self.model_path).file_name().and_then(|s| s.to_str()) == Some(splash::QWEN) {
            splash::MAX_CONTEXT
        } else {
            LOCAL_CONTEXT_WINDOW
        }
    }

    pub(crate) fn with_session_cache(mut self, profile: Option<PathBuf>, agent_iri: &str) -> Self {
        self.cache_identity = profile
            .filter(|path| path.is_absolute() && !agent_iri.is_empty())
            .map(|path| (path, agent_iri.to_owned()));
        self
    }

    pub async fn generate_stream(
        &self,
        request: GenerateRequest,
        app: &tauri::AppHandle,
        conversation_id: &str,
    ) -> Result<GenerateResponse, String> {
        self.generate_stream_inner(request, Some(app), conversation_id).await
    }

    /// Collect a local response without publishing deltas to the conversation.
    pub(crate) async fn generate_private(
        &self,
        request: GenerateRequest,
    ) -> Result<GenerateResponse, String> {
        self.generate_stream_inner(request, None, "").await
    }

    async fn generate_stream_inner(
        &self,
        request: GenerateRequest,
        app: Option<&tauri::AppHandle>,
        conversation_id: &str,
    ) -> Result<GenerateResponse, String> {
        let mut clock = (std::env::var_os("FOUNDATION_LOCAL_INFERENCE_METRICS").as_deref()
            == Some(std::ffi::OsStr::new("1"))).then(metrics::BridgeClock::new);
        let metric_id = clock.as_ref().map(|_| METRIC_SEQUENCE.fetch_add(1, Ordering::Relaxed));
        let metrics_started = clock.as_ref().map(|c| c.started());
        let tools = request.tools.as_deref().unwrap_or(&[]);
        let mut history = LocalHistory::new(request.system.clone(), "", &request.messages);
        history.readable_results = tools.iter().any(|tool| tool.name == "read_property_page");
        let identifier = std::path::Path::new(&self.model_path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let supports_thinking = identifier == splash::QWEN || resolve_local_model(identifier)
            .is_ok_and(|model| model.protocol.supports_thinking());
        let thinking = request.thinking.is_some() && supports_thinking;
        let mut thoughts = {
            let mut previous = self.thoughts.lock().await;
            let thoughts = previous.for_turn(conversation_id, history.turns.last());
            *previous = gemma_thinking::CurrentThoughts::default();
            thoughts
        };
        if thinking { history.thinking = Some(thoughts.clone()); }
        let exchange = native_runtime::Exchange::new(&request, thinking);

        // The typed history is rendered only after the model budget is known.
        let messages = Vec::new();

        let model_path = self.model_path.clone();
        let output_tokens = request
            .max_tokens
            .unwrap_or(LOCAL_MAX_OUTPUT_TOKENS)
            .min(LOCAL_MAX_OUTPUT_TOKENS);

        let conv_id = conversation_id.to_string();
        let cache_key = self
            .cache_identity
            .as_ref()
            .filter(|_| !conversation_id.is_empty())
            .map(|(profile, agent_iri)| SessionCacheKey {
                profile: profile.clone(),
                agent_iri: agent_iri.clone(),
                conversation_iri: conv_id.clone(),
                focus: crate::ai::objective_context::cache_scope(&request.messages).map(|(_, f)| f.to_owned()),
                policy: crate::ai::objective_context::cache_scope(&request.messages).map(|(p, _)| p.to_owned()),
                thinking,
            });

        // @story foundation:UserStory_1776021428165
        // @ac foundation:AcceptanceCriterion_1798500192048
        if identifier == splash::QWEN {
            splash::backend(identifier)?;
            #[cfg(all(target_os="macos",target_arch="aarch64"))]
            return splash::generate(model_path.into(),cache_key,&request,app,conversation_id).await;
            #[cfg(not(all(target_os="macos",target_arch="aarch64")))]
            return Err("Unsupported Qwen4 runtime.".into());
        }

        crate::commands::log_backend("info", "[LOCAL AI] Starting inference...");

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let mut resident = RESIDENT_MODEL.lock().await;
        #[cfg(all(target_os="macos",target_arch="aarch64"))]
        splash::shutdown();
        let worker = tokio::task::spawn_blocking(move || {
            run_inference_for_session(
                &mut resident,
                &model_path,
                &messages,
                output_tokens,
                InferenceOptions {
                    cache_key: cache_key.as_ref(),
                    blackboard_context: request.blackboard_context.as_deref(),
                    history: Some(&history),
                    native: Some(&exchange),
                    metrics_started,
                    ..InferenceOptions::default()
                },
                || tx.is_closed(),
                |piece| tx.send(piece).is_ok(),
            )
        });

        let mut response_text = String::new();

        while let Some(text) = rx.recv().await {
            let emitted = app.is_some_and(|app| app.emit(
                "chat-ai-delta",
                serde_json::json!({"conversationId": conv_id, "type": "text", "text": text}),
            ).is_ok());
            if emitted {
                if let Some(clock) = clock.as_mut() { clock.emitted(&text); }
            }
            response_text.push_str(&text);
        }

        let result = worker.await
            .map_err(|e| format!("Local inference worker failed: {e}"))
            .and_then(|result| result);
        if result.is_err() {
            if let Some(id) = metric_id {
                crate::commands::log_backend("info", &format!("[LOCAL AI METRICS] call={id} status=failed"));
            }
        }
        let stats = result.inspect_err(|e| crate::commands::log_backend("error", &format!("[LOCAL AI] {e}")))?;
        if let (Some(id), Some(clock), Some(m)) = (metric_id, clock.as_ref(), stats.metrics.as_ref()) {
            crate::commands::log_backend("info", &format!(
                "[LOCAL AI METRICS] call={id} status=ok {}", m.line(clock.first_text)
            ));
        }
        let native = stats.native.ok_or("The local provider returned no native chat frame.")?;
        let tool_calls = native.calls.into_iter().map(|call| ToolCall {
            id: format!("local_{}", uuid::Uuid::new_v4()),
            name: call.name,
            input: call.arguments,
        }).collect::<Vec<_>>();
        if thinking && !tool_calls.is_empty() {
            if let Some(reasoning) = native.reasoning.clone() {
                thoughts.record(&tool_calls, reasoning);
                *self.thoughts.lock().await = thoughts;
            }
        }
        let thinking_blocks = if thinking {
            native.reasoning.map(|thinking| crate::ai::ThinkingBlock::Thinking {
                thinking, signature: String::new(),
            }).into_iter().collect()
        } else {
            Vec::new()
        };
        crate::commands::log_backend(
            "info",
            &format!(
                "[LOCAL AI] Inference complete: {} prompt tokens ({} cached, {} processed), {} completion tokens, cache_hit={}, context_facts={}, ttft_ms={}, useful_response={}, response_chars={}",
                stats.prompt_tokens,
                stats.cached_prompt_tokens,
                stats.prompt_tokens.saturating_sub(stats.cached_prompt_tokens),
                stats.completion_tokens,
                stats.cached_prompt_tokens > 0,
                stats.context_facts_selected,
                stats.ttft.map(|d| d.as_secs_f64() * 1000.0).unwrap_or_default(),
                !response_text.trim().is_empty() || !tool_calls.is_empty(),
                response_text.chars().count(),
            ),
        );
        let usage = Some(UsageInfo {
            input_tokens: stats.prompt_tokens as u32,
            output_tokens: stats.completion_tokens as u32,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: stats.cached_prompt_tokens as u32,
        });

        crate::commands::log_backend(
            "info",
            &format!(
                "[LOCAL AI] Parsed {} tool call(s): {:?}",
                tool_calls.len(),
                tool_calls
                    .iter()
                    .map(|tc| tc.name.as_str())
                    .collect::<Vec<_>>()
            ),
        );

        let stop_reason = local_stop_reason(&tool_calls);
        Ok(GenerateResponse {
            content: response_text,
            tool_calls,
            thinking_blocks,
            stop_reason: Some(stop_reason.to_string()),
            usage,
            model_used: None,
        })
    }
}

fn local_stop_reason(tool_calls: &[crate::ai::ToolCall]) -> &'static str {
    if tool_calls.is_empty() {
        "end_turn"
    } else {
        "tool_use"
    }
}

// Gemma 4 emits an optional private channel before the public answer/tool calls.
// Filter it before either the streaming processor or the tool parser sees the text.
#[derive(Default)]
pub(crate) struct GemmaChannels {
    hidden: bool,
    pending: String,
    thought: Option<String>,
    completed_thoughts: String,
}

impl GemmaChannels {
    pub(crate) fn feed(&mut self, piece: &str) -> String {
        const OPEN: &str = "<|channel>";
        const CLOSE: &str = "<channel|>";
        self.pending.push_str(piece);
        let mut rest = self.pending.as_str();
        let mut visible = String::new();
        while !rest.is_empty() {
            let index = rest.find('<').unwrap_or(rest.len());
            if !self.hidden {
                visible.push_str(&rest[..index]);
            } else if let Some(thought) = self.thought.as_mut() {
                thought.push_str(&rest[..index]);
            }
            rest = &rest[index..];
            if let Some(after) = rest.strip_prefix(OPEN) {
                self.hidden = true;
                if let Some(thought) = self.thought.as_mut() {
                    thought.clear();
                    thought.push_str(OPEN);
                }
                rest = after;
            } else if let Some(after) = rest.strip_prefix(CLOSE) {
                self.hidden = false;
                if let Some(thought) = self.thought.as_mut() {
                    if thought.starts_with(gemma_thinking::THOUGHT) {
                        self.completed_thoughts.push_str(thought);
                        self.completed_thoughts.push_str(CLOSE);
                    }
                    thought.clear();
                }
                rest = after;
            } else if OPEN.starts_with(rest) || CLOSE.starts_with(rest) {
                break;
            } else {
                if !self.hidden {
                    visible.push('<');
                } else if let Some(thought) = self.thought.as_mut() {
                    thought.push('<');
                }
                rest = &rest[1..];
            }
        }
        self.pending.drain(..self.pending.len() - rest.len());
        visible
    }

    pub(crate) fn finish(&mut self) -> String {
        if self.hidden {
            String::new()
        } else {
            std::mem::take(&mut self.pending)
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming buffer — lookahead for <tool_call> tags
// ---------------------------------------------------------------------------

fn combine_text(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(format!("{}{}", x, y)),
        (Some(x), None) => Some(x),
        (None, y) => y,
    }
}

#[derive(Debug, PartialEq)]
enum StreamState {
    /// First tokens: buffer until we can confirm or deny "<|tool_call>" prefix.
    InitialLookahead,
    /// Normal text: emit each token immediately.
    Text,
    /// Saw `<` — buffering until we know if this is a tool call tag.
    MaybeTool,
    /// Inside a tool call block — suppress all output.
    InToolCall,
}

struct StreamProcessor {
    state: StreamState,
    /// Lookahead buffer: holds tokens when we might be entering a tag.
    /// Reused as accumulator in `InToolCall` state to detect the closing tag.
    lookahead: String,
}

impl StreamProcessor {
    fn new() -> Self {
        Self {
            state: StreamState::InitialLookahead,
            lookahead: String::new(),
        }
    }

    /// Feed one token. Returns `(text_to_emit, should_stop_inference)`.
    fn feed(&mut self, token: &str) -> (Option<String>, bool) {
        match self.state {
            StreamState::InitialLookahead => {
                const NATIVE_MARKER: &str = "<|tool_call>";
                self.lookahead.push_str(token);
                if self.lookahead.starts_with(NATIVE_MARKER) {
                    // Confirmed native Gemma tool call — suppress entire block.
                    self.lookahead.clear();
                    self.state = StreamState::InToolCall;
                    return (None, false);
                }
                if !NATIVE_MARKER.starts_with(self.lookahead.as_str()) {
                    // Can't be a native tool call — flush buffer and continue normally.
                    let flushed = std::mem::take(&mut self.lookahead);
                    if let Some(lt_pos) = flushed.find('<') {
                        let before = if lt_pos > 0 {
                            Some(flushed[..lt_pos].to_string())
                        } else {
                            None
                        };
                        self.lookahead = flushed[lt_pos..].to_string();
                        self.state = StreamState::MaybeTool;
                        let (post, stop) = self.resolve_lookahead();
                        return (combine_text(before, post), stop);
                    } else {
                        self.state = StreamState::Text;
                        return (
                            if flushed.is_empty() {
                                None
                            } else {
                                Some(flushed)
                            },
                            false,
                        );
                    }
                }
                // Still a valid prefix of "<|tool_call>" — keep buffering.
                (None, false)
            }
            StreamState::Text => {
                if let Some(lt_pos) = token.find('<') {
                    // Emit text before `<`, buffer the rest, then immediately try to
                    // resolve — handles the case where `<tool_call>` arrives as one token.
                    let pre = if lt_pos > 0 {
                        Some(token[..lt_pos].to_string())
                    } else {
                        None
                    };
                    self.lookahead.push_str(&token[lt_pos..]);
                    self.state = StreamState::MaybeTool;
                    let (post, stop) = self.resolve_lookahead();
                    (combine_text(pre, post), stop)
                } else {
                    (Some(token.to_string()), false)
                }
            }
            StreamState::MaybeTool => {
                self.lookahead.push_str(token);
                self.resolve_lookahead()
            }
            StreamState::InToolCall => {
                self.lookahead.push_str(token);
                if self.lookahead.contains("<tool_call|>")
                    || self.lookahead.contains("</tool_call>")
                {
                    // Tool call complete — clear buffer and go back to Text so the
                    // model can emit more content or additional tool call tags.
                    self.lookahead.clear();
                    self.state = StreamState::Text;
                    (None, false)
                } else {
                    (None, false)
                }
            }
        }
    }

    /// Checks the current lookahead buffer and either confirms a tool call tag,
    /// flushes as plain text (false alarm), or keeps buffering.
    fn resolve_lookahead(&mut self) -> (Option<String>, bool) {
        // Native Gemma 4 format: <|tool_call>
        if let Some(tag_pos) = self.lookahead.find("<|tool_call>") {
            let before = if tag_pos > 0 {
                Some(self.lookahead[..tag_pos].to_string())
            } else {
                None
            };
            self.lookahead.clear();
            self.state = StreamState::InToolCall;
            return (before, false);
        }
        // Legacy XML format: <tool_call>
        if let Some(tag_pos) = self.lookahead.find("<tool_call>") {
            let before = if tag_pos > 0 {
                Some(self.lookahead[..tag_pos].to_string())
            } else {
                None
            };
            self.lookahead.clear();
            self.state = StreamState::InToolCall;
            return (before, false);
        }
        if self.lookahead.len() > LOOKAHEAD_FLUSH_THRESHOLD {
            // Not a tool call tag — flush as plain text.
            let flushed = std::mem::take(&mut self.lookahead);
            self.state = StreamState::Text;
            (Some(flushed), false)
        } else {
            (None, false)
        }
    }

    /// Returns buffered text that was held in lookahead states but never confirmed as a tag.
    /// Should be called after the receive loop ends to flush any remaining lookahead.
    fn flush_pending_text(&self) -> Option<String> {
        if matches!(
            self.state,
            StreamState::InitialLookahead | StreamState::Text | StreamState::MaybeTool
        ) && !self.lookahead.is_empty()
        {
            Some(self.lookahead.clone())
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Token stats returned from run_inference
// ---------------------------------------------------------------------------

struct InferenceStats {
    prompt_tokens: usize,
    completion_tokens: usize,
    cached_prompt_tokens: usize,
    context_facts_selected: usize,
    ttft: Option<std::time::Duration>,
    metrics: Option<metrics::Metrics>,
    thoughts: String,
    native: Option<native_chat::Output>,
    #[cfg(test)]
    load_elapsed: std::time::Duration,
    #[cfg(test)]
    context_tokens: u32,
}

// ---------------------------------------------------------------------------
// Tool prompt formatting
// ---------------------------------------------------------------------------

/// Generates tool-calling instructions injected into the system prompt of local models.
/// Claude receives tool definitions via the API; local models (Gemma 4 E4B via llama.cpp)
/// require the format to be described in the system prompt.
///
/// Gemma 4 was trained with native <tool_call> token support. The examples below match
/// the format used during training so the model recognises them reliably.
fn format_tools_for_prompt(tools: &[ToolDefinition]) -> String {
    if tools.is_empty() {
        return String::new();
    }

    let mut out = String::from(
        "\n\n---\n## TOOL USE\n\n\
        Call tools using the native Gemma 4 format:\n\
        <|tool_call>call:TOOL_NAME{arg1:<|\"|>string value<|\"|>,arg2:42}<tool_call|>\n\n\
        String values use <|\"|>...<|\"|> delimiters. Numbers and booleans are bare. \
        Arrays use [<|\"|>item<|\"|>,...] syntax.\n\n\
        Rules:\n\
        - Use ONLY tools from the list below — NEVER invent tool names.\n\
        - Never repeat a tool call with identical arguments.\n\
        - Only call a tool when needed for the user's current request.\n\n\
        ## AVAILABLE TOOLS\n\n",
    );

    let mut ordered_tools: Vec<&ToolDefinition> = tools.iter().collect();
    ordered_tools.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.description.cmp(&right.description))
            .then_with(|| {
                left.input_schema
                    .to_string()
                    .cmp(&right.input_schema.to_string())
            })
    });
    for tool in ordered_tools {
        out.push_str(&compact_tool_signature(tool));
        out.push('\n');
    }

    out
}

fn compact_tool_signature(tool: &ToolDefinition) -> String {
    let params = schema_params_signature(&tool.input_schema);
    let desc = tool.description.trim();
    if tool.name == "assert_individual" {
        let example = crate::ai::functions::ASSERT_STATUS_EXAMPLE;
        if let (Some((instructions, _)), Ok(mut input)) =
            (desc.split_once(example), serde_json::from_str::<serde_json::Value>(example))
        {
            // Use the same example as other clients, serialized in Gemma's
            // native tool syntax with the chat-only reason beside operations.
            input["reason"] = serde_json::json!("Criar objetivo pendente");
            return format!("- {}({}) — {}<|tool_call>call:assert_individual{}<tool_call|>",
                tool.name, params, instructions, format_gemma_native_value(&input));
        }
    }
    let desc = desc.char_indices().nth(TOOL_DESC_MAX_LEN).map_or(desc, |(end, _)| &desc[..end]);
    format!("- {}({}) — {}", tool.name, params, desc)
}

fn schema_params_signature(schema: &serde_json::Value) -> String {
    let props = match schema.get("properties").and_then(|p| p.as_object()) {
        Some(p) => p,
        None => return String::new(),
    };
    let mut required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    required.sort_unstable();

    // @ac foundation:AcceptanceCriterion_1798424593827
    // Chat adds reason beside operations. Preserve nested item fields regardless
    // of how many sibling properties the provider's schema has.
    props
        .iter()
        .map(|(name, prop)| {
            let types = prop.get("type");
            let item_object = prop.get("items").filter(|items| {
                items
                    .get("properties")
                    .is_some_and(serde_json::Value::is_object)
            });
            let type_str = if let Some(items) = item_object {
                let nullable = types
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|types| types.iter().any(|kind| kind.as_str() == Some("null")));
                let suffix = if nullable { " | null" } else { "" };
                format!("[{{{}}}]{}", schema_params_signature(items), suffix)
            } else if let Some(items) = prop.pointer("/items/anyOf").and_then(serde_json::Value::as_array) {
                let scalar_types = items.iter()
                    .filter_map(|item| item.get("type").and_then(serde_json::Value::as_str))
                    .collect::<Vec<_>>();
                format!("array<{}>", scalar_types.join(" | "))
            } else if let Some(types) = types.and_then(serde_json::Value::as_array) {
                types
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" | ")
            } else {
                types
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("any")
                    .to_owned()
            };
            let opt = if required.contains(&name.as_str()) {
                ""
            } else {
                "?"
            };
            format!("{}{}: {}", name, opt, type_str)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// Gemma 4 native argument parser
// ---------------------------------------------------------------------------

/// Gemma 4 string delimiter token (rendered with special=true).
use turn_frames::GEMMA_STR_DELIM;

/// Parses Gemma 4 native tool call args: `{key:<|"|>val<|"|>,key2:42}` → JSON Value.
fn parse_gemma_native_args(args_str: &str) -> serde_json::Value {
    let s = args_str.trim();
    if s.starts_with('{') {
        let inner = if s.ends_with('}') {
            &s[1..s.len() - 1]
        } else {
            &s[1..]
        };
        parse_gemma_object(inner)
    } else {
        serde_json::Value::Object(serde_json::Map::new())
    }
}

fn parse_gemma_object(content: &str) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    let mut remaining = content.trim();
    while !remaining.is_empty() {
        let colon = match remaining.find(':') {
            Some(p) => p,
            None => break,
        };
        let key = remaining[..colon].trim().to_string();
        remaining = remaining[colon + 1..].trim_start();
        if key.is_empty() {
            break;
        }
        let (val, rest) = parse_gemma_value(remaining);
        map.insert(key, val);
        remaining = rest.trim_start_matches(',').trim();
    }
    serde_json::Value::Object(map)
}

fn parse_gemma_value(s: &str) -> (serde_json::Value, &str) {
    if s.starts_with(GEMMA_STR_DELIM) {
        let rest = &s[GEMMA_STR_DELIM.len()..];
        if let Some(end) = rest.find(GEMMA_STR_DELIM) {
            (
                serde_json::Value::String(rest[..end].to_string()),
                &rest[end + GEMMA_STR_DELIM.len()..],
            )
        } else {
            (serde_json::Value::String(rest.to_string()), "")
        }
    } else if s.starts_with('[') {
        let mut depth = 0usize;
        let mut end = s.len();
        for (i, c) in s.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let inner = &s[1..end.saturating_sub(1)];
        (parse_gemma_array(inner), &s[end..])
    } else if s.starts_with('{') {
        let mut depth = 0usize;
        let mut end = s.len();
        for (i, c) in s.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let inner = &s[1..end.saturating_sub(1)];
        (parse_gemma_object(inner), &s[end..])
    } else {
        let end = s
            .find(|c: char| c == ',' || c == '}' || c == ']')
            .unwrap_or(s.len());
        let bare = s[..end].trim();
        let val = match bare {
            "true" => serde_json::Value::Bool(true),
            "false" => serde_json::Value::Bool(false),
            "null" => serde_json::Value::Null,
            n => {
                if let Ok(i) = n.parse::<i64>() {
                    serde_json::json!(i)
                } else if let Ok(f) = n.parse::<f64>() {
                    serde_json::json!(f)
                } else {
                    serde_json::Value::String(n.to_string())
                }
            }
        };
        (val, &s[end..])
    }
}

fn parse_gemma_array(content: &str) -> serde_json::Value {
    let mut items = Vec::new();
    let mut remaining = content.trim();
    while !remaining.is_empty() {
        let (val, rest) = parse_gemma_value(remaining);
        items.push(val);
        remaining = rest.trim_start_matches(',').trim();
    }
    serde_json::Value::Array(items)
}

// ---------------------------------------------------------------------------
// Output parsers
// ---------------------------------------------------------------------------

/// Parses ALL tool calls from the model output in order.
/// Primary: native Gemma 4 format `<|tool_call>call:name{args}<tool_call|>`.
/// Secondary: bare "tool_call\n{JSON}\n</tool_call>" (legacy fallback).
/// Tertiary: "<tool_call>{JSON}</tool_call>" (XML fallback).
fn parse_all_tool_calls_from_output(text: &str) -> Vec<ToolCall> {
    let text = strip_eot_markers(text);
    let mut calls: Vec<ToolCall> = Vec::new();

    // Primary: native Gemma 4 format — <|tool_call>call:name{args}<tool_call|>
    {
        const OPEN: &str = "<|tool_call>";
        const CLOSE: &str = "<tool_call|>";
        let mut offset = 0usize;
        while offset < text.len() {
            let Some(open_rel) = text[offset..].find(OPEN) else {
                break;
            };
            let after_open = offset + open_rel + OPEN.len();
            let rest = &text[after_open..];
            let (call_content, new_offset) = if let Some(close_rel) = rest.find(CLOSE) {
                (&rest[..close_rel], after_open + close_rel + CLOSE.len())
            } else {
                (rest, text.len())
            };
            if let Some(name_args) = call_content.strip_prefix("call:") {
                if let Some(brace_pos) = name_args.find('{') {
                    let name = name_args[..brace_pos].trim();
                    if !name.is_empty() {
                        let args_str = &name_args[brace_pos..];
                        let input = parse_gemma_native_args(args_str);
                        let id = format!(
                            "local_{}_{}",
                            chrono::Utc::now().timestamp_millis(),
                            calls.len()
                        );
                        calls.push(ToolCall {
                            id,
                            name: name.to_string(),
                            input,
                        });
                    }
                }
            }
            offset = new_offset;
        }
    }

    // Secondary: "tool_call\n{JSON}[\n</tool_call>]" (legacy format fallback)
    if calls.is_empty() {
        let marker = "tool_call\n";
        let mut offset = 0usize;
        while offset < text.len() {
            let Some(rel) = text[offset..].find(marker) else {
                break;
            };
            let json_start = offset + rel + marker.len();
            if json_start >= text.len() {
                break;
            }
            let json_area = &text[json_start..];
            let json_len = json_area
                .find("\n</tool_call>")
                .or_else(|| json_area.find("</tool_call>"))
                .unwrap_or(json_area.len());
            let json_str = json_area[..json_len].trim();
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_str) {
                if let Some(name) = v.get("name").and_then(|n| n.as_str()) {
                    let input = v.get("input").cloned().unwrap_or(serde_json::json!({}));
                    let id = format!(
                        "local_{}_{}",
                        chrono::Utc::now().timestamp_millis(),
                        calls.len()
                    );
                    calls.push(ToolCall {
                        id,
                        name: name.to_string(),
                        input,
                    });
                }
            }
            offset = (json_start + json_len + 1).min(text.len());
        }
    }

    // Tertiary: "<tool_call>{JSON}</tool_call>" (XML fallback)
    if calls.is_empty() {
        let mut remaining = text;
        while let Some(start) = remaining.find("<tool_call>") {
            let content_start = start + "<tool_call>".len();
            let rest = &remaining[content_start..];
            if let Some(rel_end) = rest.find("</tool_call>") {
                let json_str = rest[..rel_end].trim();
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_str) {
                    if let Some(name) = v.get("name").and_then(|n| n.as_str()) {
                        let input = v.get("input").cloned().unwrap_or(serde_json::json!({}));
                        let id = format!(
                            "local_{}_{}",
                            chrono::Utc::now().timestamp_millis(),
                            calls.len()
                        );
                        calls.push(ToolCall {
                            id,
                            name: name.to_string(),
                            input,
                        });
                    }
                }
                remaining = &remaining[content_start + rel_end + "</tool_call>".len()..];
            } else {
                break;
            }
        }
    }

    if calls.is_empty() {
        if let Some(tc) = parse_json_call_syntax(text) {
            calls.push(tc);
        }
    }

    calls
}

/// Parses `name({"key": "val"})` syntax, walking braces to handle nested JSON.
fn parse_json_call_syntax(text: &str) -> Option<ToolCall> {
    // Find a `(` preceded by a word that looks like a tool name.
    let paren_pos = text.find("({")?;
    let before = text[..paren_pos].trim();
    // Extract the tool name — last word before `(`
    let name = before
        .split_whitespace()
        .last()
        .or_else(|| before.split(':').last())
        .map(|s| s.trim_matches(|c: char| !c.is_alphanumeric() && c != '_'))
        .filter(|s| !s.is_empty())?
        .to_string();

    let json_start = paren_pos + 1; // points at `{`
    let rest = &text[json_start..];

    // Walk braces to find the matching `}`.
    let mut depth = 0usize;
    let mut end = None;
    for (i, c) in rest.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let json_str = &rest[..end?];
    let input: serde_json::Value = serde_json::from_str(json_str).ok()?;
    let id = format!("local_{}", chrono::Utc::now().timestamp_millis());
    Some(ToolCall { id, name, input })
}

fn strip_eot_markers(text: &str) -> &str {
    text.trim_end_matches("<tool_call|>")
        .trim_end_matches("<end_of_turn>")
        .trim_end_matches("<eos>")
        .trim_end_matches('\n')
        .trim()
}

/// Extracts the message from Python-style `speak(message="...")` output.
#[cfg(test)]
fn parse_python_speak_output(text: &str) -> String {
    let text = strip_eot_markers(text);
    if let Some(pos) = text.rfind("speak(") {
        let after = &text[pos + 6..];
        if let Some(msg) = extract_quoted_arg(after, "message") {
            return msg;
        }
    }
    text.to_string()
}

/// Extracts a named string argument from Python-style function call arguments.
#[cfg(test)]
fn extract_quoted_arg(args: &str, key: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{}={}", key, quote);
        if let Some(start) = args.find(&needle) {
            let content = &args[start + needle.len()..];
            let mut result = String::new();
            let mut escaped = false;
            for c in content.chars() {
                if escaped {
                    result.push(c);
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == quote {
                    return Some(result);
                } else {
                    result.push(c);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// llama.cpp core
// ---------------------------------------------------------------------------

#[cfg(test)]
fn detect_chat_template(
    model: &LlamaModel,
) -> Result<llama_cpp_2::model::LlamaChatTemplate, String> {
    LoadedChatProtocol::load(model, LocalChatProtocol::Gemma4V1 { supports_thinking: true })
        .map(|loaded| loaded.template)
}

fn prepare_local_prompt(
    model: &LlamaModel,
    template: &llama_cpp_2::model::LlamaChatTemplate,
    messages: &[(String, String)],
    blackboard_context: Option<&str>,
    history: Option<&LocalHistory>,
    output_tokens: u32,
    profile: LocalModelDescriptor,
    memory_budget: Option<u64>,
    mut sections: Option<&mut metrics::Sections>,
) -> Result<(String, usize), String> {
    // Only projected history gets a soft target. The real budget remains
    // authoritative for the indivisible current turn and for allocation.
    let projected_history = history.and_then(LocalHistory::project_historical_results);
    let history_target = projected_history.as_ref().map(|_| context_window::HISTORY_TARGET_CONTEXT);
    let history = projected_history.as_ref().or(history);
    let objective_budget = history.is_some_and(|h| h.objective_budget);
    let render = |messages: &[(String, String)]| {
        if history.is_some_and(|h| h.thinking.is_some()) {
            Ok(gemma_thinking::render(messages))
        } else {
            render_local_prompt(model, template, messages)
        }
    };
    let physically_fits = |candidate: &[(String, String)]| {
        render(candidate).is_ok_and(|prompt| {
            let tokens = model.vocab().tokenize(prompt.as_bytes(), false, true).len() + 1;
            context_for_request(tokens, output_tokens, model.n_ctx_train(), profile, memory_budget).is_ok()
        })
    };
    let fits = |candidate: &[(String, String)]| {
        render(candidate).is_ok_and(|prompt| {
            let tokens = model.vocab().tokenize(prompt.as_bytes(), false, true).len() + 1;
            if objective_budget && tokens > crate::ai::objective_context::INPUT_TARGET { return false; }
            let context = context_for_request(tokens, output_tokens, model.n_ctx_train(), profile, memory_budget).ok();
            context_window::within_history_target(context, history_target)
        })
    };
    let mut reduced = None;
    let mut fitted;
    let base_prompt = loop {
        let candidate = reduced.as_ref().or(history);
        fitted = candidate.map(|h| h.fit_measured(fits, physically_fits, sections.as_deref_mut()));
        let prompt = render(fitted.as_deref().unwrap_or(messages))?;
        let tokens = model.vocab().tokenize(prompt.as_bytes(), false, true).len() + 1;
        let overflow = output_tokens > 0
            && structural_context(tokens, output_tokens, model.n_ctx_train()).is_none();
        if let Some(next) = result_projection::on_overflow(overflow, || candidate.and_then(LocalHistory::project_result)) {
            reduced = Some(next);
            if let Some(section_counts) = sections.as_deref_mut() {
                *section_counts = metrics::Sections::default();
            }
            continue;
        }
        context_for_request(tokens, output_tokens, model.n_ctx_train(), profile, memory_budget)?;
        break prompt;
    };
    let messages = fitted.as_deref().unwrap_or(messages);

    if let Some(s) = sections.as_deref_mut() {
        s.history_target_ctx_tokens = history_target.unwrap_or(0);
    }

    let Some(context) = blackboard_context
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        return Ok((base_prompt, 0));
    };

    let mut headers = Vec::new();
    let mut facts = Vec::new();
    for line in context
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line.starts_with("- ") {
            facts.push(line.to_string());
        } else {
            headers.push(line.to_string());
        }
    }
    // Keep transient board facts after the stable instructions and prior turns.
    let Some(user_index) = messages.iter().rposition(|(role, _)| role == "user") else {
        return Ok((base_prompt, 0));
    };
    let facts = rank_context_facts(&facts, &messages[user_index].1);
    let prompt = base_prompt;
    let fits = |text: &str| {
        let prompt_tokens = model.vocab().tokenize(text.as_bytes(), false, true).len() + 1;
        context_for_request(
            prompt_tokens,
            output_tokens,
            model.n_ctx_train(),
            profile,
            memory_budget,
        )
    };
    fits(&prompt)?;

    // Search the ranked prefixes against the rendered prompt's actual token count.
    let mut selected = 0;
    let mut best = prompt;
    let mut lower = 1;
    let mut upper = facts.len();
    while lower <= upper {
        let count = lower + (upper - lower) / 2;
        let mut candidate = messages.to_vec();
        append_blackboard_data(&mut candidate[user_index].1, &headers, &facts[..count]);
        let rendered = render(&candidate)?;
        if fits(&rendered).is_ok_and(|context|
            (!objective_budget || model.vocab().tokenize(rendered.as_bytes(), false, true).len() + 1
                <= crate::ai::objective_context::INPUT_TARGET)
            && context_window::within_history_target(Some(context), history_target)
        ) {
            selected = count;
            best = rendered;
            lower = count + 1;
        } else {
            upper = count - 1;
        }
    }
    if let Some(s) = sections {
        for fact in facts.iter().take(selected) { s.facts.add(fact.len()); }
    }
    Ok((best, selected))
}

const BLACKBOARD_DATA_START: &str = "\n\n[Blackboard context: read-only widget data]\n";
const BLACKBOARD_DATA_END: &str = "\n[/Blackboard context]";

fn append_blackboard_data(user_turn: &mut String, headers: &[String], facts: &[String]) {
    let data =
        serde_json::json!({ "source": "blackboard", "description": headers, "widgets": facts });
    // Preserve the exact values as JSON data, but never tokenize a widget label
    // as a Gemma role, channel or tool marker.
    let encoded = data
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e");
    user_turn.push_str(BLACKBOARD_DATA_START);
    user_turn.push_str(&encoded);
    user_turn.push_str(BLACKBOARD_DATA_END);
}

fn render_local_prompt(
    model: &LlamaModel,
    template: &llama_cpp_2::model::LlamaChatTemplate,
    messages: &[(String, String)],
) -> Result<String, String> {
    let chat_messages: Vec<LlamaChatMessage> = messages
        .iter()
        .map(|(role, content)| {
            LlamaChatMessage::new(role.clone(), content.clone())
                .map_err(|e| format!("Failed to create chat message: {e}"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    model
        .apply_chat_template(template, &chat_messages, true)
        .map_err(|e| format!("Failed to apply chat template: {e}"))
}

fn rank_context_facts(facts: &[String], query: &str) -> Vec<String> {
    let terms = lexical_terms(query);
    let mut ranked: Vec<(usize, &String)> = facts
        .iter()
        .map(|fact| {
            let score = lexical_terms(fact).intersection(&terms).count();
            (score, fact)
        })
        .collect();
    ranked.sort_by(|(score_a, fact_a), (score_b, fact_b)| {
        score_b.cmp(score_a).then_with(|| fact_a.cmp(fact_b))
    });
    ranked.into_iter().map(|(_, fact)| fact.clone()).collect()
}

fn lexical_terms(text: &str) -> std::collections::HashSet<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|term| term.chars().count() > 1)
        .map(str::to_lowercase)
        .collect()
}

/// `on_token` returns `false` to stop generation early (e.g. tool call complete).
#[cfg(test)]
fn run_inference<F>(
    resident: &mut ResidentModel,
    model_path: &str,
    messages: &[(String, String)],
    output_tokens: u32,
    on_token: F,
) -> Result<InferenceStats, String>
where
    F: FnMut(String) -> bool,
{
    run_inference_for_session(
        resident,
        model_path,
        messages,
        output_tokens,
        InferenceOptions::default(),
        || false,
        on_token,
    )
}

fn run_inference_for_session<F>(
    resident: &mut ResidentModel,
    model_path: &str,
    messages: &[(String, String)],
    output_tokens: u32,
    options: InferenceOptions<'_>,
    is_cancelled: impl Fn() -> bool,
    mut on_token: F,
) -> Result<InferenceStats, String>
where
    F: FnMut(String) -> bool,
{
    let inference_started = options.metrics_started.unwrap_or_else(Instant::now);
    let mut diagnostic = options.metrics_started.map(|_| metrics::Metrics::default());
    let path = std::path::Path::new(model_path);
    if !path.is_file() {
        return Err(format!("Model file not found: {model_path}"));
    }
    if is_cancelled() {
        return Err("Local generation cancelled".to_string());
    }

    let identifier = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let profile = resolve_local_model(identifier)?;
    #[cfg(test)]
    let load_start = std::time::Instant::now();
    let backend = get_or_init_backend()?;
    let (mut cache, recovered) = match SESSION_KV_CACHE.lock() {
        Ok(guard) => (guard, false),
        Err(poisoned) => (poisoned.into_inner(), true),
    };
    let pressure_normal = options.cache_key.is_some() && !recovered && memory_pressure_is_normal();
    let cache_allowed = options.cache_key.is_some() && !recovered && pressure_normal;
    if let Some(m) = diagnostic.as_mut() {
        let reason = metrics::admission_reason(options.cache_key.is_some(), recovered, pressure_normal);
        if let Some(reason) = reason { m.reasons.push(reason); }
    }
    let active_model = resident.as_ref().filter(|(path, _)| path == model_path);
    {
        let mut parked = PARKED_KV_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        let model_matches = |entry: &SessionKvCache| {
            active_model.is_some_and(|(_, model)| Arc::ptr_eq(model, &entry.owned.model))
        };
        if !cache_allowed {
            *cache = None;
            *parked = None;
        } else {
            if parked.as_ref().is_some_and(|entry| !model_matches(entry)) {
                *parked = None;
            }
            if cache.as_ref().is_some_and(|entry| !model_matches(entry)) {
                *cache = None;
            }
            if cache.as_ref().is_some_and(|entry| options.cache_key != Some(&entry.key)) {
                if let Some(m) = diagnostic.as_mut() {
                    m.reasons.push(metrics::CacheReason::SessionChanged);
                }
            }
            select_context_slots(&mut *cache, &mut *parked,
                |entry| options.cache_key.is_some_and(|key| key.same_domain(&entry.key)),
                |entry| options.cache_key == Some(&entry.key));
        }
        if recovered { SESSION_KV_CACHE.clear_poison(); }
    }
    let model = load_model(resident, model_path, || {
        LlamaModel::load_from_file(&backend, path, &LlamaModelParams::default())
            .map(Arc::new)
            .map_err(|e| format!("Failed to load {identifier}: {e}"))
    })?;
    #[cfg(test)]
    let load_elapsed = load_start.elapsed();
    if is_cancelled() {
        return Err("Local generation cancelled".to_string());
    }
    let vocab = model.vocab();
    let mut native_profile = options.native.map(|_| native_runtime::load_profile(model)).transpose()?;
    let legacy = if native_profile.is_none() {
        Some(LoadedChatProtocol::load(model, profile.protocol)?)
    } else {
        None
    };
    let protocol_identity = if let (Some(native), Some(exchange)) = (&native_profile, options.native) {
        profile.protocol.validate_architecture(&model.meta_val_str("general.architecture")
            .map_err(|_| "The GGUF has no readable chat architecture.")?)?;
        let identity = native.identity.cache_identity(identifier, exchange.thinking, &exchange.tools)?;
        ProtocolCacheIdentity::new(profile.protocol, b"", vocab.bos().0, vocab.eos().0)
            .with_native(identity)
    } else {
        legacy.as_ref().unwrap().cache_identity.clone()
    };
    {
        let mut parked = PARKED_KV_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if parked.as_ref().is_some_and(|entry| entry.protocol_identity != protocol_identity) {
            *parked = None;
        }
        if cache.as_ref().is_some_and(|entry| entry.protocol_identity != protocol_identity) {
            *cache = None;
            if let Some(m) = diagnostic.as_mut() { m.reasons.push(metrics::CacheReason::SessionChanged); }
        }
    }
    let mut make_prompt = |budget| {
        let mut sections = metrics::Sections::default();
        let (prompt, frame, selected) = if let (Some(native), Some(exchange), Some(history)) =
            (native_profile.as_mut(), options.native, options.history)
        {
            let (frame, selected) = native_runtime::prepare(
                model, native, &options, history, exchange, output_tokens, profile, budget,
            )?;
            (frame.prompt.clone(), Some(frame), selected)
        } else {
            let (prompt, selected) = prepare_local_prompt(
                model,
                &legacy.as_ref().ok_or("The request needs a complete native history.")?.template,
                messages,
                options.blackboard_context,
                options.history,
                output_tokens,
                profile,
                budget,
                options.metrics_started.map(|_| &mut sections),
            )?;
            (prompt, None, selected)
        };
        let mut tokens = vocab.tokenize(prompt.as_bytes(), false, true);
        if frame.is_none() { tokens.insert(0, vocab.bos()); }
        let required = context_for_request(
            tokens.len(),
            output_tokens,
            model.n_ctx_train(),
            profile,
            budget,
        )?;
        Ok::<_, String>((prompt, frame, selected, tokens, required, sections))
    };
    let mut budget = working_set_budget(&backend, profile);
    let (prompt, frame, selected_context_facts, tokens, required_ctx, sections) = match make_prompt(budget) {
        Err(_) if cache.is_some() => {
            if let Some(m) = diagnostic.as_mut() { m.reasons.push(metrics::CacheReason::Retry); }
            *cache = None;
            budget = working_set_budget(&backend, profile);
            make_prompt(budget)?
        }
        result => result?,
    };
    let n_input = tokens.len();
    #[cfg(not(test))]
    if options.history.is_some_and(|history| history.objective_budget)
        && n_input > crate::ai::objective_context::INPUT_TARGET
    {
        crate::commands::log_backend("info", &format!(
            "[AI CONTEXT] expanded target={} actual={} reason=required_rendered_context",
            crate::ai::objective_context::INPUT_TARGET, n_input
        ));
    }
    if let Some(m) = diagnostic.as_mut() {
        m.sections = sections;
        m.required = required_ctx;
        m.prompt = n_input;
    }
    let hidden = prompt.trim_end().ends_with("<|channel>thought");
    let mut channels = GemmaChannels {
        hidden,
        thought: options.history.is_some_and(|h| h.thinking.is_some())
            .then(|| if hidden { gemma_thinking::THOUGHT.to_owned() } else { String::new() }),
        ..GemmaChannels::default()
    };
    const PROMPT_CHUNK: usize = 512;
    let make_params = |context_tokens| {
        LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(context_tokens))
            .with_n_batch(PROMPT_CHUNK as u32)
            .with_n_ubatch(128)
    };

    if cache.as_ref().is_some_and(|entry| {
        !cache_context_fits(
            entry.context_tokens,
            required_ctx,
            profile.estimated_memory_bytes(entry.context_tokens),
            budget,
        )
    }) {
        if let (Some(m), Some(entry)) = (diagnostic.as_mut(), cache.as_ref()) {
            m.reasons.push(metrics::capacity_reason(entry.context_tokens, required_ctx));
        }
        *cache = None;
    }
    {
        let mut parked = PARKED_KV_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        let active_capacity = cache.as_ref().map(|e| e.context_tokens).unwrap_or_else(|| {
            cache_context_capacity(required_ctx, model.n_ctx_train().min(LOCAL_CONTEXT_WINDOW), profile, budget)
        });
        let combined = parked.as_ref().map(|e| {
            // Both contexts share the same model weights. Charge compute and
            // KV buffers for each context, but the weights only once.
            profile.estimated_memory_bytes(active_capacity)
                .saturating_add(profile.estimated_memory_bytes(e.context_tokens)
                    .saturating_sub(profile.expected_size_bytes))
        });
        if combined.is_some_and(|bytes| budget.is_some_and(|limit| bytes > limit)) {
            *parked = None;
        }
    }
    if let Some(key) = options
        .cache_key
        .filter(|_| cache_allowed && cache.is_none())
    {
        let allocation = cache_context_capacity(
            required_ctx,
            model.n_ctx_train().min(LOCAL_CONTEXT_WINDOW),
            profile,
            budget,
        );
        match OwnedLlamaContext::new(Arc::clone(model), &backend, make_params(allocation)) {
            Ok(owned) => {
                *cache = Some(SessionKvCache {
                    owned,
                    key: key.clone(),
                    protocol_identity: protocol_identity.clone(),
                    tokens: Vec::new(),
                    context_tokens: allocation,
                    last_used: Instant::now(),
                })
            }
            Err(error) => {
                if let Some(m) = diagnostic.as_mut() { m.reasons.push(metrics::CacheReason::Allocation); }
                #[cfg(not(test))]
                crate::commands::log_backend(
                    "warn",
                    &format!("Local KV cache unavailable; decoding without cache: {error}"),
                );
                #[cfg(test)]
                let _ = error;
            }
        }
    }

    if let Some(entry) = cache.as_mut() {
        entry.last_used = Instant::now();
        start_cache_maintenance();
    }
    let mut uncached;
    let (context, mut cached_tokens, mut cached_prompt_tokens, _n_ctx) = match cache.as_mut() {
        Some(entry) => {
            let prior = diagnostic.as_ref().map(|_| (
                reusable_prefix(&entry.tokens, &tokens) > 0, entry.tokens.is_empty()
            ));
            let prefix = entry.rewind(&tokens);
            if let (Some(m), Some((had_prefix, empty))) = (diagnostic.as_mut(), prior) {
                m.reasons.push(metrics::prefix_reason(prefix, had_prefix, empty));
            }
            (
                &mut entry.owned.context,
                Some(&mut entry.tokens),
                prefix,
                entry.context_tokens,
            )
        }
        None => {
            if let Some(m) = diagnostic.as_mut() { m.reasons.push(metrics::CacheReason::Cold); }
            uncached =
                OwnedLlamaContext::new(Arc::clone(model), &backend, make_params(required_ctx))
                    .map_err(|e| {
                        format!(
                            "Failed to create {identifier} context ({required_ctx} tokens): {e}"
                        )
                    })?;
            (&mut uncached.context, None, 0, required_ctx)
        }
    };
    let mut batch = LlamaBatch::new(PROMPT_CHUNK, 1);
    let mut processed_prompt = 0usize;
    let mut decode_prompt = |ctx: &mut LlamaContext<'_>, start: usize| {
        for chunk_start in (start..n_input).step_by(PROMPT_CHUNK) {
            if is_cancelled() {
                return Err("Local generation cancelled".to_string());
            }
            let chunk_end = (chunk_start + PROMPT_CHUNK).min(n_input);
            batch.clear();
            for (offset, &token) in tokens[chunk_start..chunk_end].iter().enumerate() {
                let position = chunk_start + offset;
                batch
                    .add(token, position as i32, &[0], position == n_input - 1)
                    .map_err(|error| format!("Failed to add prompt token: {error}"))?;
            }
            ctx.decode(&mut batch).map_err(|error| {
                format!("Failed to decode prompt chunk {chunk_start}..{chunk_end}: {error}")
            })?;
            processed_prompt += chunk_end - chunk_start;
        }
        Ok(())
    };
    if let Err(error) = decode_prompt(context, cached_prompt_tokens) {
        context.clear_kv_cache();
        if let Some(ledger) = cached_tokens.as_deref_mut() {
            ledger.clear();
        }
        if cached_prompt_tokens == 0 || is_cancelled() {
            return Err(error);
        }
        cached_prompt_tokens = 0;
        if let Some(m) = diagnostic.as_mut() { m.reasons.push(metrics::CacheReason::Retry); }
        if let Err(error) = decode_prompt(context, 0) {
            context.clear_kv_cache();
            return Err(error);
        }
    }
    if let Some(ledger) = cached_tokens.as_deref_mut() {
        ledger.clear();
        ledger.extend_from_slice(&tokens);
    }

    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(42);
    let temperature = 1.0;
    #[cfg(test)]
    let (seed, temperature) = if options.deterministic {
        (1_798_315_302, 0.0)
    } else {
        (seed, temperature)
    };
    let mut samplers = Vec::new();
    if let Some(frame) = &frame {
        samplers.extend(native_runtime::grammar(model, frame)?);
    }
    samplers.extend([
        LlamaSampler::penalties(model.n_vocab(), 64, 1.1, 0.0, 0.0),
        LlamaSampler::temp(temperature),
        LlamaSampler::top_p(0.95, 1),
        LlamaSampler::dist(seed),
    ]);
    let mut sampler = LlamaSampler::chain_simple(samplers);
    let mut stream = native_profile.as_ref().zip(frame.as_ref())
        .map(|(profile, frame)| native_runtime::Stream::new(profile, frame));
    let mut complete = false;
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let mut turn_frames = identifier.to_ascii_lowercase().contains("gemma")
        .then(turn_frames::TurnFrames::default);
    let n_input_i32 = n_input as i32;
    let mut n_cur = n_input_i32;
    let mut ttft = None;

    while n_cur - n_input_i32 < output_tokens as i32 {
        if is_cancelled() { return Err("Local generation cancelled".into()); }
        let token = sampler.sample(context, batch.n_tokens() - 1);
        ttft.get_or_insert_with(|| inference_started.elapsed());
        if stream.is_none() { sampler.accept(token); }

        if vocab.is_eog(token) {
            complete = true;
            break;
        }

        let piece_bytes = vocab.token_to_piece(token, true, None);
        let mut piece = String::with_capacity(piece_bytes.len().saturating_mul(3));
        let (_, bytes_read, _) = decoder.decode_to_string(&piece_bytes, &mut piece, false);
        debug_assert_eq!(bytes_read, piece_bytes.len());
        if let Some(stream) = stream.as_mut() {
            let (delta, stop) = stream.push(&piece);
            if delta.is_some_and(|text| !on_token(text)) {
                return Err("Local generation cancelled".into());
            }
            if stop {
                complete = true;
                n_cur += 1;
                break;
            }
        } else {
            let piece = channels.feed(&piece);
            let piece = match turn_frames.as_mut() {
                Some(frames) => frames.feed(&piece),
                None => piece,
            };
            if !on_token(piece) {
                n_cur += 1;
                break;
            }
        }

        batch.clear();
        batch
            .add(token, n_cur, &[0], true)
            .map_err(|e| format!("Failed to add generated token: {}", e))?;
        if let Err(error) = context.decode(&mut batch) {
            if let Some(cache_tokens) = cached_tokens.as_mut() {
                (**cache_tokens).clear();
                context.clear_kv_cache();
            }
            return Err(format!("Failed to decode generated token: {error}"));
        }
        if let Some(cache_tokens) = cached_tokens.as_mut() {
            (**cache_tokens).push(token);
        }
        n_cur += 1;

        if n_cur - n_input_i32 >= output_tokens as i32 {
            break;
        }
    }

    let native = if let (Some(stream), Some(exchange)) = (stream.as_mut(), options.native) {
        let (output, delta) = stream.finish(complete, exchange)?;
        if delta.is_some_and(|text| !on_token(text)) {
            return Err("Local generation cancelled".into());
        }
        Some(output)
    } else {
        let pending = channels.finish();
        let pending = match turn_frames.as_mut() {
            Some(frames) => {
                let mut text = frames.feed(&pending);
                text.push_str(&frames.finish());
                text
            }
            None => pending,
        };
        if !pending.is_empty() { on_token(pending); }
        None
    };
    if let Some(entry) = cache.as_mut() {
        entry.last_used = Instant::now();
    }
    if let Some(m) = diagnostic.as_mut() {
        m.allocated = _n_ctx;
        m.cached = cached_prompt_tokens;
        m.processed = processed_prompt;
        m.ttft = ttft;
    }
    Ok(InferenceStats {
        prompt_tokens: n_input,
        completion_tokens: (n_cur - n_input_i32) as usize,
        cached_prompt_tokens,
        context_facts_selected: selected_context_facts,
        ttft,
        metrics: diagnostic,
        thoughts: channels.completed_thoughts,
        native,
        #[cfg(test)]
        load_elapsed,
        #[cfg(test)]
        context_tokens: _n_ctx,
    })
}

fn common_token_prefix<T: PartialEq>(left: &[T], right: &[T]) -> usize {
    left.iter().zip(right).take_while(|(a, b)| a == b).count()
}

fn reusable_prefix<T: PartialEq>(cached: &[T], requested: &[T]) -> usize {
    // Recompute the last input token to obtain logits for the next sample.
    common_token_prefix(cached, requested).min(requested.len().saturating_sub(1))
}

fn cache_context_capacity(
    required: u32,
    limit: u32,
    profile: LocalModelDescriptor,
    budget: Option<u64>,
) -> u32 {
    let expanded = required.saturating_add(CACHED_CONTEXT_GROWTH_TOKENS);
    if expanded <= limit
        && budget.is_none_or(|budget| profile.estimated_memory_bytes(expanded) <= budget)
    {
        expanded
    } else {
        required
    }
}

fn cache_context_fits(
    allocated_tokens: u32,
    required_tokens: u32,
    estimated_bytes: u64,
    memory_budget: Option<u64>,
) -> bool {
    allocated_tokens >= required_tokens
        && memory_budget.is_none_or(|budget| estimated_bytes <= budget)
}

// @ac foundation:AcceptanceCriterion_1798497907947
pub(crate) fn forget_conversation(conversation: &str) {
    #[cfg(all(target_os="macos",target_arch="aarch64"))]
    splash::forget(conversation);
    let mut active = SESSION_KV_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut parked = PARKED_KV_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for slot in [&mut *active, &mut *parked] {
        if slot.as_ref().is_some_and(|entry| entry.key.conversation_iri == conversation) {
            *slot = None;
        }
    }
}

#[cfg(any(test,all(target_arch="aarch64",target_os="macos")))]
fn clear_session_kv_cache() {
    match SESSION_KV_CACHE.lock() {
        Ok(mut cache) => *cache = None,
        Err(poisoned) => *poisoned.into_inner() = None,
    }
    *PARKED_KV_CACHE.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

fn load_model<'a, M>(
    resident: &'a mut Option<(String, M)>,
    model_path: &str,
    load: impl FnOnce() -> Result<M, String>,
) -> Result<&'a M, String> {
    if resident.as_ref().is_none_or(|(path, _)| path != model_path) {
        if let Some((_path, weights)) = resident.take() {
            drop(weights);
            #[cfg(not(test))]
            crate::commands::log_backend("info", &format!("[LOCAL AI] Model unloaded: {_path}"));
        }
        let weights = load()?;
        *resident = Some((model_path.to_owned(), weights));
        #[cfg(not(test))]
        crate::commands::log_backend("info", &format!("[LOCAL AI] Model loaded: {model_path}"));
    }
    Ok(&resident.as_ref().expect("model loaded above").1)
}

// Structural limits are independent of available memory and rendering errors.
fn structural_context(prompt_tokens: usize, output_tokens: u32, training_limit: u32) -> Option<u32> {
    let limit = training_limit.min(LOCAL_CONTEXT_WINDOW);
    u32::try_from(prompt_tokens).ok()
        .and_then(|n| n.checked_add(output_tokens))
        .and_then(|n| n.checked_next_multiple_of(256))
        .filter(|n| *n <= limit)
}

fn context_for_request(
    prompt_tokens: usize,
    output_tokens: u32,
    training_limit: u32,
    profile: LocalModelDescriptor,
    budget: Option<u64>,
) -> Result<u32, String> {
    if output_tokens == 0 {
        return Err("Local generation needs a positive output token budget".into());
    }
    // llama.cpp pads context allocations to 256 cells per sequence.
    let limit = training_limit.min(LOCAL_CONTEXT_WINDOW);
    let context = structural_context(prompt_tokens, output_tokens, training_limit)
        .ok_or_else(|| format!("Local context limit is {limit} tokens; prompt has {prompt_tokens} and output reserves {output_tokens}"))?;
    let estimate = profile.estimated_memory_bytes(context);
    if let Some(bytes) = budget {
        if estimate > bytes {
            return Err(format!("Insufficient memory for {} at {context} context tokens ({prompt_tokens} prompt + {output_tokens} output): estimated {estimate} bytes, budget {bytes} bytes", profile.identifier));
        }
    }
    Ok(context)
}

#[cfg(target_os = "macos")]
fn memory_pressure_is_normal() -> bool {
    let mut level = 0_u32;
    let mut len = std::mem::size_of_val(&level);
    // SAFETY: The kernel receives a writable buffer of exactly the supplied
    // size. The final arguments make this a read-only query.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut level as *mut u32).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    status == 0 && len == std::mem::size_of_val(&level) && level == 1
}

#[cfg(not(target_os = "macos"))]
fn memory_pressure_is_normal() -> bool {
    true
}

fn working_set_budget(_backend: &LlamaBackend, _profile: LocalModelDescriptor) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // The initialized backend owns the Metal device. ggml reports its recommended
        // working set and remaining capacity after allocating this model's weights.
        let (mut free, mut total) = (0, 0);
        unsafe {
            let device = llama_cpp_sys_2::ggml_backend_dev_by_type(
                llama_cpp_sys_2::GGML_BACKEND_DEVICE_TYPE_GPU,
            );
            if !device.is_null() {
                llama_cpp_sys_2::ggml_backend_dev_memory(device, &mut free, &mut total);
            }
        }
        if total > 0 {
            return Some(
                (total as u64).min((free as u64).saturating_add(_profile.expected_size_bytes)),
            );
        }
    }
    crate::commands::local_model::physical_memory_bytes()
}

/// Converts a serde_json Value to Gemma 4 native arg format:
/// strings → `<|"|>value<|"|>`, arrays → `[item,...]`, objects → `{k:v,...}`.
fn format_gemma_native_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => format!("{}{}{}", GEMMA_STR_DELIM, s, GEMMA_STR_DELIM),
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr.iter().map(format_gemma_native_value).collect();
            format!("[{}]", items.join(","))
        }
        serde_json::Value::Object(map) => {
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}:{}", k, format_gemma_native_value(v)))
                .collect();
            format!("{{{}}}", pairs.join(","))
        }
        other => other.to_string(),
    }
}

pub(crate) fn extract_text_content(content: &MessageContent) -> String {
    use crate::ai::providers::ContentBlock;
    match content {
        MessageContent::Text(t) => t.clone(),
        MessageContent::ContentBlocks(blocks) => blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.clone()),
                ContentBlock::ToolUse { name, input, .. } => {
                    if name == "speak" {
                        // Prior speaks are the model's own words — render as plain text.
                        input
                            .get("message")
                            .and_then(|m| m.as_str())
                            .map(|s| s.to_string())
                    } else {
                        // Render previous tool calls in the native Gemma 4 format so the model
                        // recognises them as past tool calls and uses the same format for new ones.
                        // Using [called name(args)] caused the model to hallucinate the entire
                        // conversation loop rather than emitting a new <|tool_call> block.
                        Some(format!(
                            "<|tool_call>call:{}{}<tool_call|>",
                            name,
                            format_gemma_native_value(input)
                        ))
                    }
                }
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => {
                    let text = match content {
                        serde_json::Value::String(s) => s.clone(),
                        serde_json::Value::Array(arr) => arr
                            .iter()
                            .filter_map(|v| v.get("text").and_then(|t| t.as_str()))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        other => other.to_string(),
                    };
                    if text.is_empty() {
                        None
                    } else if is_error.unwrap_or(false) {
                        // Include error results so the model knows about failures and can recover.
                        Some(format!("[error: {}]", text))
                    } else {
                        Some(text)
                    }
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod context_history_tests {
    use super::*;
    use crate::ai::providers::ContentBlock;

    #[test]
    fn window_keeps_summary_current_request_and_tool_pair() {
        let mut summary = ChatMessage::text("user", "summary");
        summary.is_context_summary = true;
        let messages = vec![
            summary,
            ChatMessage::text("user", "old".repeat(70_000)),
            ChatMessage::text("assistant", "old answer"),
            ChatMessage::text("user", "current request"),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "search".into(), input: serde_json::json!({}),
            }]),
            ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(), content: serde_json::json!("result"), is_error: None,
            }, ContentBlock::Text { text: "auxiliary".into() }]),
            {
                let mut nudge = ChatMessage::text("user", "reply now");
                nudge.is_context_continuation = true;
                nudge
            },
        ];
        let history = LocalHistory::new(Some("rules".into()), "tools", &messages);
        assert_eq!(history.turns.len(), 2);
        let selected = history.fit(|candidate| {
            candidate.iter().map(|(_, text)| text.len()).sum::<usize>() + 2048 <= 65_536
        });
        let rendered = selected.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join("\n");
        for expected in ["rules", "summary", "current request", "search", "result", "reply now"] {
            assert!(rendered.contains(expected), "{expected}");
        }
        assert!(!rendered.contains("old answer"));
        assert_eq!(messages.len(), 7);
    }

    #[test]
    fn oversized_current_result_is_not_rewritten() {
        let messages = vec![
            ChatMessage::text("user", "current request"),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "search".into(), input: serde_json::json!({}),
            }]),
            ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(), content: serde_json::json!("x".repeat(190_000)), is_error: None,
            }]),
        ];
        let history = LocalHistory::new(None, "", &messages);
        let selected = history.fit(
            |candidate| candidate.iter().map(|(_, t)| t.len()).sum::<usize>() < 65_536,
        );
        assert!(selected.iter().map(|(_, t)| t.len()).sum::<usize>() > 65_536);
        assert_eq!(history.turns[0].len(), 3);
    }
    fn result_message(text: &str, refs: Vec<(String, String)>) -> ChatMessage {
        let mut message = ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
            tool_use_id: "call-1".into(),
            content: serde_json::json!(text),
            is_error: Some(false),
        }]);
        message.tool_result_refs = refs;
        message
    }

    // @ac foundation:AcceptanceCriterion_1798510945453
    #[test]
    fn progressive_reduction_preserves_evidence_and_rejects_ambiguous_or_failed_pairs() {
        let data=serde_json::json!({"entities":[{"id":"test:item"}],"total":64,"has_more":true,"notes":"z".repeat(8000)}).to_string();
        let iri = "anthropic:ToolResultBlock_100_0";
        let make = |name: &str, flag: Option<bool>, duplicates: bool| {
            let tool = ChatMessage::with_blocks(
                "assistant",
                vec![ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: name.into(),
                    input: serde_json::json!({}),
                }],
            );
            let mut result = ChatMessage::with_blocks(
                "user",
                vec![ContentBlock::ToolResult {
                    tool_use_id: "call-1".into(),
                    content: serde_json::json!(data),
                    is_error: flag,
                }],
            );
            result.tool_result_refs = vec![("call-1".into(), iri.into())];
            let mut messages = vec![ChatMessage::text("user", "ask"), tool, result.clone()];
            if duplicates {
                messages.push(result);
            }
            let mut h = LocalHistory::new(None, "", &messages);
            h.readable_results = true;
            h
        };
        let h = make("search", Some(false), false);
        let compact = h.project_result().unwrap();
        assert!(compact.project_result().is_none());
        assert!(h
            .fit(|_| true)
            .iter()
            .any(|(_, s)| s.contains(&"z".repeat(8000))));
        let rendered = compact
            .fit(|_| true)
            .into_iter()
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains(iri)
                && rendered.contains("test:item")
                && rendered.contains("64")
                && rendered.contains("has_more")
        );
        for (name, flag, duplicate) in [
            ("search", Some(true), false),
            ("search", None, false),
            ("search", Some(false), true),
            ("delegate_task", Some(false), false),
            ("assert_individual", Some(false), false),
        ] {
            let mut history = make(name, flag, duplicate);
            assert!(history.project_result().is_none());
            history.turns.push(vec![ChatMessage::text("user", "next")]);
            assert!(history.project_historical_results().is_none());
        }
    }

    fn fit_by_size(history: &LocalHistory) -> Vec<(String, String)> {
        let fits = |messages: &[(String, String)]|
            messages.iter().map(|(_, text)| text.len()).sum::<usize>() < 65_536;
        let selected = history.fit(fits);
        if !fits(&selected) {
            if let Some(projected) = history.project_result() { return projected.fit(fits); }
        }
        selected
    }

    #[test]
    fn large_result_uses_readable_block_reference_only_in_local_projection() {
        let original = "x".repeat(190_000);
        let mut result = result_message(&original, vec![("call-1".into(), "anthropic:ToolResultBlock_1_0".into())]);
        // The remote Claude provider serializes the content blocks, not ChatMessage.
        let wire_content = |message: &ChatMessage| {
            let MessageContent::ContentBlocks(blocks) = &message.content else {
                panic!("expected tool result blocks");
            };
            serde_json::to_value(blocks).unwrap()
        };
        let wire_with_refs = wire_content(&result);
        let refs = std::mem::take(&mut result.tool_result_refs);
        assert_eq!(wire_with_refs, wire_content(&result));
        result.tool_result_refs = refs;
        let messages = vec![
            ChatMessage::text("user", "current request"),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "search".into(), input: serde_json::json!({}),
            }]),
            result,
        ];
        let mut history = LocalHistory::new(Some("rules".into()), "", &messages);
        assert!(history.project_result().is_none());
        history.readable_results = true;
        for _ in 0..2 {
            let rendered = fit_by_size(&history).iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
            assert!(rendered.contains("current request"));
            assert!(rendered.contains("search"));
            assert!(rendered.contains("read_property_page"));
            assert!(rendered.contains("anthropic:ToolResultBlock_1_0"));
            assert!(!rendered.contains(&original));
        }
        assert_eq!(wire_with_refs, wire_content(&messages[2]));
        let MessageContent::ContentBlocks(blocks) = &messages[2].content else { panic!() };
        assert!(matches!(&blocks[0], ContentBlock::ToolResult {
            tool_use_id, content, is_error: Some(false)
        } if tool_use_id == "call-1" && content.as_str() == Some(original.as_str())));
    }

    #[test]
    fn missing_or_ambiguous_reference_and_large_input_keep_explicit_budget_failure() {
        for refs in [
            vec![],
            vec![("call-1".into(), "synthetic:1".into())],
            vec![("call-1".into(), "block:1".into()), ("call-1".into(), "block:2".into())],
        ] {
            let messages = vec![ChatMessage::text("user", "request"), result_message(&"x".repeat(190_000), refs)];
            let mut history = LocalHistory::new(None, "", &messages);
            history.readable_results = true;
            let selected = fit_by_size(&history);
            assert!(selected.iter().map(|(_, text)| text.len()).sum::<usize>() > 65_536);
        }
        let messages = vec![
            ChatMessage::text("user", &"x".repeat(190_000)),
            result_message("small", vec![("call-1".into(), "block:1".into())]),
        ];
        let history = LocalHistory::new(None, "", &messages);
        assert!(fit_by_size(&history).iter().map(|(_, text)| text.len()).sum::<usize>() > 65_536);
    }

    #[test]
    fn non_structural_failure_never_projects() {
        let messages = vec![
            ChatMessage::text("user", "request"),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "search".into(), input: serde_json::json!({}),
            }]),
            result_message(&"x".repeat(190_000), vec![("call-1".into(), "anthropic:ToolResultBlock_1_0".into())]),
        ];
        let history = LocalHistory::new(None, "", &messages);
        let selected = history.fit(|_| false);
        assert!(selected.iter().any(|(_, text)| text.contains(&"x".repeat(190_000))));
        assert!(structural_context(65_280, 256, 65_536).is_some());
        assert!(structural_context(65_281, 256, 65_536).is_none());
    }

    #[test]
    fn small_result_remains_visible() {
        let messages = vec![
            ChatMessage::text("user", "request"),
            result_message("small result", vec![("call-1".into(), "block:1".into())]),
        ];
        let selected = fit_by_size(&LocalHistory::new(None, "", &messages));
        let text = selected.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("small result"));
        assert!(!text.contains("read_property_page"));
    }


    #[test]
    fn historical_tool_results_project_only_authorized_old_pairs() {
        let make_call = |id: &str, class: &str| ChatMessage::with_blocks("assistant", vec![
            ContentBlock::ToolUse {
                id: id.into(), name: "search".into(),
                input: serde_json::json!({"class": class, "reason": "Find relevant records"}),
            }
        ]);
        let make_result = |id: &str, size: usize, reference: Option<&str>| {
            let mut message = ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                tool_use_id: id.into(), content: serde_json::json!("x".repeat(size)), is_error: Some(id == "current"),
            }]);
            if let Some(reference) = reference {
                message.tool_result_refs.push((id.into(), reference.into()));
            }
            message
        };
        let messages = vec![
            ChatMessage::text("user", "old task request"),
            make_call("task", "Task"),
            make_result("task", 12_300, Some("anthropic:ToolResultBlock_1_0")),
            make_call("project", "Project"),
            make_result("project", 14_700, Some("anthropic:ToolResultBlock_2_0")),
            ChatMessage::text("assistant", &"history ".repeat(3100)),
            ChatMessage::text("user", "current request"),
            make_call("current", "Task"),
            make_result("current", 12_300, Some("anthropic:ToolResultBlock_3_0")),
        ];
        let mut history = LocalHistory::new(Some("rules".into()), "tools", &messages);
        assert!(history.project_historical_results().is_none());
        history.readable_results = true;
        let projected = history.project_historical_results().unwrap();
        let render = |h: &LocalHistory| h.render(context_window::Window { start: 0, summary: false })
            .into_iter().map(|(_, text)| text).collect::<Vec<_>>().join("\n");
        let original = render(&history);
        let reduced = render(&projected);
        assert!(original.len() > reduced.len() + 26_000);
        for expected in ["rules", "current request", "Find relevant records", "read_property_page",
            "anthropic:ToolResultBlock_1_0", "anthropic:ToolResultBlock_2_0", "[error:"] {
            assert!(reduced.contains(expected), "{expected}");
        }
        assert!(!reduced.contains("anthropic:ToolResultBlock_3_0"));
        assert!(reduced.contains(&"x".repeat(12_300)));
        assert_eq!(render(&history), original);
        // A reload with the same persisted references produces the same prefix.
        let mut reloaded = LocalHistory::new(Some("rules".into()), "tools", &messages);
        reloaded.readable_results = true;
        assert_eq!(render(&reloaded.project_historical_results().unwrap()), reduced);

        // @ac foundation:AcceptanceCriterion_1798410424443
        let mut linked = messages.clone();
        linked[6] = ChatMessage::text("user", "ok");
        linked[6].is_context_continuation = true;
        let mut follow_up = LocalHistory::new(None, "", &linked);
        assert_eq!(follow_up.turns.len(), 1);
        assert!(follow_up.project_historical_results().is_none());
        follow_up.readable_results = true;
        let continued = render(&follow_up.project_historical_results().unwrap());
        assert!(continued.contains("old task request") && continued.contains("ok"));
        assert!(continued.contains("anthropic:ToolResultBlock_1_0"));
        assert!(continued.contains("anthropic:ToolResultBlock_2_0"));
        assert!(!continued.contains("anthropic:ToolResultBlock_3_0"));
        assert!(continued.contains(&"x".repeat(12_300)));
    }

    #[test]
    fn historical_results_without_unambiguous_provenance_stay_intact() {
        let call = ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
            id: "call-1".into(), name: "search".into(), input: serde_json::json!({"reason":"test"}),
        }]);
        for refs in [
            vec![],
            vec![("call-1".into(), "invalid:1".into())],
            vec![("call-1".into(), "anthropic:ToolResultBlock_1_0".into()),
                 ("call-1".into(), "anthropic:ToolResultBlock_2_0".into())],
        ] {
            let messages = vec![
                ChatMessage::text("user", "old"), call.clone(),
                result_message(&"x".repeat(14_700), refs),
                ChatMessage::text("user", "current"),
            ];
            let mut history = LocalHistory::new(None, "", &messages);
            history.readable_results = true;
            assert!(history.project_historical_results().is_none());
        }
    }

}
