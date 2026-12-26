use std::num::NonZeroU32;
use std::sync::Arc;
use tauri::Emitter;
use tokio::sync::Mutex;

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaModel};

use llama_cpp_2::sampling::LlamaSampler;

use crate::ai::providers::{MessageContent, ToolDefinition, UsageInfo};
use crate::ai::{GenerateRequest, GenerateResponse, ToolCall};
use crate::commands::local_model::{resolve_local_model, LocalModelDescriptor};

// The guard follows each blocking worker through context destruction, including cancellation.
static RESIDENT_MODEL: Mutex<Option<(String, LlamaModel)>> = Mutex::const_new(None);

lazy_static::lazy_static! {
    static ref LLAMA_BACKEND: std::sync::Mutex<Option<Arc<LlamaBackend>>> =
        std::sync::Mutex::new(None);
}

const LOCAL_CONTEXT_WINDOW: u32 = 65536;
const LOCAL_MAX_OUTPUT_TOKENS: u32 = 2048;
const LOOKAHEAD_FLUSH_THRESHOLD: usize = 20;
const TOOL_DESC_MAX_LEN: usize = 80;

fn get_or_init_backend() -> Result<Arc<LlamaBackend>, String> {
    let mut guard = LLAMA_BACKEND
        .lock()
        .map_err(|e| format!("Backend lock poisoned: {}", e))?;
    if let Some(b) = guard.as_ref() {
        return Ok(Arc::clone(b));
    }
    let backend =
        LlamaBackend::init().map_err(|e| format!("Failed to init llama backend: {}", e))?;
    let backend = Arc::new(backend);
    *guard = Some(Arc::clone(&backend));
    Ok(backend)
}

pub struct LocalProvider {
    model_path: String,
}

impl LocalProvider {
    pub fn new(model_path: String) -> Self {
        Self { model_path }
    }

