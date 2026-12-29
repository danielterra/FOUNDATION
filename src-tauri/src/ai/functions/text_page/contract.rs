// @solution foundation:Solution_1798562175571
//! Agent arguments for read_property_page. The MCP entry point keeps its
//! separate flat literal API. Old recorded agent calls pass this same parser.
use super::{Result, INVALID_CURSOR};
use serde::Deserialize;
use serde_json::{json, Value};
use std::num::NonZeroUsize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub individual_iri: String,
    pub property_iri: String,
    pub paging: Paging,
    #[serde(rename = "reason")]
    _reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Paging {
    List {
        cursor: Value,
    },
    Text(Text),
    Legacy {
        page: Option<NonZeroUsize>,
        page_size: Option<NonZeroUsize>,
        value_index: Option<usize>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Text {
    pub text_ref: String,
    pub start_line: Option<NonZeroUsize>,
    pub end_line: Option<NonZeroUsize>,
    pub find: Option<String>,
    pub page: Option<NonZeroUsize>,
}

impl Request {
    pub fn parse(args: &Value) -> Result<Self> {
        // Only the legacy flat shape allowed irrelevant keys set to null.
        // An explicit paging object (even an invalid one) never falls back.
        let converted;
        let wire = if args.get("paging").is_some() {
            args
        } else {
            converted = upgrade_flat(args)?;
            &converted
        };
        let request =
            Self::deserialize(wire).map_err(|e| format!("Invalid property paging: {e}"))?;
        if request.individual_iri.trim().is_empty() || request.property_iri.trim().is_empty() {
            return Err("Both individual_iri and property_iri are required.".into());
        }
        match &request.paging {
            Paging::List { cursor } => {
                if cursor["individual_iri"] != request.individual_iri
                    || cursor["property_iri"] != request.property_iri
                    || cursor["snapshot_tx"].as_i64().is_none()
                    || cursor["value_tx"].as_i64().is_none()
                    || !cursor["value_key"].is_string()
                    || !matches!(
                        cursor["object_type"].as_str(),
                        Some("iri" | "blank" | "literal")
                    )
                    || !["language", "datatype"]
                        .iter()
                        .all(|k| cursor.get(k).is_some_and(|v| v.is_null() || v.is_string()))
                    || cursor.as_object().is_none_or(|c| c.len() != 8)
                {
                    return Err(INVALID_CURSOR.into());
                }
            }
            Paging::Text(query) => {
                if query.find.as_ref().is_some_and(|s| {
                    s.trim().is_empty() || s.len() > 128 || s.contains(['\n', '\r'])
                }) {
                    return Err("find must be a single-line term of 1 to 128 bytes.".into());
                }
                if let (Some(start), Some(end)) = (query.start_line, query.end_line) {
                    if start > end {
                        return Err("start_line must not exceed end_line.".into());
                    }
                }
            }
            Paging::Legacy { page_size, .. } => {
                if page_size.is_some_and(|n| n.get() > 2000) {
                    return Err("For legacy literal pages, use page_size from 1 to 2000.".into());
                }
            }
        }
        Ok(request)
    }
}

fn upgrade_flat(args: &Value) -> Result<Value> {
    let mut fields = args
        .as_object()
        .ok_or("Expected property arguments.")?
        .clone();
    let mut out = json!({});
    for key in ["individual_iri", "property_iri", "reason"] {
        if let Some(value) = fields.remove(key) {
            out[key] = value;
        }
    }
    fields.retain(|_, v| !v.is_null());
    if fields.contains_key("mode") {
        return Err("Put mode inside paging.".into());
    }
    let mode = if fields.contains_key("cursor") {
        "list"
    } else if ["text_ref", "find", "start_line", "end_line"]
        .iter()
        .any(|key| fields.contains_key(*key))
    {
        "text"
    } else {
        "legacy"
    };
    fields.insert("mode".into(), json!(mode));
    out["paging"] = Value::Object(fields);
    Ok(out)
}

// @solution foundation:Solution_1798562175571
// The external MCP still uses its original flat ToolTemplate. All agents share
// this closed union. Use a single-value enum instead of a top-level anyOf.
pub(in crate::ai::functions) fn parameter(cursor: Value) -> crate::ai::functions::Parameter {
    let branch = |mode: &str, required: &[&str], mut fields: Value| {
        fields["mode"] = json!({"type":"string","enum":[mode]});
        let mut keys = vec!["mode"];
        keys.extend_from_slice(required);
        json!({"type":"object","additionalProperties":false,"properties":fields,"required":keys})
    };
    let page = json!({"type":"integer","minimum":1,"description":"Page number, starting at 1."});
    crate::ai::functions::Parameter {
        name: "paging".into(),
        param_type: "object".into(),
        required: true,
        description: "Use one mode. Copy cursor or text_ref from the property. For the next text page, keep the other fields unchanged.".into(),
        schema: Some(json!({"anyOf":[
            branch("list", &["cursor"], json!({"cursor":cursor})),
            branch("text", &["text_ref"], json!({
                "text_ref":{"type":"string","description":"Exact text_ref from the preview."},
                "start_line":{"type":"integer","minimum":1,"description":"First line, inclusive."},
                "end_line":{"type":"integer","minimum":1,"description":"Last line, inclusive."},
                "find":{"type":"string","description":"Exact term on one line, up to 128 bytes. Use null to read the text."},
                "page":page
            })),
            branch("legacy", &[], json!({
                "page":page,
                "page_size":{"type":"integer","minimum":1,"maximum":2000,"description":"Characters per page, default 2000."},
                "value_index":{"type":"integer","minimum":0,"description":"Value index, starting at 0."}
            }))
        ]})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::functions::{get_available_tools, get_tool_definitions};
    use crate::commands::chat::loop_tools::{build_conversation_tools, inject_reason_into_schema};

    #[test]
    fn agent_paging_schema_is_strict_in_chat_and_automation_and_external_mcp_stays_flat() {
        fn strict(s: &Value) {
            if let Some(branches) = s["anyOf"].as_array() {
                assert!(s.get("additionalProperties").is_none());
                for branch in branches {
                    strict(branch);
                }
            }
            if let Some(props) = s["properties"].as_object() {
                assert_eq!(s["additionalProperties"], false);
                let required = s["required"].as_array().unwrap();
                assert_eq!(props.len(), required.len());
                for (name, child) in props {
                    assert!(required.contains(&json!(name)));
                    strict(child);
                }
            }
        }
        let mut automation = get_tool_definitions()
            .into_iter()
            .find(|t| t.name == "read_property_page")
            .unwrap()
            .input_schema;
        inject_reason_into_schema(&mut automation);
        let chat = build_conversation_tools()
            .into_iter()
            .find(|t| t.name == "read_property_page")
            .unwrap()
            .input_schema;
        assert_eq!(chat, automation);
        assert_eq!(chat["type"], "object");
        assert!(chat.get("anyOf").is_none());
        assert_eq!(chat["properties"].as_object().unwrap().len(), 4);
        strict(&chat);
        let variants = &chat["properties"]["paging"]["anyOf"];
        assert_eq!(variants.as_array().unwrap().len(), 3);
        for (index, mode, keys) in [
            (0, "list", &["cursor"][..]),
            (
                1,
                "text",
                &["text_ref", "start_line", "end_line", "find", "page"][..],
            ),
            (2, "legacy", &["page", "page_size", "value_index"][..]),
        ] {
            let props = &variants[index]["properties"];
            assert_eq!(props["mode"]["enum"], json!([mode]));
            assert_eq!(props.as_object().unwrap().len(), keys.len() + 1);
            for &k in keys {
                assert!(props.get(k).is_some());
                if !matches!(k, "text_ref" | "cursor") {
                    assert!(props[k]["type"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("null")));
                }
            }
        }
        let external = get_available_tools()
            .into_iter()
            .find(|t| t.name == "read_property_page")
            .unwrap()
            .to_tool_definition()
            .input_schema;
        assert_eq!(
            external["required"],
            json!(["individual_iri", "property_iri"])
        );
        assert_eq!(external["properties"].as_object().unwrap().len(), 5);
        for k in [
            "individual_iri",
            "property_iri",
            "page",
            "page_size",
            "value_index",
        ] {
            assert!(external["properties"].get(k).is_some());
        }
    }

    #[test]
    fn agent_paging_rejects_mixed_modes_before_resolving_any_property() {
        let base = |paging: Value| json!({"individual_iri":"test:i","property_iri":"test:p","paging":paging});
        for invalid in [
            json!(null),
            json!({}),
            json!({"mode":"other"}),
            json!({"mode":"text","text_ref":null}),
            json!({"mode":"list","cursor":null}),
            json!({"mode":"list","cursor":{}}),
            json!({"mode":"text","text_ref":"t","cursor":null}),
            json!({"mode":"legacy","find":"hi"}),
            json!({"mode":"legacy","page":0}),
            json!({"mode":"legacy","value_index":-1}),
            json!({"mode":"legacy","page_size":2001}),
            json!({"mode":"text","text_ref":"t","start_line":3,"end_line":2}),
        ] {
            assert!(Request::parse(&base(invalid.clone())).is_err(), "{invalid}");
        }
        for invalid in [
            json!({"cursor":{},"page_size":5}),
            json!({"text_ref":"a","page_size":5}),
            json!({"cursor":{},"page":1}),
            json!({"paging":{"mode":"text","text_ref":"t"},"value_index":0}),
        ] {
            let mut a = invalid;
            a["individual_iri"] = json!("test:i");
            a["property_iri"] = json!("test:p");
            let message = Request::parse(&a).unwrap_err();
            assert!(
                message.contains("page") || message.contains("value_index"),
                "{message}"
            );
        }
        for mode in [
            json!({"mode":"legacy"}),
            json!({"mode":"legacy","page":null,"page_size":null,"value_index":null}),
            json!({"mode":"text","text_ref":"t"}),
            json!({"mode":"text","text_ref":"t","start_line":null,"end_line":null,"find":null,"page":null}),
        ] {
            let mut a = base(mode);
            assert!(Request::parse(&a).is_ok());
            for k in ["individual_iri", "property_iri"] {
                a[k] = Value::Null;
                assert!(Request::parse(&a).is_err());
                a[k] = json!("test:i");
            }
        }
    }
}
