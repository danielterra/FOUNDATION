use crate::commands::chat_storage::ContentBlock;
use serde_json::{Map, Value};

const FIELDS: &[&str] = &["question", "type", "options", "reason"];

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
    // Normalize only incoming calls. Legacy null inputs may already have an
    // error result and must not become pending questions when history reloads.
    if canonical.get("type").and_then(Value::as_str) == Some("text")
        && canonical
            .get("options")
            .is_some_and(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
    {
        canonical.remove("options");
    }
    let value = Value::Object(canonical);
    valid(&value).then_some(value)
}

pub(super) fn valid(input: &Value) -> bool {
    validate(input).is_ok()
}

pub(super) fn validate(input: &Value) -> Result<(), &'static str> {
    let fields = input
        .as_object()
        .ok_or("Invalid structured question. Use an object.")?;
    if fields.keys().any(|key| !FIELDS.contains(&key.as_str())) {
        return Err("Invalid structured question. Use only question, type, options and reason.");
    }
    if input["question"]
        .as_str()
        .is_none_or(|text| text.trim().is_empty())
    {
        return Err("Invalid structured question. Provide a nonempty question.");
    }
    match input["type"].as_str() {
        Some("text") => {
            if fields
                .get("options")
                .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
            {
                return Err("Invalid structured question. Use options: null for text.");
            }
        }
        Some("single" | "multi") => {
            let mut labels = std::collections::HashSet::new();
            let choices = input["options"].as_array().is_some_and(|options| {
                !options.is_empty()
                    && options.iter().all(|option| {
                        option.as_str().is_some_and(|label| {
                            !label.trim().is_empty() && labels.insert(label.trim())
                        })
                    })
            });
            if !choices {
                return Err("Invalid structured question. For single or multi, provide a nonempty options array of distinct nonblank strings.");
            }
        }
        _ => return Err("Invalid structured question. Use type single, multi or text."),
    }
    Ok(())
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

    // @solution foundation:Solution_1798560751913
    #[test]
    fn strict_text_contract_has_one_canonical_representation() {
        let tool = crate::commands::chat::loop_tools::build_conversation_tools()
            .into_iter()
            .find(|t| t.name == "ask_question")
            .unwrap();
        let schema = tool.input_schema;
        let options = &schema["properties"]["options"];
        assert_eq!(options["type"], json!(["array", "null"]));
        assert!(schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("options")));
        assert_eq!(schema["additionalProperties"], false);
        for value in [Some(Value::Null), None, Some(json!([]))] {
            let mut input =
                json!({"question":"Qual é o título?", "type":"text", "reason":"Confirmar título"});
            if let Some(value) = value {
                input["options"] = value;
            }
            let call = crate::ai::ToolCall {
                id: "test:q".into(),
                name: "ask_question".into(),
                input,
            };
            let blocks =
                crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
            let [ContentBlock::ToolUse { input, reason, .. }] = blocks.as_slice() else {
                panic!("expected exactly one call")
            };
            assert!(is_question(&blocks[0]), "{input:?}");
            assert_eq!(
                input,
                &json!({"question":"Qual é o título?", "type":"text"})
            );
            assert_eq!(reason.as_deref(), Some("Confirmar título"));
            assert_eq!(normalize(input).as_ref(), Some(input));
        }
        assert!(options["description"].as_str().unwrap().contains("null"));
    }

    #[test]
    fn text_and_choices_reject_bad_options_without_affecting_other_tools() {
        for mode in ["text", "single", "multi", "unsupported"] {
            for options in [
                json!("null"),
                json!(1),
                json!({}),
                json!(true),
                json!([" "]),
                json!(["A", " A "]),
                json!([null]),
            ] {
                let input = json!({"type":mode,"question":"Confirmar?","options":options});
                assert!(normalize(&input).is_none(), "{input:?}");
            }
        }
        assert!(normalize(&json!({"type":"text","question":"Q","options":["A"]})).is_none());
        assert!(normalize(&json!({"type":"text","question":"  ","options":null})).is_none());
        assert!(normalize(&json!({"type":"unsupported","question":"Q","options":null})).is_none());
        for mode in ["single", "multi"] {
            let mut input = json!({"type":mode,"question":"Q"});
            assert!(normalize(&input).is_none());
            for v in [Value::Null, json!([])] {
                input["options"] = v;
                assert!(normalize(&input).is_none());
            }
            input["options"] = json!(["Azul", "Verde"]);
            assert_eq!(normalize(&input).as_ref(), Some(&input));
        }
        for (input, hint) in [
            (
                json!({"question":"Q","type":"text","options":["A"]}),
                "null",
            ),
            (
                json!({"question":"Q","type":"single","options":null}),
                "distinct",
            ),
            (json!({"question":"Q","type":"other"}), "type"),
            (json!({"question":" ","type":"text"}), "nonempty"),
        ] {
            assert!(validate(&input).unwrap_err().contains(hint));
        }
        let data = json!({"type":"text","question":"Q","options":null});
        let other = crate::ai::ToolCall {
            id: "test:other".into(),
            name: "other".into(),
            input: data.clone(),
        };
        let blocks = crate::commands::chat::response_content_to_blocks("", &[other], &[]).unwrap();
        assert!(matches!(&blocks[..],[ContentBlock::ToolUse{input,..}] if *input==data));
        assert!(!is_question(&blocks[0]));
    }

    #[test]
    fn history_distinguishes_pending_answered_and_pre_fix_errors() {
        use crate::eavto::{Object, Triple};
        let mut db = crate::ai::functions::delegation::fixture();
        let conv = "test:conversation";
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let lit = |s: &str, p: &str, v: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: v.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let message = |s: &str, role: &str, block: &str, t| {
            vec![
                iri(s, "rdf:type", "foundation:AIConversationMessage"),
                iri(s, "foundation:partOfConversation", conv),
                lit(s, "foundation:role", role),
                Triple::new(
                    s,
                    "foundation:sentAt",
                    Object::DateTime(
                        chrono::DateTime::from_timestamp_millis(t)
                            .unwrap()
                            .to_rfc3339(),
                    ),
                ),
                iri(s, "foundation:hasContentBlock", block),
            ]
        };
        let page = |db: &crate::owl::Connection| {
            let p = crate::commands::chat::recent_message_page(db, conv, 15).unwrap();
            p["messages"].as_array().unwrap().clone()
        };
        let raw = json!({"question":"Qual título?","type":"text","options":null});
        for (n, old) in [(1, true), (2, false)] {
            let id = format!("q{n}");
            let block = format!("test:call{n}");
            let body = if old {
                raw.clone()
            } else {
                normalize(&raw).expect("incoming text")
            };
            let name = format!("test:msg{n}");
            let mut facts = message(&name, "assistant", &block, 2000 * n);
            facts.extend([
                iri(&block, "rdf:type", "anthropic:ToolUseBlock"),
                lit(&block, "anthropic:toolUseId", &id),
                lit(&block, "anthropic:toolName", "ask_question"),
                lit(&block, "anthropic:toolInput", &body.to_string()),
            ]);
            crate::owl::assert_raw_triples_with_tx(&mut db, &facts, "test").unwrap();
            let pending = |db: &crate::owl::Connection| {
                page(db)
                    .into_iter()
                    .filter(|m| m["type"] == "question" && m["answer"].is_null())
                    .count()
            };
            assert_eq!(pending(&db), usize::from(!old));
            let answer = format!("test:result{n}");
            let reply = format!("test:reply{n}");
            let mut facts = message(&reply, "user", &answer, 2000 * n + 1000);
            facts.extend([
                iri(&answer, "rdf:type", "anthropic:ToolResultBlock"),
                iri(&answer, "anthropic:resultOf", &block),
                lit(
                    &answer,
                    "anthropic:isError",
                    if old { "true" } else { "false" },
                ),
                lit(
                    &answer,
                    "anthropic:resultContent",
                    if old {
                        "Invalid structured question"
                    } else {
                        "Exemplo"
                    },
                ),
            ]);
            crate::owl::assert_raw_triples_with_tx(&mut db, &facts, "test").unwrap();
            assert_eq!(pending(&db), 0);
        }
        let reloaded = page(&db);
        let questions = reloaded
            .iter()
            .filter(|m| m["type"] == "question")
            .collect::<Vec<_>>();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0]["id"], "q2");
        assert_eq!(questions[0]["answer"], "Exemplo");
    }
}
