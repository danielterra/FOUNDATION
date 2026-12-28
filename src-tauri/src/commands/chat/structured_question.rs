use crate::commands::chat_storage::ContentBlock;
use serde_json::{Map, Value};

const FIELDS: &[&str] = &["question", "type", "options", "reason"];

pub(super) const INVALID_QUESTION: &str =
    "Invalid structured question. Provide a nonempty question, type single, multi or text, and distinct nonempty string options for single or multi. Omit options for text.";

fn unquote(value: &str) -> Option<String> {
    serde_json::from_str::<String>(value).ok()
}

/// Repair one layer of JSON string escaping on recognized fields only.
/// Canonical strings are left intact when the field keys and type are canonical.
pub(super) fn normalize(input: &Value) -> Option<Value> {
    let mut canonical = Map::new();
    let mut escaped = false;
    for (key, value) in input.as_object()? {
        let name = if FIELDS.contains(&key.as_str()) {
            key.clone()
        } else {
            escaped = true;
            unquote(key).filter(|name| FIELDS.contains(&name.as_str()))?
        };
        if canonical.insert(name, value.clone()).is_some() {
            return None;
        }
    }
    if let Some(mode) = canonical.get_mut("type") {
        if let Some(decoded) = mode.as_str().and_then(unquote) {
            escaped = true;
            *mode = Value::String(decoded);
        }
    }
    if escaped {
        for field in ["question", "reason"] {
            if let Some(text) = canonical.get_mut(field) {
                if let Some(decoded) = text.as_str().and_then(unquote) {
                    *text = Value::String(decoded);
                }
            }
        }
        if let Some(options) = canonical.get_mut("options").and_then(Value::as_array_mut) {
            for option in options {
                if let Some(decoded) = option.as_str().and_then(unquote) {
                    *option = Value::String(decoded);
                }
            }
        }
    }
    let value = Value::Object(canonical);
    valid(&value).then_some(value)
}

pub(super) fn valid(input: &Value) -> bool {
    let Some(fields) = input.as_object() else {
        return false;
    };
    if fields.keys().any(|key| !FIELDS.contains(&key.as_str()))
        || input["question"]
            .as_str()
            .is_none_or(|text| text.trim().is_empty())
    {
        return false;
    }

    match input["type"].as_str() {
        Some("text") => input
            .get("options")
            .is_none_or(|options| options.as_array().is_some_and(Vec::is_empty)),
        Some("single" | "multi") => input["options"].as_array().is_some_and(|options| {
            let mut labels = std::collections::HashSet::new();
            !options.is_empty()
                && options.iter().all(|option| {
                    option.as_str().is_some_and(|label| {
                        !label.trim().is_empty() && labels.insert(label.trim())
                    })
                })
        }),
        _ => false,
    }
}

pub(super) fn is_question(block: &ContentBlock) -> bool {
    match block {
        ContentBlock::QuestionOutput { .. } => true,
        ContentBlock::ToolUse { name, input, .. } => name == "ask_question" && valid(input),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repairs_escaped_choice_fields_without_changing_intent() {
        let corrupted = json!({
            "\"question\"": "\"Qual registro deve prevalecer?\"",
            "\"type\"": "\"single\"",
            "\"options\"": ["\"Registro A\"", "\"Registro B\""],
            "\"reason\"": "\"Confirmar antes de alterar\""
        });
        let call = crate::ai::ToolCall {
            id: "test:question".into(),
            name: "ask_question".into(),
            input: corrupted,
        };
        let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
        let [ContentBlock::ToolUse {
            input: canonical,
            reason,
            ..
        }] = blocks.as_slice()
        else {
            panic!("Expected a normalized question");
        };
        assert!(is_question(&blocks[0]));
        assert_eq!(canonical["options"], json!(["Registro A", "Registro B"]));
        assert_eq!(reason.as_deref(), Some("Confirmar antes de alterar"));
        assert!(valid(canonical));
        let original = json!({"question":"Qual rótulo?", "type":"single", "options":["Com \"aspas\"", "\"Literal\""]});
        assert_eq!(normalize(&original), Some(original));
    }

    #[test]
    fn malformed_choice_cannot_become_an_interactive_question() {
        for args in [
            json!({"question":"Confirmar?", "type":"single", "options":["Aceitar", 1]}),
            json!({"question":"Confirmar?", "type":"single", "options":["A", " A "]}),
            json!({"question":"Confirmar?", "type":"multi"}),
            json!({"question":"Confirmar?", "type":"single", "\"type\"":"multi", "options":["A"]}),
        ] {
            assert!(normalize(&args).is_none());
            assert!(!is_question(&ContentBlock::ToolUse {
                id: "test:call".into(),
                name: "ask_question".into(),
                input: args,
                reason: None,
            }));
        }
        assert!(normalize(&json!({"question":"Qual registro?", "type":"text"})).is_some());
    }
}
