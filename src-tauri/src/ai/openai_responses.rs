use crate::ai::providers::{ContentBlock, MessageContent, UsageInfo};
use crate::ai::{GenerateRequest, GenerateResponse, ToolCall};
use base64::Engine;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::HashSet;
use tauri::Emitter;

mod reasoning;
mod socket;
use reasoning::ReasoningReplay;

pub struct OpenAIResponsesProvider {
    bearer_token: String,
    model: String,
    client: reqwest::Client,
    reasoning_effort: Option<String>,
    replay: ReasoningReplay,
    socket: socket::Session,
    deadline: Option<std::time::Duration>,
}

enum StreamEvent {
    TextDelta(String),
    Completed(Value),
    Ignored,
}

#[derive(Default)]
struct ResponseStreamAccumulator {
    buffer: Vec<u8>,
    text: String,
    completed: Option<Value>,
}

impl ResponseStreamAccumulator {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, String> {
        self.buffer.extend_from_slice(bytes);
        let mut deltas = Vec::new();
        while let Some((end, separator_len)) = Self::event_separator(&self.buffer) {
            let event_block = self.buffer[..end].to_vec();
            self.buffer.drain(..end + separator_len);
            self.process_event_block(&event_block, &mut deltas)?;
        }
        Ok(deltas)
    }

    fn event_separator(buffer: &[u8]) -> Option<(usize, usize)> {
        [
            buffer
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|index| (index, 4)),
            buffer
                .windows(2)
                .position(|window| window == b"\n\n")
                .map(|index| (index, 2)),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(index, _)| *index)
    }

    fn finish(
        mut self,
        replay: &ReasoningReplay,
    ) -> Result<(GenerateResponse, Vec<String>), String> {
        let mut trailing_deltas = Vec::new();
        if self.buffer.iter().any(|byte| !byte.is_ascii_whitespace()) {
            let event_block = std::mem::take(&mut self.buffer);
            self.process_event_block(&event_block, &mut trailing_deltas)?;
        }

        let completed = self.completed.as_ref().ok_or_else(|| {
            "OpenAI Responses stream ended without response.completed".to_string()
        })?;
        let mut response = OpenAIResponsesProvider::parse_completed(completed)?;
        replay.capture(completed, &response.tool_calls);
        if !self.text.is_empty() {
            response.content = self.text;
        }
        Ok((response, trailing_deltas))
    }

    fn process_event_block(
        &mut self,
        event_block: &[u8],
        deltas: &mut Vec<String>,
    ) -> Result<(), String> {
        let event_block = std::str::from_utf8(event_block)
            .map_err(|error| format!("Invalid UTF-8 in OpenAI Responses stream event: {error}"))?;
        let data = event_block
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim)
            .collect::<String>();
        if data.is_empty() {
            return Ok(());
        }
        if data == "[DONE]" {
            return Ok(());
        }

        let event: Value = serde_json::from_str(&data)
            .map_err(|error| format!("Invalid OpenAI Responses stream event: {error}"))?;
        match OpenAIResponsesProvider::classify_stream_event(&event)? {
            StreamEvent::TextDelta(delta) => {
                self.text.push_str(&delta);
                deltas.push(delta);
            }
            StreamEvent::Completed(response) => self.completed = Some(response),
            StreamEvent::Ignored => {}
        }
        Ok(())
    }
}

pub(crate) fn enter_generation(
    provider: &crate::ai::AiProvider,
) -> Option<(reasoning::LoopScope<'_>, socket::Scope<'_>)> {
    match provider {
        crate::ai::AiProvider::OpenAIResponses(active) => {
            Some((active.replay.enter(), active.socket.enter()))
        }
        _ => None,
    }
}