    pub async fn generate_stream(
        &self,
        request: GenerateRequest,
        app: &tauri::AppHandle,
        conversation_id: &str,
    ) -> Result<GenerateResponse, String> {
        let tools = request.tools.as_deref().unwrap_or(&[]);
        let tool_injection = format_tools_for_prompt(tools);

        let mut messages: Vec<(String, String)> = Vec::new();
        if let Some(ref system) = request.system {
            messages.push((
                "system".to_string(),
                format!("{}{}", system, tool_injection),
            ));
        }
        for msg in &request.messages {
            let role = match msg.role.as_str() {
                "user" => "user",
                "assistant" => "assistant",
                _ => continue,
            };
            let text = extract_text_content(&msg.content);
            if text.is_empty() {
                continue;
            }
            // Merge consecutive same-role messages so tool results (which arrive as a
            // separate user turn) are folded into the next real user message rather
            // than creating a pattern the model might reproduce.
            if let Some(last) = messages.last_mut() {
                if last.0 == role && role != "system" {
                    last.1.push('\n');
                    last.1.push_str(&text);
                    continue;
                }
            }
            messages.push((role.to_string(), text));
        }

        let model_path = self.model_path.clone();
        let output_tokens = request
            .max_tokens
            .unwrap_or(LOCAL_MAX_OUTPUT_TOKENS)
            .min(LOCAL_MAX_OUTPUT_TOKENS);

        let conv_id = conversation_id.to_string();
        let app_clone = app.clone();

        crate::commands::log_backend("info", "[LOCAL AI] Starting inference...");

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let mut resident = RESIDENT_MODEL.lock().await;
        let worker = tokio::task::spawn_blocking(move || {
            run_inference(
                &mut resident,
                &model_path,
                &messages,
                output_tokens,
                |piece| tx.send(piece).is_ok(),
            )
        });

        let mut full_text = String::new();
        let mut response_text = String::new();
        let mut processor = StreamProcessor::new();

        loop {
            match rx.recv().await {
                None => break,
                Some(piece) if piece.is_empty() => {}
                Some(piece) => {
                    full_text.push_str(&piece);
                    let (to_emit, should_stop) = processor.feed(&piece);
                    if let Some(text) = to_emit {
                        response_text.push_str(&text);
                        app_clone
                            .emit(
                                "chat-ai-delta",
                                serde_json::json!({
                                    "conversationId": conv_id,
                                    "type": "text",
                                    "text": text,
                                }),
                            )
                            .ok();
                    }
                    if should_stop {
                        drop(rx); // causes on_token to return false → inference loop breaks
                        break;
                    }
                }
            }
        }

        // Flush any buffered lookahead that turned out not to be a tool call.
        if let Some(remaining) = processor.flush_pending_text() {
            if !remaining.is_empty() {
                response_text.push_str(&remaining);
                app_clone
                    .emit(
                        "chat-ai-delta",
                        serde_json::json!({
                            "conversationId": conv_id,
                            "type": "text",
                            "text": remaining,
                        }),
                    )
                    .ok();
            }
        }

        let stats = worker
            .await
            .map_err(|e| format!("Local inference worker failed: {e}"))?
            .inspect_err(|e| crate::commands::log_backend("error", &format!("[LOCAL AI] {e}")))?;
        crate::commands::log_backend(
            "info",
            &format!(
                "[LOCAL AI] Inference complete: {} prompt tokens, {} completion tokens",
                stats.prompt_tokens, stats.completion_tokens
            ),
        );
        let usage = Some(UsageInfo {
            input_tokens: stats.prompt_tokens as u32,
            output_tokens: stats.completion_tokens as u32,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
        });

        let tool_calls = parse_all_tool_calls_from_output(&full_text);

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
            thinking_blocks: vec![],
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
            }
            rest = &rest[index..];
            if let Some(after) = rest.strip_prefix(OPEN) {
                self.hidden = true;
                rest = after;
            } else if let Some(after) = rest.strip_prefix(CLOSE) {
                self.hidden = false;
                rest = after;
            } else if OPEN.starts_with(rest) || CLOSE.starts_with(rest) {
                break;
            } else {
                if !self.hidden {
                    visible.push('<');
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

    for tool in tools {
        out.push_str(&compact_tool_signature(tool));
        out.push('\n');
    }

    out
}

fn compact_tool_signature(tool: &ToolDefinition) -> String {
    let params = schema_params_signature(&tool.input_schema);
    let desc = tool.description.trim();
    let desc = if desc.len() > TOOL_DESC_MAX_LEN {
        &desc[..TOOL_DESC_MAX_LEN]
    } else {
        desc
    };
    format!("- {}({}) — {}", tool.name, params, desc)
}

fn schema_params_signature(schema: &serde_json::Value) -> String {
    let props = match schema.get("properties").and_then(|p| p.as_object()) {
        Some(p) => p,
        None => return String::new(),
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    // Array-mode tools have a single "operations" key wrapping an array of objects.
    // Expand the item schema so the model sees the actual field names instead of just "array".
    if props.len() == 1 {
        if let Some(ops) = props.get("operations") {
            if let Some(items) = ops.get("items") {
                if items.get("type").and_then(|t| t.as_str()) == Some("object") {
                    let inner = schema_params_signature(items);
                    return format!("operations: [{{{}}}]", inner);
                }
            }
        }
    }

    props
        .iter()
        .map(|(name, prop)| {
            let type_str = prop.get("type").and_then(|t| t.as_str()).unwrap_or("any");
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
const GEMMA_STR_DELIM: &str = "<|\"|>";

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

fn detect_chat_template(
    model: &LlamaModel,
) -> Result<llama_cpp_2::model::LlamaChatTemplate, String> {
    if let Ok(tmpl) = model.chat_template(None) {
        let test_msg = vec![LlamaChatMessage::new("user".to_string(), "hi".to_string())
            .map_err(|e| format!("Failed to create test message: {}", e))?];
        if model.apply_chat_template(&tmpl, &test_msg, true).is_ok() {
            return Ok(tmpl);
        }
    }
    llama_cpp_2::model::LlamaChatTemplate::new("gemma")
        .map_err(|e| format!("Failed to create gemma template: {}", e))
}

/// `on_token` returns `false` to stop generation early (e.g. tool call complete).
fn run_inference<F>(
    resident: &mut Option<(String, LlamaModel)>,
    model_path: &str,
    messages: &[(String, String)],
    output_tokens: u32,
    mut on_token: F,
) -> Result<InferenceStats, String>
where
    F: FnMut(String) -> bool,
{
    let path = std::path::Path::new(model_path);
    if !path.is_file() {
        return Err(format!("Model file not found: {model_path}"));
    }
    let identifier = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let profile = resolve_local_model(identifier)?;
    #[cfg(test)]
    let load_start = std::time::Instant::now();
    let backend = get_or_init_backend()?;
    let model = load_model(resident, model_path, || {
        LlamaModel::load_from_file(&backend, path, &LlamaModelParams::default())
            .map_err(|e| format!("Failed to load {identifier}: {e}"))
    })?;
    #[cfg(test)]
    let load_elapsed = load_start.elapsed();
    let tmpl = detect_chat_template(model)?;

    let chat_messages: Vec<LlamaChatMessage> = messages
        .iter()
        .map(|(role, content)| {
            LlamaChatMessage::new(role.clone(), content.clone())
                .map_err(|e| format!("Failed to create chat message: {}", e))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let prompt = model
        .apply_chat_template(&tmpl, &chat_messages, true)
        .map_err(|e| format!("Failed to apply chat template: {}", e))?;

    let mut channels = GemmaChannels {
        hidden: prompt.trim_end().ends_with("<|channel>thought"),
        ..GemmaChannels::default()
    };
    let vocab = model.vocab();
    let mut tokens = vocab.tokenize(prompt.as_bytes(), false, true);
    tokens.insert(0, vocab.bos());

    let n_input = tokens.len();

    let budget = working_set_budget(&backend, profile);
    let n_ctx = context_for_request(n_input, output_tokens, model.n_ctx_train(), profile, budget)?;
    #[cfg(not(test))]
    crate::commands::log_backend("info", &format!(
        "[LOCAL AI] Context model={identifier} prompt_tokens={n_input} output_budget={output_tokens} n_ctx={n_ctx} estimated_bytes={} budget_bytes={budget:?}",
        profile.estimated_memory_bytes(n_ctx),
    ));
    const PROMPT_CHUNK: usize = 512;
    let ctx_params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(n_ctx))
        .with_n_batch(PROMPT_CHUNK as u32)
        .with_n_ubatch(128);
    // A request owns its context. llama_free synchronizes queued GPU work before freeing it.
    let mut ctx = model
        .new_context(&backend, ctx_params)
        .map_err(|e| format!("Failed to create {identifier} context ({n_ctx} tokens): {e}"))?;
    let mut batch = LlamaBatch::new(PROMPT_CHUNK, 1);
    let mut chunk_start = 0;
    while chunk_start < n_input {
        let chunk_end = (chunk_start + PROMPT_CHUNK).min(n_input);
        batch.clear();
        for j in chunk_start..chunk_end {
            let is_last_token = j == n_input - 1;
            batch
                .add(tokens[j], j as i32, &[0], is_last_token)
                .map_err(|e| format!("Failed to add token to batch: {}", e))?;
        }
        ctx.decode(&mut batch).map_err(|e| {
            format!(
                "Failed to decode prompt chunk {}-{}: {}",
                chunk_start, chunk_end, e
            )
        })?;
        chunk_start = chunk_end;
    }

    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(42);
    let mut sampler = LlamaSampler::chain_simple([
        LlamaSampler::penalties(model.n_vocab(), 64, 1.1, 0.0, 0.0),
        LlamaSampler::temp(1.0),
        LlamaSampler::top_p(0.95, 1),
        LlamaSampler::dist(seed),
    ]);
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let n_input_i32 = n_input as i32;
    let mut n_cur = n_input_i32;

    loop {
        let token = sampler.sample(&ctx, batch.n_tokens() - 1);
        sampler.accept(token);

        if vocab.is_eog(token) {
            break;
        }

        let piece_bytes = vocab.token_to_piece(token, true, None);
        let mut piece = String::with_capacity(piece_bytes.len().saturating_mul(3));
        let (_, bytes_read, _) = decoder.decode_to_string(&piece_bytes, &mut piece, false);
        debug_assert_eq!(bytes_read, piece_bytes.len());
        let piece = channels.feed(&piece);
        if !on_token(piece) {
            // Caller requested stop (e.g. tool call complete, channel closed).
            n_cur += 1;
            break;
        }

        batch.clear();
        batch
            .add(token, n_cur, &[0], true)
            .map_err(|e| format!("Failed to add generated token: {}", e))?;
        ctx.decode(&mut batch)
            .map_err(|e| format!("Failed to decode generated token: {}", e))?;
        n_cur += 1;

        if n_cur - n_input_i32 >= output_tokens as i32 {
            break;
        }
    }

    let pending = channels.finish();
    if !pending.is_empty() {
        on_token(pending);
    }
    Ok(InferenceStats {
        prompt_tokens: n_input,
        completion_tokens: (n_cur - n_input_i32) as usize,
        #[cfg(test)]
        load_elapsed,
        #[cfg(test)]
        context_tokens: n_ctx,
    })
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
    let context = u32::try_from(prompt_tokens).ok()
        .and_then(|n| n.checked_add(output_tokens))
        .and_then(|n| n.checked_next_multiple_of(256))
        .filter(|n| *n <= limit)
        .ok_or_else(|| format!("Local context limit is {limit} tokens; prompt has {prompt_tokens} and output reserves {output_tokens}"))?;
    let estimate = profile.estimated_memory_bytes(context);
    if let Some(bytes) = budget {
        if estimate > bytes {
            return Err(format!("Insufficient memory for {} at {context} context tokens ({prompt_tokens} prompt + {output_tokens} output): estimated {estimate} bytes, budget {bytes} bytes", profile.identifier));
        }
    }
    Ok(context)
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
