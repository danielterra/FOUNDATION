//! Byte-oriented SSE decoding. Never publish private channels or execute partial calls.
// @story foundation:UserStory_1776021428165
// @ac foundation:AcceptanceCriterion_1798500192066
use super::super::{native_chat::Tool, GenerateResponse, ToolCall, UsageInfo};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default)]
struct Delta {
    id: String,
    name: String,
    arguments: String,
}
#[derive(Clone, Default)]
pub(super) struct Stream {
    buffer: Vec<u8>,
    text: String,
    calls: BTreeMap<usize, Delta>,
    stop: Option<String>,
    usage: Option<UsageInfo>,
    done: bool,
}
// The sampler may constrain its output, but only the caller's original
// declaration defines the allowed choices. The tool still validates its domain.
fn accepts_call(tool: &Tool, name: &str, args: &Value) -> bool {
    if !tool.accepts(name, args) {
        return false;
    }
    let Some(args) = args.as_object() else {
        return false;
    };
    let schema = tool.parameters();
    let closed =
        schema["additionalProperties"] == false && schema.get("patternProperties").is_none();
    args.iter().all(|(field, value)| {
        let Some(spec) = schema["properties"].get(field) else {
            return !closed;
        };
        spec.get("enum").is_none_or(|values| {
            values
                .as_array()
                .is_some_and(|choices| choices.contains(value))
        }) && spec.get("const").is_none_or(|item| item == value)
    })
}

impl Stream {
    pub(super) fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(&str)) -> Result<(), String> {
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() > 4 * 1024 * 1024 {
            return Err("Splash event too large.".into());
        }
        let mut start = 0;
        while let Some(pos) = self.buffer[start..].iter().position(|&v| v == b'\n') {
            let end = start + pos;
            let line = std::str::from_utf8(&self.buffer[start..end])
                .map_err(|_| "Invalid Splash event encoding.")?
                .trim();
            start = end + 1;
            let Some(data) = line.strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if self.done {
                return Err("Data after the end of the Splash stream.".into());
            }
            if data == "[DONE]" {
                self.done = true;
                continue;
            }
            let v: Value = serde_json::from_str(data).map_err(|_| "Invalid Splash event.")?;
            if !v["error"].is_null() {
                return Err("The local model stopped with an error.".into());
            }
            if v["usage"].is_object() {
                let u = &v["usage"];
                let count = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
                self.usage = Some(UsageInfo {
                    input_tokens: count(&u["prompt_tokens"]).ok_or("Missing input token count.")?,
                    output_tokens: count(&u["completion_tokens"])
                        .ok_or("Missing output token count.")?,
                    cache_read_input_tokens: count(&u["prompt_tokens_details"]["cached_tokens"])
                        .unwrap_or_default(),
                    cache_creation_input_tokens: 0,
                });
            }
            let Some(c) = v["choices"].get(0) else {
                continue;
            };
            if self.stop.is_some() {
                return Err("Unexpected additional choice.".into());
            }
            let d = &c["delta"];
            if let Some(piece) = d["content"].as_str().filter(|s| !s.is_empty()) {
                self.text.push_str(piece);
                emit(piece);
            }
            if let Some(calls) = d["tool_calls"].as_array() {
                for call in calls {
                    let index = call["index"]
                        .as_u64()
                        .filter(|&n| n < 128)
                        .ok_or("Invalid tool index.")? as usize;
                    let item = self.calls.entry(index).or_default();
                    item.id.push_str(call["id"].as_str().unwrap_or_default());
                    item.name
                        .push_str(call["function"]["name"].as_str().unwrap_or_default());
                    item.arguments
                        .push_str(call["function"]["arguments"].as_str().unwrap_or_default());
                }
            }
            self.stop = c["finish_reason"].as_str().map(str::to_owned);
        }
        self.buffer.drain(..start);
        Ok(())
    }
    pub(super) fn finish(self, tools: &[Tool]) -> Result<GenerateResponse, String> {
        let stop = self.stop.as_deref();
        if !self.done
            || !self.buffer.iter().all(u8::is_ascii_whitespace)
            || !matches!(
                (stop, self.calls.is_empty()),
                (Some("tool_calls"), false) | (Some("stop"), true)
            )
        {
            return Err("Incomplete local response. No pending tool was executed.".into());
        }
        let mut seen = BTreeSet::new();
        let mut calls = Vec::new();
        for (i, item) in self.calls {
            let input: Value =
                serde_json::from_str(&item.arguments).map_err(|_| "Invalid tool arguments.")?;
            if i != calls.len()
                || item.id.trim().is_empty()
                || !seen.insert(item.id.clone())
                || !input.is_object()
                || !tools.iter().any(|t| accepts_call(t, &item.name, &input))
            {
                return Err("Unexpected local tool or incomplete arguments.".into());
            }
            calls.push(ToolCall {
                id: item.id,
                name: item.name,
                input,
            });
        }
        if calls.is_empty() && self.text.trim().is_empty() {
            return Err("No public response from local model.".into());
        }
        Ok(GenerateResponse {
            content: self.text,
            stop_reason: Some(super::super::local_stop_reason(&calls).to_owned()),
            usage: self.usage,
            tool_calls: calls,
            thinking_blocks: vec![],
            model_used: Some(super::QWEN.into()),
        })
    }
}