impl OpenAIResponsesProvider {
    pub fn new(bearer_token: String, model: String, timeout_secs: u64) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            bearer_token,
            model,
            client,
            reasoning_effort: None,
            replay: Default::default(),
            socket: Default::default(),
            deadline: Some(std::time::Duration::from_secs(timeout_secs)),
        }
    }

    /// Creates a provider client without a request deadline. Background ingestion
    /// must wait for the real provider result rather than fail after an arbitrary
    /// elapsed duration.
    pub fn new_without_request_deadline(bearer_token: String, model: String) -> Self {
        let client = reqwest::Client::new();
        Self {
            bearer_token,
            model,
            client,
            reasoning_effort: None,
            replay: Default::default(),
            socket: Default::default(),
            deadline: None,
        }
    }

    // A side request can finish between tool selection and execution. Share
    // transport settings, never the active turn's encrypted continuation.
    pub(crate) fn for_summary(&self) -> Self {
        Self {
            bearer_token: self.bearer_token.clone(),
            model: self.model.clone(),
            client: self.client.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            replay: Default::default(),
            socket: Default::default(),
            deadline: self.deadline,
        }
    }

    pub(crate) fn reset_generation(&self) {
        self.replay.clear();
        self.socket.reset();
    }

    pub(crate) fn with_effort(mut self, effort: Option<String>) -> Self {
        self.reasoning_effort = effort.filter(|level| {
            crate::ai::openai_effort::options(&self.model).contains(&level.as_str())
        });
        self
    }

    pub(super) fn tokenizer(&self) -> Option<&'static tiktoken_rs::CoreBPE> {
        tiktoken_rs::bpe_for_model(&self.model).ok()
    }

    pub(super) fn request_body(&self, request: &GenerateRequest) -> Result<Value, String> {
        let mut instructions = Vec::new();
        if let Some(system) = &request.system {
            instructions.push(system.clone());
        }
        if let Some(context) = &request.blackboard_context {
            instructions.push(context.clone());
        }

        let mut input = Vec::new();
        let mut replay_from = 0;
        for message in &request.messages {
            if crate::ai::objective_context::is_request(message) {
                replay_from = input.len();
            }
            match &message.content {
                MessageContent::Text(text) => {
                    input.push(json!({"role": message.role, "content": text}))
                }
                MessageContent::ContentBlocks(blocks) => {
                    for block in blocks {
                        match block {
                            ContentBlock::Text { text } => input.push(json!({"role": message.role, "content": text})),
                            ContentBlock::ToolUse { id, name, input: arguments } => input.push(json!({
                                "type":"function_call", "call_id":id, "name":name,
                                "arguments":arguments.to_string()
                            })),
                            ContentBlock::ToolResult { tool_use_id, content, is_error: _ } => {
                                input.push(response_function_call_output(tool_use_id, content)?)
                            }
                            ContentBlock::Image { source } => input.push(json!({
                                "role": message.role,
                                "content": [{"type":"input_image", "image_url":format!("data:{};base64,{}", source.media_type, source.data)}]
                            })),
                            ContentBlock::Document { source } => input.push(json!({
                                "role": message.role,
                                "content": [response_pdf_file(&source.source_type, &source.media_type, &source.data)?]
                            })),
                            ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {}
                        }
                    }
                }
            }
        }

        // Only a real result authorizes replay. Orphan repair comes afterwards.
        self.replay.inject(&mut input, replay_from);
        let repaired_call_ids = repair_missing_function_call_outputs(&mut input);
        for call_id in &repaired_call_ids {
            crate::commands::log_backend(
                "warn",
                &format!(
                    "[OPENAI RESPONSES] Repaired missing function_call_output for {call_id} before request"
                ),
            );
        }

        let mut body = json!({
            "model": self.model,
            "input": input,
            "store": false,
            "stream": true,
            "max_output_tokens": request.max_tokens.unwrap_or(4096),
        });
        if let Some(effort) = &self.reasoning_effort {
            body["reasoning"] = json!({"effort": effort});
        }
        if !instructions.is_empty() {
            body["instructions"] = json!(instructions.join("\n\n"));
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(tools) = &request.tools {
            if !tools.is_empty() {
                body["tools"] = json!(tools
                    .iter()
                    .map(|tool| json!({
                        "type":"function", "name":tool.name, "description":tool.description,
                        "parameters":tool.input_schema, "strict":false
                    }))
                    .collect::<Vec<_>>());
                body["tool_choice"] = request.tool_choice.clone().unwrap_or(json!("auto"));
            }
        }
        Ok(body)
    }

    fn api_error(status: reqwest::StatusCode, body: &str) -> String {
        let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let code = parsed["error"]["code"].as_str().unwrap_or("");
        let message = parsed["error"]["message"].as_str().unwrap_or(body);
        if status.as_u16() == 429
            && (code.contains("usage")
                || code.contains("quota")
                || message.to_lowercase().contains("usage limit"))
        {
            format!("CHATGPT_USAGE_LIMIT: {message}")
        } else {
            format!("OpenAI Responses API error {}: {}", status, message)
        }
    }

    fn retry_body_without_unsupported_temperature(
        body: &Value,
        status: reqwest::StatusCode,
        error_payload: &str,
    ) -> Option<Value> {
        if status != reqwest::StatusCode::BAD_REQUEST || body.get("temperature").is_none() {
            return None;
        }

        let normalized = error_payload
            .to_ascii_lowercase()
            .replace(['\"', '\'', '`'], "");
        if !normalized.contains("unsupported parameter: temperature") {
            return None;
        }

        let mut retry_body = body.clone();
        retry_body.as_object_mut()?.remove("temperature");
        Some(retry_body)
    }

    // Only dispatch emits this trace. Budget probes may build the same body many times.
    fn dispatch_metadata(body: &Value, streaming: bool) -> Option<String> {
        let model = body["model"].as_str()?;
        let levels = crate::ai::openai_effort::options(model);
        if levels.is_empty() {
            return None;
        }
        let effort = body["reasoning"]["effort"].as_str()
            .filter(|level| levels.contains(level)).unwrap_or("default");
        let input = body["input"].as_array()?;
        let count = |kind: &str| input.iter().filter(|v| v["type"] == kind).count();
        let opaque_bytes: usize = input.iter().filter_map(|v| v["encrypted_content"].as_str())
            .map(str::len).sum();
        Some(format!(
            "[OPENAI RESPONSES] model={model} effort={effort} stream_ui={streaming} tool_outputs={} opaque_items={} opaque_bytes={opaque_bytes}",
            count("function_call_output"), count("reasoning")
        ))
    }

    fn http_endpoint(&self) -> &str {
        #[cfg(test)]
        if let Some(endpoint) = self.socket.test_http.as_deref() {
            return endpoint;
        }
        "https://api.openai.com/v1/responses"
    }

    async fn send_with_temperature_compatibility_retry(
        &self,
        body: Value,
        request_error_prefix: &str,
    ) -> Result<reqwest::Response, String> {
        let response = self
            .client
            .post(self.http_endpoint())
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await
            .map_err(|error| format!("{request_error_prefix}: {error}"))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }

        let payload = response
            .text()
            .await
            .map_err(|error| format!("Could not read OpenAI error response: {error}"))?;
        let Some(retry_body) =
            Self::retry_body_without_unsupported_temperature(&body, status, &payload)
        else {
            return Err(Self::api_error(status, &payload));
        };

        crate::commands::log_backend(
            "warn",
            "[OPENAI RESPONSES] Retrying once without unsupported temperature parameter",
        );
        let retry_response = self
            .client
            .post(self.http_endpoint())
            .bearer_auth(&self.bearer_token)
            .json(&retry_body)
            .send()
            .await
            .map_err(|error| format!("{request_error_prefix}: {error}"))?;
        let retry_status = retry_response.status();
        if retry_status.is_success() {
            return Ok(retry_response);
        }

        let retry_payload = retry_response
            .text()
            .await
            .map_err(|error| format!("Could not read OpenAI error response: {error}"))?;
        Err(Self::api_error(retry_status, &retry_payload))
    }

    async fn collect_stream(
        &self,
        response: reqwest::Response,
        mut on_text_delta: impl FnMut(&str),
    ) -> Result<GenerateResponse, String> {
        let mut stream = response.bytes_stream();
        let mut accumulator = ResponseStreamAccumulator::default();
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|error| format!("OpenAI Responses stream read failed: {error}"))?;
            for delta in accumulator.push(&chunk)? {
                on_text_delta(&delta);
            }
        }
        let (response, trailing_deltas) = accumulator.finish(&self.replay)?;
        for delta in trailing_deltas {
            on_text_delta(&delta);
        }
        Ok(response)
    }

    pub async fn generate(&self, request: GenerateRequest) -> Result<GenerateResponse, String> {
        let body = self.request_body(&request)?;
        if let Some(metadata) = Self::dispatch_metadata(&body, false) {
            crate::commands::log_backend("debug", &metadata);
        }
        self.dispatch(body, |_| {}).await
    }

    async fn dispatch(
        &self,
        body: Value,
        mut on_text: impl FnMut(&str),
    ) -> Result<GenerateResponse, String> {
        if let Some(response) = self.socket.attempt(self, &body, &mut on_text).await? {
            return Ok(response);
        }
        let prior_ids: HashSet<String> = body["input"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v["call_id"].as_str().map(str::to_owned))
            .collect();
        let response = self
            .send_with_temperature_compatibility_retry(body, "OpenAI Responses request failed")
            .await?;
        let result = self.collect_stream(response, on_text).await?;
        if result.tool_calls.iter().any(|c| prior_ids.contains(&c.id)) {
            return Err("Responses returned an already dispatched call ID".into());
        }
        Ok(result)
    }

    pub async fn generate_stream(
        &self,
        request: GenerateRequest,
        app: &tauri::AppHandle,
        conversation_id: &str,
    ) -> Result<GenerateResponse, String> {
        let body = self.request_body(&request)?;
        if let Some(metadata) = Self::dispatch_metadata(&body, true) {
            crate::commands::log_backend("debug", &metadata);
        }
        self.dispatch(body, |delta| {
            app.emit(
                "chat-ai-delta",
                json!({"conversationId":conversation_id,"type":"text","text":delta}),
            )
            .ok();
        })
        .await
    }

    fn classify_stream_event(event: &Value) -> Result<StreamEvent, String> {
        match event["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => Ok(event["delta"]
                .as_str()
                .map(|delta| StreamEvent::TextDelta(delta.to_string()))
                .unwrap_or(StreamEvent::Ignored)),
            "response.completed" => Ok(StreamEvent::Completed(event["response"].clone())),
            "response.failed" | "error" => Err(format!(
                "OpenAI Responses failed: {}",
                event["response"]["error"]["message"]
                    .as_str()
                    .or(event["error"]["message"].as_str())
                    .or(event["message"].as_str())
                    .unwrap_or("unspecified provider error")
            )),
            // Function-call deltas are provisional. Only response.completed is authoritative.
            _ => Ok(StreamEvent::Ignored),
        }
    }

    fn parse_completed(response: &Value) -> Result<GenerateResponse, String> {
        let mut content = String::new();
        let mut tool_calls = Vec::new();
        let mut seen_call_ids = HashSet::new();
        for item in response["output"].as_array().into_iter().flatten() {
            match item["type"].as_str().unwrap_or("") {
                "message" => {
                    for part in item["content"].as_array().into_iter().flatten() {
                        if part["type"] == "output_text" {
                            content.push_str(part["text"].as_str().unwrap_or(""));
                        }
                    }
                }
                "function_call" => {
                    let call_id = item["call_id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| "OpenAI function call is missing its call_id".to_string())?;
                    if !seen_call_ids.insert(call_id.to_string()) {
                        continue;
                    }
                    let name = item["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .ok_or_else(|| {
                            format!("OpenAI function call '{call_id}' is missing its name")
                        })?;
                    let arguments = item["arguments"].as_str().ok_or_else(|| {
                        format!("OpenAI function call '{name}' ({call_id}) is missing arguments")
                    })?;
                    if arguments.trim().is_empty() {
                        return Err(format!(
                            "OpenAI function call '{name}' ({call_id}) returned empty arguments; expected a JSON object"
                        ));
                    }
                    let input: Value = serde_json::from_str(arguments).map_err(|error| {
                        format!("Invalid arguments for OpenAI function call '{name}' ({call_id}): {error}")
                    })?;
                    if !input.is_object() {
                        return Err(format!(
                            "OpenAI function call '{name}' ({call_id}) arguments must be a JSON object"
                        ));
                    }
                    tool_calls.push(ToolCall {
                        id: call_id.to_string(),
                        name: name.to_string(),
                        input,
                    });
                }
                _ => {}
            }
        }
        // OpenAI input_tokens includes cached tokens. Keep the existing
        // accounting fields unchanged until the cost contract can represent
        // inclusive input without charging cached tokens twice.
        #[cfg(not(test))]
        if let Some(usage) = response.get("usage").filter(|v| !v.is_null()) {
            let cached = response_cached_tokens(usage);
            crate::commands::log_backend("debug", &format!(
                "[OPENAI RESPONSES] cached_input_tokens={}",
                cached.map_or_else(|| "unavailable".to_string(), |n| n.to_string())
            ));
        }
        let usage = response
            .get("usage")
            .filter(|value| !value.is_null())
            .map(|value| UsageInfo {
                input_tokens: value["input_tokens"].as_u64().unwrap_or(0) as u32,
                output_tokens: value["output_tokens"].as_u64().unwrap_or(0) as u32,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
            });
        Ok(GenerateResponse {
            content,
            stop_reason: Some(
                if tool_calls.is_empty() {
                    "end_turn"
                } else {
                    "tool_calls"
                }
                .to_string(),
            ),
            tool_calls,
            thinking_blocks: vec![],
            usage,
            model_used: response["model"].as_str().map(str::to_string),
        })
    }
}

