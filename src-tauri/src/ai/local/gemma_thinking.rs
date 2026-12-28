// The Gemma 4 GGUF template's thinking and tool continuation framing.
// The pinned llama_chat_apply_template API only accepts role/text pairs and
// falls back to Gemma's older format, which has neither of these features.
use std::collections::HashMap;
use std::fmt::Write;

use crate::ai::providers::{ContentBlock, MessageContent};
use crate::ai::{ChatMessage, ToolCall};

use super::format_gemma_native_value;

pub(super) const THOUGHT: &str = "<|channel>thought\n";
const RESULT_ROLE: &str = "assistant_tool_result";

#[derive(Clone, Default)]
pub(super) struct CurrentThoughts {
    conversation: String,
    by_call: HashMap<String, String>,
}

impl CurrentThoughts {
    pub(super) fn for_turn(&self, conversation: &str, turn: Option<&Vec<ChatMessage>>) -> Self {
        let mut current = Self {
            conversation: conversation.to_owned(),
            ..Self::default()
        };
        if self.conversation == conversation {
            for message in turn.into_iter().flatten() {
                for block in blocks(message) {
                    if let ContentBlock::ToolUse { id, .. } = block {
                        if let Some(thought) = self.by_call.get(id) {
                            current.by_call.insert(id.clone(), thought.clone());
                        }
                    }
                }
            }
        }
        current
    }

    pub(super) fn get(&self, call_id: &str) -> Option<&str> {
        self.by_call.get(call_id).map(String::as_str)
    }

    pub(super) fn record(&mut self, calls: &[ToolCall], thought: String) {
        if let Some(call) = calls.first().filter(|_| !thought.is_empty()) {
            // All calls in one generation share the same thought. Put it
            // before the first call when rendering the batch.
            self.by_call.insert(call.id.clone(), thought);
        }
    }
}

pub(super) fn blocks(message: &ChatMessage) -> &[ContentBlock] {
    match &message.content {
        MessageContent::ContentBlocks(blocks) => blocks,
        MessageContent::Text(_) => &[],
    }
}

pub(super) fn project_turn<'a>(
    turn: &'a [ChatMessage],
    thoughts: Option<&CurrentThoughts>,
) -> Vec<(&'a ChatMessage, &'static str, String)> {
    let mut calls = HashMap::new();
    let mut projected = Vec::new();
    for message in turn {
        let role = match message.role.as_str() {
            "assistant" => "assistant",
            "user" => "user",
            _ => continue,
        };
        let mut text = String::new();
        let mut result = String::new();
        if let MessageContent::Text(value) = &message.content {
            text = literal(value);
        }
        for block in blocks(message) {
            match block {
                ContentBlock::Text { text: value } => text.push_str(&literal(value)),
                ContentBlock::ToolUse { id, name, input } if role == "assistant" => {
                    if let Some(thought) = thoughts.and_then(|t| t.by_call.get(id)) {
                        text.push_str(thought);
                    }
                    calls.insert(id.as_str(), name.as_str());
                    if name == "speak" && thoughts.is_none() {
                        if let Some(message) =
                            input.get("message").and_then(serde_json::Value::as_str)
                        {
                            text.push_str(&literal(message));
                        }
                        calls.remove(id.as_str());
                        continue;
                    }
                    let _ = write!(
                        text,
                        "<|tool_call>call:{}{}<tool_call|>",
                        literal(name),
                        format_gemma_native_value(&literal_value(input))
                    );
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } if role == "user" => {
                    if let Some(name) = calls.remove(tool_use_id.as_str()) {
                        // Local text inference cannot consume attachments from tool results.
                        // Keep their text blocks, as the non-thinking path does.
                        let content = match content.as_array() {
                            Some(blocks) => serde_json::Value::String(
                                blocks
                                    .iter()
                                    .filter_map(|block| {
                                        block.get("text").and_then(serde_json::Value::as_str)
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            ),
                            None => content.clone(),
                        };
                        let body = if *is_error == Some(true) {
                            serde_json::json!({"error": true, "value": content})
                        } else if content.is_object() {
                            content
                        } else {
                            serde_json::json!({"value": content})
                        };
                        let _ = write!(
                            result,
                            "<|tool_response>response:{}{}<tool_response|>",
                            literal(name),
                            format_gemma_native_value(&literal_value(&body))
                        );
                    }
                }
                _ => {}
            }
        }
        if !result.is_empty() {
            projected.push((message, RESULT_ROLE, result));
        }
        if !text.is_empty() {
            projected.push((message, role, text));
        }
    }
    projected
}

fn literal(text: &str) -> String {
    // These delimiters have special token IDs. Treat sequences embedded in
    // messages or tool values as data, including the native string delimiter.
    const MARKERS: &[&str] = &[
        "<|turn>",
        "<turn|>",
        "<start_of_turn>",
        "<end_of_turn>",
        "<|think|>",
        "<|channel>",
        "<channel|>",
        "<|tool_call>",
        "<tool_call|>",
        "<|tool_response>",
        "<tool_response|>",
        "<|tool>",
        "<tool|>",
        "<|\"|>",
        "<bos>",
        "<eos>",
    ];
    let mut literal = text.to_owned();
    for marker in MARKERS {
        if literal.contains(marker) {
            literal = literal.replace(marker, &format!("\\u003c{}", &marker[1..]));
        }
    }
    literal
}

fn literal_value(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(text) => Value::String(literal(text)),
        Value::Array(items) => Value::Array(items.iter().map(literal_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (literal(key), literal_value(value)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

pub(super) fn render(messages: &[(String, String)]) -> String {
    let mut prompt = String::from("<|turn>system\n<|think|>\n");
    let mut messages = messages.iter().peekable();
    if messages.peek().is_some_and(|(role, _)| role == "system") {
        if let Some((_, instructions)) = messages.next() {
            prompt.push_str(instructions.trim());
        }
    }
    prompt.push_str("<turn|>\n");

    let mut model_open = false;
    for (role, text) in messages {
        if role == "user" {
            if model_open {
                prompt.push_str("<turn|>\n");
                model_open = false;
            }
            prompt.push_str("<|turn>user\n");
            prompt.push_str(text.trim());
            prompt.push_str("<turn|>\n");
        } else {
            if !model_open {
                prompt.push_str("<|turn>model\n");
                model_open = true;
            }
            prompt.push_str(text.trim());
        }
    }
    if model_open && prompt.ends_with("<tool_response|>") {
        prompt.push_str(THOUGHT);
    } else {
        if model_open {
            prompt.push_str("<turn|>\n");
        }
        prompt.push_str("<|turn>model\n");
    }
    prompt
}
