use crate::ai::providers::{ContentBlock, MessageContent};
use super::native_chat::{escape_content, Message};
use super::gemma_thinking::CurrentThoughts;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Convert the selected complete turns without carrying old reasoning.
pub(super) fn prepare_messages(system: Option<&str>, history: &[crate::ai::ChatMessage], thoughts: Option<&CurrentThoughts>) -> Result<Vec<Message>, String> {
        let mut messages = Vec::new();
        if let Some(system) = system {
            messages.push(json!({"role":"system","content":escape_content(system)}));
        }
        let mut awaiting = BTreeMap::new();
        let mut seen = BTreeSet::new();

        for message in history {
            let role = message.role.as_str();
            if !matches!(role, "system" | "user" | "assistant") {
                return Err("Unsupported role in the structured local exchange.".into());
            }

            let mut text = Vec::new();
            let mut calls = Vec::new();
            match &message.content {
                MessageContent::Text(value) => text.push(value.as_str()),
                MessageContent::ContentBlocks(blocks) => {
                    for block in blocks {
                        match block {
                            ContentBlock::Text { text: value } => {
                                if !awaiting.is_empty() {
                                    return Err("Text interrupted an unfinished tool exchange.".into());
                                }
                                text.push(value);
                            }
                            ContentBlock::ToolUse { id, name, input } if role == "assistant" => {
                                if id.is_empty() || !seen.insert(id.as_str()) || !input.is_object() {
                                    return Err("Invalid tool call in the structured local exchange.".into());
                                }
                                calls.push(json!({
                                    "id":id,
                                    "type":"function",
                                    "function":{"name":name,"arguments":literal_value(input).to_string()}
                                }));
                            }
                            ContentBlock::ToolResult { tool_use_id, content, is_error } if role == "user" => {
                                if !text.is_empty() {
                                    return Err("Text preceded a tool result in the same message.".into());
                                }
                                let tool = awaiting.remove(tool_use_id.as_str())
                                    .ok_or("Tool result does not match a pending call.")?;
                                let value = if let Some(blocks) = content.as_array().filter(|blocks| {
                                    blocks.iter().all(|block| block.get("type").and_then(Value::as_str)
                                        .is_some_and(|kind| matches!(kind, "text" | "image" | "document")))
                                }) {
                                    // Local text inference consumes tool text, not attachment bytes.
                                    Value::String(blocks.iter().filter_map(|block| block["text"].as_str())
                                        .collect::<Vec<_>>().join("\n"))
                                } else {
                                    content.clone()
                                };
                                let body = if *is_error == Some(true) {
                                    literal_value(&json!({"is_error":true,"content":value})).to_string()
                                } else if let Value::String(text) = value {
                                    escape_content(&text)
                                } else {
                                    literal_value(&value).to_string()
                                };
                                messages.push(json!({
                                    "role":"tool","tool_call_id":tool_use_id,"name":tool,"content":body
                                }));
                            }
                            ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {}
                            _ => return Err("A content block is incompatible with the structured local exchange.".into()),
                        }
                    }
                }
            }
            if !text.is_empty() || !calls.is_empty() {
                if !awaiting.is_empty() {
                    return Err("A message interrupted an unfinished tool exchange.".into());
                }
                let content = escape_content(&text.join("\n"));
                if calls.is_empty() {
                    messages.push(json!({"role":role,"content":content}));
                } else {
                    if let MessageContent::ContentBlocks(blocks) = &message.content {
                        awaiting.extend(blocks.iter().filter_map(|block| match block {
                            ContentBlock::ToolUse { id, name, .. } => {
                                Some((id.as_str(), name.as_str()))
                            }
                            _ => None,
                        }));
                    }
                    let reasoning = calls.first().and_then(|call| call["id"].as_str())
                        .and_then(|id| thoughts.and_then(|thoughts| thoughts.get(id)))
                        .map(escape_content);
                    messages.push(json!({"role":role,"content":content,"tool_calls":calls,"reasoning_content":reasoning}));
                }
            }
        }
        if !awaiting.is_empty() {
            return Err("The local request ends with an unfinished tool exchange.".into());
        }
    serde_json::from_value(Value::Array(messages))
        .map_err(|_| "The local request does not match the native chat message contract.".into())
}