// @ac foundation:AcceptanceCriterion_1798639932243
// @ac foundation:AcceptanceCriterion_1798639932251
fn response_pdf_file(source_type: &str, media_type: &str, data: &str) -> Result<Value, String> {
    if source_type != "base64" || media_type != "application/pdf" {
        return Err("Unsupported document source for OpenAI Responses; expected a base64 PDF".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(data)
        .map_err(|_| "Invalid base64 PDF for OpenAI Responses".to_string())?;
    if !bytes.starts_with(b"%PDF-") {
        return Err("Invalid PDF document for OpenAI Responses".into());
    }
    Ok(json!({
        "type": "input_file",
        "filename": "document.pdf",
        "file_data": format!("data:application/pdf;base64,{data}")
    }))
}

/// Preserve arrays as Responses multimodal output only when every entry is a
/// supported, explicitly typed block. Tool results often contain JSON arrays
/// as ordinary data (for example, a list of ontology widgets); passing those
/// arrays through as content blocks makes the API reject objects without `type`.
// @story foundation:UserStory_1796921202375
// @ac foundation:AcceptanceCriterion_1796921202503
// @ac foundation:AcceptanceCriterion_1796921202550
fn response_tool_output(content: &Value) -> Result<Value, String> {
    let Value::Array(parts) = content else {
        // Responses accepts a string or content blocks, never a raw JSON
        // object, scalar or null. Do not double-encode existing strings.
        return Ok(match content {
            Value::String(_) => content.clone(),
            value => Value::String(value.to_string()),
        });
    };

    // The chat tool bridge stores Claude-style document/image blocks as a
    // JSON array. Convert these blocks at the provider boundary, not to text.
    if parts.iter().any(|part| {
        matches!(part.get("type").and_then(Value::as_str), Some("document" | "image"))
            && part.get("source").is_some()
    }) {
        let mut converted = Vec::with_capacity(parts.len());
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("document") => {
                    let source = &part["source"];
                    converted.push(response_pdf_file(
                        source["type"].as_str().unwrap_or(""),
                        source["media_type"].as_str().unwrap_or(""),
                        source["data"].as_str().unwrap_or(""),
                    )?);
                }
                Some("image") => {
                    let source = &part["source"];
                    let media_type = source["media_type"].as_str().unwrap_or("");
                    let data = source["data"].as_str().unwrap_or("");
                    if source["type"] != "base64" || !media_type.starts_with("image/") || data.is_empty() {
                        return Err("Invalid image source in tool output".into());
                    }
                    converted.push(json!({"type":"input_image", "image_url":format!("data:{media_type};base64,{data}")}));
                }
                Some("text") => {
                    let text = part["text"].as_str().ok_or("Invalid text block in tool output")?;
                    converted.push(json!({"type":"input_text", "text":text}));
                }
                Some("input_text" | "input_image" | "input_file") => converted.push(part.clone()),
                _ => return Err("Unsupported content block alongside a document or image in tool output".into()),
            }
        }
        return Ok(Value::Array(converted));
    }

    let is_multimodal_output = !parts.is_empty()
        && parts.iter().all(|part| {
            matches!(
                part.get("type").and_then(Value::as_str),
                Some("input_text" | "input_image" | "input_file")
            )
        });

    if is_multimodal_output {
        Ok(content.clone())
    } else {
        Ok(Value::String(content.to_string()))
    }
}

fn response_function_call_output(call_id: &str, content: &Value) -> Result<Value, String> {
    Ok(json!({
        "type": "function_call_output",
        "call_id": call_id,
        "output": response_tool_output(content)?
    }))
}

fn unconfirmed_output(output: &Value) -> bool {
    output == "Tool result unavailable (conversation was interrupted)"
        || output.as_str().is_some_and(|value| {
            value.starts_with("Tool execution was interrupted before its result could be confirmed.")
        })
}

const INTERRUPTED_OUTPUT: &str = "Tool execution was interrupted before its result could be confirmed. Do not repeat the call if it may have changed data; explain that the result is unknown.";

/// Ensure every function_call serialized into Responses input has exactly an
/// addressable output item, even when recovery encountered a partially persisted
/// tool turn. The synthetic output prevents an API-level pairing error without
/// claiming the tool's side effect completed.
fn repair_missing_function_call_outputs(input: &mut Vec<Value>) -> Vec<String> {

    let output_ids: HashSet<String> = input
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call_output"))
        .filter_map(|item| {
            item.get("call_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let calls: Vec<(usize, String)> = input
        .iter()
        .enumerate()
        .filter(|(_, item)| item.get("type").and_then(Value::as_str) == Some("function_call"))
        .filter_map(|(index, item)| {
            item.get("call_id")
                .and_then(Value::as_str)
                .filter(|call_id| !call_id.is_empty())
                .map(|call_id| (index, call_id.to_string()))
        })
        .collect();

    let mut missing: Vec<(usize, String)> = calls
        .into_iter()
        .filter(|(_, call_id)| !output_ids.contains(call_id))
        .collect();

    // Insert from right to left so each output immediately follows its call while
    // original indices for the remaining insertions stay valid.
    for (index, call_id) in missing.iter().rev() {
        input.insert(
            index + 1,
            json!({"type":"function_call_output", "call_id":call_id, "output":INTERRUPTED_OUTPUT}),
        );
    }

    missing.into_iter().map(|(_, call_id)| call_id).collect()
}

// The documented count is a subset of input_tokens, not an additional
// input total. Preserve the distinction between an absent field and zero.
fn response_cached_tokens(usage: &Value) -> Option<u64> {
    usage.get("input_tokens_details")?.get("cached_tokens")?.as_u64()
}

#[cfg(test)]
mod tests {
    use super::{
        response_function_call_output, response_tool_output, ContentBlock, OpenAIResponsesProvider,
        ResponseStreamAccumulator, StreamEvent,
    };
    use crate::ai::{ChatMessage, GenerateRequest};
    use serde_json::{json, Value};

    #[test]
    fn records_with_type_names_are_still_json() {
        let data = json!([{"type":"document","id":42},{"type":"image","id":43}]);
        assert_eq!(super::response_tool_output(&data).unwrap(), Value::String(data.to_string()));
    }

    fn synthetic_pdf() -> String {
        use base64::Engine;
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding"
        });
        let stream = doc.add_object(Stream::new(
            dictionary! {}, b"BT /F1 12 Tf 10 10 Td (SYNTHETIC_PAGE_2_QA731) Tj ET".to_vec(),
        ));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => stream,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } }
        });
        doc.objects.insert(pages, Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1
        }));
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn assert_pdf_marker(file_data: &Value) {
        use base64::Engine;
        let encoded = file_data.as_str().unwrap().strip_prefix("data:application/pdf;base64,").unwrap();
        let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap();
        let doc = lopdf::Document::load_mem(&bytes).unwrap();
        assert_eq!(doc.get_pages().len(), 1);
        assert!(doc.extract_text(&[1]).unwrap().contains("SYNTHETIC_PAGE_2_QA731"));
    }

    #[test]
    fn direct_pdf_is_a_native_responses_file() {
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let mut req = request();
        req.messages = vec![ChatMessage::with_blocks("user", vec![ContentBlock::Document {
            source: crate::ai::providers::DocumentSource {
                source_type: "base64".into(), media_type: "application/pdf".into(), data: synthetic_pdf(),
            },
        }])];
        let body = provider.request_body(&req).unwrap();
        let file = &body["input"][0]["content"][0];
        assert_eq!(file["type"], "input_file");
        assert_eq!(file["filename"], "document.pdf");
        assert_pdf_marker(&file["file_data"]);
    }

    #[test]
    fn pdf_tool_result_is_native_and_keeps_call_identity() {
        let stored = json!([{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":synthetic_pdf()}}]).to_string();
        // message_to_api_format parses the persisted tool result array.
        let content: Value = serde_json::from_str(&stored).unwrap();
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let mut req = request();
        req.messages = vec![ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
            tool_use_id: "call-page-2".into(), content, is_error: Some(false),
        }])];
        let body = provider.request_body(&req).unwrap();
        let output = &body["input"][0];
        assert_eq!(output["call_id"], "call-page-2");
        assert_eq!(output["output"][0]["type"], "input_file");
        assert_pdf_marker(&output["output"][0]["file_data"]);
        assert!(output["output"].is_array());
    }

    #[test]
    fn malformed_pdf_is_an_explicit_request_error() {
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let mut req = request();
        req.messages = vec![ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
            tool_use_id: "call-bad-page".into(),
            content: json!([{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"not-base64!"}}]),
            is_error: Some(false),
        }])];
        assert!(provider.request_body(&req).is_err());
    }

    #[test]
    fn cached_input_count_distinguishes_missing_zero_and_nonzero() {
        assert_eq!(super::response_cached_tokens(&json!({"input_tokens": 100})), None);
        assert_eq!(super::response_cached_tokens(&json!({"input_tokens_details": {"cached_tokens": 0}})), Some(0));
        assert_eq!(super::response_cached_tokens(&json!({"input_tokens": 100, "input_tokens_details": {"cached_tokens": 30}})), Some(30));
        assert_eq!(super::response_cached_tokens(&json!({"input_tokens_details": {"cached_tokens": null}})), None);
    }

    fn request() -> GenerateRequest {
        GenerateRequest {
            messages: vec![ChatMessage::text("user", "Analise as conversas")],
            max_tokens: Some(512),
            temperature: None,
            system: None,
            blackboard_context: None,
            tools: None,
            supports_web_tools: false,
            thinking: None,
            tool_choice: None,
        }
    }

    fn event(value: serde_json::Value) -> String {
        format!("data: {}\n\n", value)
    }

    #[test]
    fn effort_is_optional_and_scoped_to_supported_models() {
        let p = OpenAIResponsesProvider::new_without_request_deadline(
            "fixture".into(),
            "gpt-6-luna".into(),
        );
        assert!(p
            .request_body(&request())
            .unwrap()
            .get("reasoning")
            .is_none());
        let p = p.with_effort(Some("high".into()));
        assert_eq!(
            p.request_body(&request()).unwrap()["reasoning"],
            json!({"effort":"high"})
        );
        let mut wire = p.request_body(&request()).unwrap();
        wire["input"] = json!([
            {"type":"function_call_output","output":"private"},
            {"type":"reasoning","encrypted_content":"opaque-value"}
        ]);
        assert_eq!(OpenAIResponsesProvider::dispatch_metadata(&wire, true).unwrap(),
            "[OPENAI RESPONSES] model=gpt-6-luna effort=high stream_ui=true tool_outputs=1 opaque_items=1 opaque_bytes=12");
        wire["model"] = json!("unknown");
        assert!(OpenAIResponsesProvider::dispatch_metadata(&wire, false).is_none());
        for effort in [None, Some("auto".into()), Some("invalid".into())] {
            let p = OpenAIResponsesProvider::new("fixture".into(), "gpt-6-luna".into(), 5)
                .with_effort(effort);
            assert!(p
                .request_body(&request())
                .unwrap()
                .get("reasoning")
                .is_none());
        }
    }

    // @ac foundation:AcceptanceCriterion_1798645833213
    #[test]
    fn encrypted_reasoning_stays_on_wire_and_tracks_only_complete_tool_pairs() {
        let new = || OpenAIResponsesProvider::new("fixture".into(), "model".into(), 5);
        let provider = new();
        let complete = |output: Value| {
            let mut stream = ResponseStreamAccumulator::default();
            let provisional = event(json!({"type":"response.output_item.added",
                "item":{"type":"reasoning","id":"rs_tmp","encrypted_content":"provisional"}}));
            let done = event(
                json!({"type":"response.completed","response":{"status":"completed","output":output}}),
            );
            for chunk in (provisional + done.as_str()).as_bytes().chunks(7) {
                assert!(stream.push(chunk).unwrap().is_empty());
            }
            let (response, deltas) = stream.finish(&provider.replay).unwrap();
            assert!(deltas.is_empty() && response.thinking_blocks.is_empty());
            let exported = serde_json::to_string(&response).unwrap();
            assert!(!exported.contains("secret") && !exported.contains("cipher"));
            response
        };
        let opaque = |id: &str| {
            json!({"type":"reasoning","id":id,"encrypted_content":format!("cipher-{id}"),
            "summary":[{"type":"summary_text","text":"secret"}],"content":[{"text":"secret"}]})
        };
        let call = |id: &str| json!({"type":"function_call","call_id":id,"name":"search","arguments":"{}"});
        let calls = |ids: &[&str]| {
            ChatMessage::with_blocks(
                "assistant",
                ids.iter()
                    .map(|id| ContentBlock::ToolUse {
                        id: id.to_string(),
                        name: "search".into(),
                        input: json!({}),
                    })
                    .collect(),
            )
        };
        let results = |ids: &[&str]| {
            ChatMessage::with_blocks(
                "user",
                ids.iter()
                    .map(|id| ContentBlock::ToolResult {
                        tool_use_id: id.to_string(),
                        content: json!("ok"),
                        is_error: None,
                    })
                    .collect(),
            )
        };

        let scope = provider.replay.enter();
        let first = complete(json!([
            opaque("rs_a"),
            opaque("rs_a"),
            call("a"),
            call("b")
        ]));
        assert_eq!(first.tool_calls.len(), 2);
        let mut req = request();
        req.messages
            .extend([calls(&["a", "b"]), results(&["b", "a"])]);
        // Task compaction may finish after tools are proposed but before they run.
        // The summary request must neither export nor clear the active continuation.
        let summary = provider.for_summary();
        assert!(!summary.request_body(&req).unwrap().to_string().contains("cipher"));
        summary.replay.capture(&json!({"output":[]}), &[]);
        let mut interrupted = request();
        interrupted.messages.extend([calls(&["a"]), ChatMessage::with_blocks("user", vec![
            ContentBlock::ToolResult {
                tool_use_id: "a".to_string(),
                content: json!("Tool execution was interrupted before its result could be confirmed."),
                is_error: Some(true),
            },
        ])]);
        assert!(!provider.request_body(&interrupted).unwrap().to_string().contains("cipher"));
        let body = provider.request_body(&req).unwrap();
        assert_eq!(body, provider.request_body(&req).unwrap()); // budget probe is read-only
        assert_eq!(body["store"], false);
        assert!(body.get("include").is_none());
        assert_eq!(
            body["input"][1],
            json!({"type":"reasoning","id":"rs_a","summary":[],"encrypted_content":"cipher-rs_a"})
        );
        assert_eq!(body["input"][2]["call_id"], "a");
        assert_eq!(body["input"][3]["call_id"], "b");
        assert_eq!(body["input"].as_array().unwrap().len(), 6);
        assert!(!new()
            .request_body(&req)
            .unwrap()
            .to_string()
            .contains("cipher"));
        for blocks in [
            vec![calls(&["a"])], // repair must not authorize replay
            vec![results(&["a"])],
            vec![calls(&["other"]), results(&["other"])],
            vec![calls(&["a"]), results(&["a", "a"])],
            vec![results(&["a"]), calls(&["a"])],
            vec![
                calls(&["a"]),
                results(&["a"]),
                ChatMessage::text("user", "new turn"),
            ],
        ] {
            let mut unrelated = request();
            unrelated.messages.extend(blocks);
            assert!(!provider
                .request_body(&unrelated)
                .unwrap()
                .to_string()
                .contains("cipher"));
        }
        complete(
            json!([{"type":"reasoning","id":"rs_raw","content":[{"text":"secret"}]},
            opaque("rs_c"), call("c"), opaque("rs_d"), call("d"), opaque("rs_unused")]),
        );
        req.messages
            .extend([calls(&["c", "d"]), results(&["c", "d"])]);
        let body = provider.request_body(&req).unwrap();
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 12);
        assert_eq!(input[1]["id"], "rs_a");
        assert_eq!(input[6]["id"], "rs_c");
        assert_eq!(input[7]["call_id"], "c");
        assert_eq!(input[8]["id"], "rs_d");
        assert_eq!(input[9]["call_id"], "d");
        assert!(!body.to_string().contains("secret"));
        complete(json!([{"type":"message","content":[{"type":"output_text","text":"done"}]}]));
        let mut reminded = req.clone();
        let mut reminder = ChatMessage::text("user", "report");
        reminder.is_context_continuation = true;
        reminded.messages.push(reminder);
        let next = provider.request_body(&reminded).unwrap();
        assert!(next["input"].as_array().unwrap().starts_with(input));
        drop(scope);
        assert!(!provider
            .request_body(&req)
            .unwrap()
            .to_string()
            .contains("cipher"));
    }

    #[test]
    fn agent_paging_uses_the_common_schema_in_responses() {
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let mut req = request();
        let tool = crate::commands::chat::loop_tools::build_conversation_tools()
            .into_iter().find(|t| t.name == "read_property_page").unwrap();
        let schema = tool.input_schema.clone();
        req.tools = Some(vec![tool]);
        let body = provider.request_body(&req).unwrap();
        assert_eq!(body["tools"][0]["parameters"], schema);
        assert_eq!(schema["properties"]["paging"]["anyOf"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn agent_requests_enable_streaming() {
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let body = provider.request_body(&request()).unwrap();

        assert_eq!(body["stream"], true);
    }

    #[test]
    fn unsupported_temperature_retry_removes_only_temperature() {
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let mut request = request();
        request.temperature = Some(0.3);
        let body = provider.request_body(&request).unwrap();

        let retry_body = OpenAIResponsesProvider::retry_body_without_unsupported_temperature(
            &body,
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"detail":"Unsupported parameter: temperature"}"#,
        )
        .unwrap();

        assert!(body.get("temperature").is_some());
        assert!(retry_body.get("temperature").is_none());
        assert_eq!(retry_body["model"], body["model"]);
        assert_eq!(retry_body["input"], body["input"]);
    }

    #[test]
    fn unsupported_temperature_retry_accepts_quoted_parameter_name() {
        let body = json!({"model":"test-model", "temperature":0.3});

        assert!(
            OpenAIResponsesProvider::retry_body_without_unsupported_temperature(
                &body,
                reqwest::StatusCode::BAD_REQUEST,
                r#"{"error":{"message":"Unsupported parameter: 'temperature'."}}"#,
            )
            .is_some()
        );
    }

    #[test]
    fn other_bad_requests_do_not_trigger_temperature_retry() {
        let body = json!({"model":"test-model", "temperature":0.3});

        assert!(
            OpenAIResponsesProvider::retry_body_without_unsupported_temperature(
                &body,
                reqwest::StatusCode::BAD_REQUEST,
                r#"{"detail":"Unsupported parameter: top_p"}"#,
            )
            .is_none()
        );
        assert!(
            OpenAIResponsesProvider::retry_body_without_unsupported_temperature(
                &body,
                reqwest::StatusCode::UNAUTHORIZED,
                r#"{"detail":"Unsupported parameter: temperature"}"#,
            )
            .is_none()
        );
    }

    #[test]
    fn response_outputs_preserve_typed_values_as_json_text_without_double_encoding() {
        for value in [json!({"value":17}), json!(false), json!(0), Value::Null] {
            let wire = super::response_function_call_output("fixture", &value).unwrap();
            let s = wire["output"].as_str().unwrap();
            assert_eq!(serde_json::from_str::<Value>(s).unwrap(), value);
        }
        let text = json!("{\"value\":17}");
        assert_eq!(super::response_tool_output(&text).unwrap(), text);
    }

    #[test]
    fn function_call_output_preserves_multimodal_content_arrays() {
        let content = json!([
            {"type":"input_text", "text":"Profile photo"},
            {"type":"input_image", "image_url":"data:image/png;base64,aGVsbG8="}
        ]);
        let output = response_function_call_output("call-read-image", &content).unwrap();

        assert_eq!(output["type"], "function_call_output");
        assert_eq!(output["output"][1]["type"], "input_image");
        assert_eq!(
            output["output"][1]["image_url"],
            "data:image/png;base64,aGVsbG8="
        );
    }

    #[test]
    fn function_call_output_keeps_plain_json_arrays_as_text() {
        let tool_result = json!([
            {"entity_iri":"foundation:WhatsAppSession_local","widget_type":"whatsapp_hub"}
        ]);
        let output = response_function_call_output("call-list-widgets", &tool_result).unwrap();

        assert_eq!(output["type"], "function_call_output");
        assert_eq!(output["call_id"], "call-list-widgets");
        assert_eq!(output["output"], tool_result.to_string());
        assert!(output["output"].is_string());
    }

    #[test]
    fn function_call_output_falls_back_for_unrecognized_block_types() {
        let value = json!([{"type":"ontology_entity","iri":"foundation:Person_1"}]);

        assert_eq!(
            response_tool_output(&value).unwrap(),
            Value::String(value.to_string())
        );
    }

    #[test]
    fn invalid_tool_call_always_gets_a_matching_responses_output() {
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let mut request = request();
        request.messages = vec![ChatMessage::with_blocks(
            "assistant",
            vec![ContentBlock::ToolUse {
                id: "call-invalid-describe-property".to_string(),
                name: "describe_property".to_string(),
                input: json!({"iri": null}),
            }],
        )];

        let body = provider.request_body(&request).unwrap();
        let input = body["input"].as_array().unwrap();
        let call = input
            .iter()
            .find(|item| item["type"] == "function_call")
            .unwrap();
        let output = input
            .iter()
            .find(|item| item["type"] == "function_call_output")
            .unwrap();

        assert_eq!(call["call_id"], "call-invalid-describe-property");
        assert_eq!(output["call_id"], call["call_id"]);
        assert!(output["output"]
            .as_str()
            .unwrap()
            .contains("result could be confirmed"));
    }

    #[test]
    fn stream_accumulator_returns_completed_tool_calls_and_usage() {
        let mut accumulator = ResponseStreamAccumulator::default();
        let text_delta =
            event(json!({"type":"response.output_text.delta","delta":"Relatório pronto"}));
        let tool_call = event(json!({
            "type":"response.completed",
            "response":{
                "model":"test-model",
                "output":[
                    {"type":"message","content":[{"type":"output_text","text":"Relatório pronto"}]},
                    {"type":"function_call","call_id":"call-1","name":"task_complete","arguments":"{\"output_iri\":\"foundation:Report_1\"}"}
                ],
                "usage":{"input_tokens":41,"output_tokens":12}
            }
        }));

        let deltas = accumulator.push(text_delta.as_bytes()).unwrap();
        assert_eq!(deltas, vec!["Relatório pronto"]);
        for chunk in tool_call.as_bytes().chunks(7) {
            accumulator.push(chunk).unwrap();
        }
        let (response, trailing_deltas) = accumulator.finish(&Default::default()).unwrap();

        assert!(trailing_deltas.is_empty());
        assert_eq!(response.content, "Relatório pronto");
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].name, "task_complete");
        assert_eq!(
            response.tool_calls[0].input["output_iri"],
            "foundation:Report_1"
        );
        assert_eq!(response.usage.unwrap().input_tokens, 41);
        assert_eq!(response.stop_reason.as_deref(), Some("tool_calls"));
    }

    #[tokio::test]
    async fn local_sse_transport_ignores_provisional_and_deduplicates_completed_calls() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = [
            event(json!({"type":"response.output_item.added","item":{
                "type":"function_call","call_id":"call-1","name":"search","arguments":""
            }})),
            event(json!({"type":"response.function_call_arguments.delta","delta":"{\"query\":\"test\"}"})),
            event(json!({"type":"response.completed","response":{"output":[
                {"type":"function_call","call_id":"call-1","name":"search","arguments":"{\"query\":\"test\"}"},
                {"type":"function_call","call_id":"call-1","name":"search","arguments":"{\"query\":\"test\"}"}
            ]}})),
        ].concat();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = socket.read(&mut request).unwrap();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
            for chunk in body.as_bytes().chunks(7) {
                socket.write_all(chunk).unwrap();
                socket.flush().unwrap();
            }
        });
        let response = reqwest::get(format!("http://{address}/stream")).await.unwrap();
        let provider = OpenAIResponsesProvider::new("token".into(), "model".into(), 30);
        let result = provider.collect_stream(response, |_| {}).await.unwrap();
        server.join().unwrap();
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].input["query"], "test");
    }

    #[test]
    fn stream_accumulator_propagates_provider_failure_and_missing_completion() {
        let mut failed = ResponseStreamAccumulator::default();
        let error_event = event(json!({
            "type":"response.failed",
            "response":{"error":{"message":"provider rejected request"}}
        }));
        assert!(failed
            .push(error_event.as_bytes())
            .unwrap_err()
            .contains("provider rejected request"));

        let incomplete = ResponseStreamAccumulator::default().finish(&Default::default()).unwrap_err();
        assert!(incomplete.contains("without response.completed"));
    }

    #[test]
    fn stream_accumulator_handles_fragmented_crlf_event_delimiters() {
        let mut accumulator = ResponseStreamAccumulator::default();
        let delta =
            event(json!({"type":"response.output_text.delta","delta":"OK"})).replace('\n', "\r\n");
        let completed = event(json!({
            "type":"response.completed",
            "response":{"output":[{"type":"message","content":[{"type":"output_text","text":"OK"}]}]}
        })).replace('\n', "\r\n");
        let input = format!("{delta}{completed}");
        let mut deltas = Vec::new();
        for chunk in input.as_bytes().chunks(3) {
            deltas.extend(accumulator.push(chunk).unwrap());
        }

        let (response, trailing_deltas) = accumulator.finish(&Default::default()).unwrap();
        deltas.extend(trailing_deltas);
        assert_eq!(deltas, vec!["OK"]);
        assert_eq!(response.content, "OK");
    }

    #[test]
    fn stream_accumulator_preserves_multibyte_text_split_across_chunks() {
        let mut accumulator = ResponseStreamAccumulator::default();
        let delta = event(json!({"type":"response.output_text.delta","delta":"ação 🚀"}));
        let completed = event(json!({
            "type":"response.completed",
            "response":{"output":[{"type":"message","content":[{"type":"output_text","text":"ação 🚀"}]}]}
        }));
        let input = format!("{delta}{completed}");
        let mut deltas = Vec::new();
        for chunk in input.as_bytes().chunks(1) {
            deltas.extend(accumulator.push(chunk).unwrap());
        }

        let (response, trailing_deltas) = accumulator.finish(&Default::default()).unwrap();
        deltas.extend(trailing_deltas);
        assert_eq!(deltas, vec!["ação 🚀"]);
        assert_eq!(response.content, "ação 🚀");
    }

    #[test]
    fn parses_tool_calls_from_completed_response_only() {
        let response = json!({
            "model": "test-model",
            "output": [{
                "type": "function_call",
                "call_id": "call-1",
                "name": "describe_individual",
                "arguments": "{\"iris\":[\"foundation:Person_1\"]}"
            }]
        });

        let parsed = OpenAIResponsesProvider::parse_completed(&response).unwrap();
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id, "call-1");
        assert_eq!(parsed.tool_calls[0].input["iris"][0], "foundation:Person_1");
    }

    #[test]
    fn completed_response_is_canonical_after_sse_argument_updates() {
        let sse_events = [
            json!({"type":"response.output_item.added", "output_index":0, "item":{"type":"function_call", "call_id":"call-1", "name":"describe_individual", "arguments":""}}),
            json!({"type":"response.function_call_arguments.delta", "output_index":0, "delta":"{\"iris\":[\"foundation:Person_1\"]}"}),
        ];
        for event in sse_events {
            assert!(matches!(
                OpenAIResponsesProvider::classify_stream_event(&event).unwrap(),
                StreamEvent::Ignored
            ));
        }
        let completed = json!({
            "output": [{
                "type": "function_call",
                "call_id": "call-1",
                "name": "describe_individual",
                "arguments": "{\"iris\":[\"foundation:Person_1\"]}"
            }]
        });
        let parsed = OpenAIResponsesProvider::parse_completed(&completed).unwrap();
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id, "call-1");
    }

    #[test]
    fn rejects_missing_empty_and_invalid_arguments() {
        for (arguments, expected) in [
            (None, "is missing arguments"),
            (Some(""), "returned empty arguments"),
            (Some("{"), "Invalid arguments for OpenAI function call"),
        ] {
            let mut call = json!({
                "type": "function_call",
                "call_id": "call-1",
                "name": "assert_individual"
            });
            if let Some(arguments) = arguments {
                call["arguments"] = json!(arguments);
            }
            let error =
                OpenAIResponsesProvider::parse_completed(&json!({"output": [call]})).unwrap_err();
            assert!(error.contains(expected), "unexpected error: {error}");
        }
    }

    #[test]
    fn rejects_non_object_tool_arguments() {
        for arguments in ["null", "[]", "42", "\"text\""] {
            let response = json!({"output": [{
                "type": "function_call", "call_id": "call-1",
                "name": "describe_individual", "arguments": arguments
            }]});
            let error = OpenAIResponsesProvider::parse_completed(&response).unwrap_err();
            assert!(error.contains("arguments must be a JSON object"), "{error}");
        }
    }

    #[test]
    fn preserves_distinct_tool_calls_and_deduplicates_repeated_call_ids() {
        let response = json!({
            "output": [
                {"type":"function_call", "call_id":"call-1", "name":"search", "arguments":"{\"query\":\"a\"}"},
                {"type":"function_call", "call_id":"call-1", "name":"search", "arguments":"{\"query\":\"a\"}"},
                {"type":"function_call", "call_id":"call-2", "name":"describe_individual", "arguments":"{\"iris\":[\"foundation:Person_1\"]}"}
            ]
        });

        let parsed = OpenAIResponsesProvider::parse_completed(&response).unwrap();
        assert_eq!(parsed.tool_calls.len(), 2);
        assert_eq!(parsed.tool_calls[0].id, "call-1");
        assert_eq!(parsed.tool_calls[1].id, "call-2");
    }

    #[test]
    fn offline_replay_dispatches_duplicate_once_and_rejects_empty_arguments() {
        use crate::ai::functions::{execute_read_only_tool, ToolCall as DispatchCall};
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        crate::eavto::store::assert_triples(&mut conn, &[crate::eavto::Triple::new(
            "foundation:Person", "rdf:type", crate::eavto::Object::Iri("owl:Thing".to_string()),
        )], "widget-replay").unwrap();
        let call = json!({"type":"function_call", "call_id":"call-1", "name":"describe_individual", "arguments":"{\"iris\":[\"foundation:Person\"],\"individual_iri\":null,\"property_iri\":null,\"snapshot_tx\":null,\"cursor\":null}"});
        let parsed = OpenAIResponsesProvider::parse_completed(&json!({"output":[call.clone(), call]})).unwrap();
        let mut dispatch_count = 0;
        for tool in parsed.tool_calls {
            dispatch_count += 1;
            let result = execute_read_only_tool(&conn, &DispatchCall { name: tool.name, arguments: tool.input });
            assert!(result.success, "{:?}", result.error);
        }
        assert_eq!(dispatch_count, 1);
        let invalid = json!({"output":[{"type":"function_call", "call_id":"bad", "name":"describe_individual", "arguments":""}]});
        let mut invalid_dispatches = 0;
        if let Ok(response) = OpenAIResponsesProvider::parse_completed(&invalid) {
            for _ in response.tool_calls { invalid_dispatches += 1; }
        }
        assert_eq!(invalid_dispatches, 0);
        assert!(OpenAIResponsesProvider::parse_completed(&invalid).unwrap_err().contains("empty arguments"));
    }
}

#[cfg(test)]
mod objective_provider_parity {
    use super::*;
    use crate::ai::objective_context::{assert_parity_payload, parity_fixture};

    #[test]
    fn responses_objective_sequence() {
        let provider = OpenAIResponsesProvider::new("fixture".into(), "fixture".into(), 30);
        crate::ai::objective_context::assert_objective_sequence(|request| {
            serde_json::to_string(&provider.request_body(&request).unwrap()).unwrap()
        });
    }

    #[test]
    fn responses_preserves_objective_context_and_tool_pairs() {
        let provider = OpenAIResponsesProvider::new("fixture".into(), "fixture".into(), 30);
        assert_parity_payload(&provider.request_body(&parity_fixture()).unwrap());
    }
}