fn literal_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(escape_content(text)),
        Value::Array(values) => Value::Array(values.iter().map(literal_value).collect()),
        Value::Object(fields) => Value::Object(fields.iter()
            .map(|(key, value)| (escape_content(key), literal_value(value))).collect()),
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::providers::ToolDefinition;
    use crate::ai::{ChatMessage, GenerateRequest, ThinkingConfig};

    fn synthetic_request() -> GenerateRequest {
        let messages = vec![
            ChatMessage::text("user", "Consulte os esquemas das duas classes."),
            ChatMessage::with_blocks(
                "assistant",
                vec![
                    ContentBlock::Thinking {
                        thinking: "Omit history-only fixture thinking.".into(),
                        signature: "".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "read-a".into(),
                        name: "describe_class".into(),
                        input: json!({"iris":["test:Alpha"],"reason":"Consultar classe A"}),
                    },
                    ContentBlock::ToolUse {
                        id: "read-b".into(),
                        name: "describe_class".into(),
                        input: json!({"iris":["test:Beta"],"reason":"Consultar classe B"}),
                    },
                ],
            ),
            ChatMessage::with_blocks(
                "user",
                vec![
                    ContentBlock::ToolResult {
                        tool_use_id: "read-b".into(),
                        content: json!({"state":"beta-unavailable"}),
                        is_error: Some(true),
                    },
                    ContentBlock::ToolResult {
                        tool_use_id: "read-a".into(),
                        content: json!("alpha-value-718"),
                        is_error: None,
                    },
                ],
            ),
        ];
        GenerateRequest {
            messages,
            max_tokens: Some(128),
            temperature: None,
            system: Some("Consulte apenas as ferramentas declaradas.".into()),
            blackboard_context: Some("Fixture de contexto opcional".into()),
            tools: Some(vec![ToolDefinition {
                name: "describe_class".into(),
                description: "Consulta o esquema.".into(),
                input_schema: json!({"type":"object","properties":{"iris":{"type":"array","items":{"type":"string"}},"reason":{"type":"string"}},"required":["iris","reason"]}),
            }]),
            supports_web_tools: false,
            thinking: Some(ThinkingConfig::Adaptive),
            tool_choice: None,
        }
    }

    #[test]
    fn projects_real_provider_request_with_typed_calls_and_ordered_results() {
        let request = synthetic_request();
        let messages = prepare_messages(request.system.as_deref(), &request.messages, None).unwrap();
        let prepared = json!({"messages":messages});
        assert_eq!(prepared["messages"][2]["tool_calls"][0]["id"], "read-a");
        let input: Value = serde_json::from_str(
            prepared["messages"][2]["tool_calls"][1]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(input["iris"], json!(["test:Beta"]));
        assert_eq!(prepared["messages"][3]["tool_call_id"], "read-b");
        assert_eq!(prepared["messages"][3]["name"], "describe_class");
        assert!(prepared["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("\"is_error\":true"));
        assert_eq!(prepared["messages"][4]["tool_call_id"], "read-a");
        assert_eq!(prepared["messages"][4]["content"], "alpha-value-718");
        let wire = serde_json::to_string(&prepared).unwrap();
        assert!(!wire.contains("Omit history-only"));
        if let Some(output) = std::env::var_os("FOUNDATION_PROTOCOL_EXCHANGE_QA") {
            std::fs::write(output, wire).unwrap();
        }
    }

    #[test]
    fn rejects_broken_correlation_before_rendering() {
        let mut request = synthetic_request();
        request.messages.pop();
        assert!(prepare_messages(request.system.as_deref(), &request.messages, None).is_err());
        request.messages.push(ChatMessage::with_blocks(
            "user",
            vec![ContentBlock::ToolResult {
                tool_use_id: "unknown".into(),
                content: json!("a"),
                is_error: None,
            }],
        ));
        assert!(prepare_messages(request.system.as_deref(), &request.messages, None).is_err());
    }
}
