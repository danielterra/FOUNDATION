//! A temporary view of a committed, projected describe_individual response.
//! Only the delegated request copy uses this form. The stored result keeps
//! every fact and remains the source for read_property_page.
// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381157
use crate::ai::{
    providers::{ContentBlock, MessageContent, ToolDefinition},
    ChatMessage,
};
use crate::process_automation::task_manager::delegated_report::Assignment;

use serde_json::{json, Value};
use std::collections::BTreeMap;

fn projected_input<'a>(
    messages: &'a [ChatMessage],
    pos: usize,
    id: &str,
) -> Option<(&'a str, &'a Value)> {
    let reference = crate::ai::local::verified_read(messages, pos, id)?;
    let args = messages[..pos].iter().rev().find_map(|msg| {
        let MessageContent::ContentBlocks(blocks) = &msg.content else {
            return None;
        };
        blocks.iter().find_map(|b| match b {
            ContentBlock::ToolUse {
                id: call,
                name,
                input,
            } if call == id && name == "describe_individual" => Some(input),
            _ => None,
        })
    })?;
    (!args["property_iris"].as_array()?.is_empty()).then_some((reference, args))
}

/// Credit only the last batch, after projection and context admission.
/// A reference to a saved result does not expose the rows themselves.
pub(super) fn observe_admitted(job: &mut Assignment, messages: &[ChatMessage]) {
    if !job.has_open_page() {
        return;
    }
    let Some(last) = messages.last() else { return };
    let MessageContent::ContentBlocks(parts) = &last.content else {
        return;
    };
    for block in parts {
        let ContentBlock::ToolResult {
            tool_use_id,
            content: Value::String(raw),
            is_error: Some(false),
        } = block
        else {
            continue;
        };
        let Some((_, args)) = projected_input(messages, messages.len() - 1, tool_use_id) else {
            continue;
        };
        let Ok(rows) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        job.delivered_projection(
            args,
            &crate::ai::functions::ToolResult {
                success: true,
                result: Some(rows),
                error: None,
                concept: None,
            },
        );
    }
}

/// Use only this request copy. Recovery and replay still see the committed
/// rows; an unpaired call or missing reference never enables a page hint.
pub(super) fn prepare(
    job: &mut Assignment,
    messages: &mut [ChatMessage],
    tools: &[ToolDefinition],
    locked: usize,
) {
    if !["describe_individual", "read_property_page"]
        .iter()
        .all(|name| tools.iter().any(|t| t.name == *name))
    {
        return;
    }
    for pos in locked..messages.len() {
        if messages[pos].tool_result_refs.is_empty() {
            continue;
        }
        let MessageContent::ContentBlocks(parts) = &messages[pos].content else {
            continue;
        };
        let mut views = Vec::new();
        for (index, part) in parts.iter().enumerate() {
            let ContentBlock::ToolResult {
                tool_use_id,
                content: Value::String(raw),
                is_error: Some(false),
            } = part
            else {
                continue;
            };
            if raw.len() <= 2000 {
                continue;
            }
            let Some((reference, input)) = projected_input(messages, pos, tool_use_id) else {
                continue;
            };
            job.remember_read(reference, input, raw.chars().count() as u64);
            if let Some(view) = compact_projected_rows(raw, reference) {
                views.push((index, view));
            }
        }
        if let MessageContent::ContentBlocks(parts) = &mut messages[pos].content {
            for (index, view) in views {
                if let ContentBlock::ToolResult { content, .. } = &mut parts[index] {
                    *content = Value::String(view);
                }
            }
        }
    }
}

pub(super) fn compact_projected_rows(content: &str, reference: &str) -> Option<String> {
    let (stamp, index) = reference
        .strip_prefix("anthropic:ToolResultBlock_")?
        .split_once('_')?;
    if [stamp, index]
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let mut view: Value = serde_json::from_str(content).ok()?;
    // Inputs come from serde_json. Decline ambiguous re-encodings, including
    // duplicate keys and numbers that would change on a second serialization.
    if serde_json::to_string(&view).ok()? != content
        || view
            .as_object()?
            .keys()
            .any(|k| !matches!(k.as_str(), "individuals" | "shared_metadata"))
    {
        return None;
    }
    let shared = match view.get("shared_metadata") {
        Some(v) => v.as_array()?.len(),
        None => 0,
    };
    let rows = view.get_mut("individuals")?.as_array_mut()?;
    if rows.len() < 2 {
        return None;
    }
    let mut columns = Vec::new();
    let mut index = BTreeMap::new();
    for row in rows {
        let iri = row["iri"].as_str()?.to_owned();
        if !iri.contains(':') || row.get("error").is_some() || row["found"] == false {
            return None;
        }
        if let Some(refs) = row.get("metadata_refs") {
            for key in refs.as_array()? {
                if key.as_u64()? >= shared as u64 {
                    return None;
                }
            }
        }
        for field in row.get_mut("properties")?.as_array_mut()? {
            let Some((column, values)) = complete_field(&iri, field)? else {
                continue;
            };
            let id = *index.entry(column.to_string()).or_insert_with(|| {
                columns.push(column);
                columns.len() - 1
            });
            *field = json!({"column":id,"values":values});
        }
    }
    if columns.is_empty() {
        return None;
    }
    view["columns"] = Value::Array(columns);
    view["format"] = json!(concat!(
        "Projected rows only. For {column:n,values:[...]}, use columns[n] (0-based) ",
        "and apply its value_type to each value. These cells omit repeated page metadata. ",
        "Other fields keep their pagination. Do not treat missing fields as zero. ",
        "Use these rows directly. Only page the original if a needed detail is unavailable."
    ));
    view["read_property_page"] = json!({
        "individual_iri":reference,"property_iri":"anthropic:resultContent",
        "paging":{"mode":"legacy","page":1,"page_size":2000,"value_index":0}
    });
    let compact = serde_json::to_string(&view).ok()?;
    (compact.len() < content.len()).then_some(compact)
}

// None rejects an inconsistent result. Some(None) retains a valid but
// uncompressed field, e.g. a text preview or a list with its own cursor.
fn complete_field(subject: &str, field: &Value) -> Option<Option<(Value, Vec<Value>)>> {
    let property = field["property"].as_str()?;
    let page = field.get("pagination")?;
    let snapshot = page["snapshot_tx"].as_i64()?;
    let values = field["values"].as_array()?;
    if snapshot <= 0 || page["loaded"].as_u64()? != values.len() as u64 {
        return None;
    }
    let cursor = page.get("cursor")?;
    if page["has_more"].as_bool()? {
        // Only pass through a cursor issued for this field and snapshot.
        // The read tool verifies the opaque key and permissions on use.
        let hash = cursor["value_key"].as_str()?.strip_prefix("p1:")?;
        let valid = cursor.as_object()?.len() == 8
            && cursor["individual_iri"] == subject
            && cursor["property_iri"] == property
            && cursor["snapshot_tx"] == snapshot
            && (1..=snapshot).contains(&cursor["value_tx"].as_i64()?)
            && matches!(
                cursor["object_type"].as_str(),
                Some("iri" | "blank" | "literal")
            )
            && ["language", "datatype"]
                .iter()
                .all(|k| cursor.get(k).is_some_and(|v| v.is_null() || v.is_string()))
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit());
        return valid.then_some(None);
    }
    if !cursor.is_null() {
        return None;
    }
    if values.is_empty()
        || field["redacted"] == true
        || field["isSecret"] == true
        || page.as_object()?.len() != 5
        || !page.get("total")?.is_null()
    {
        return Some(None);
    }
    let mut column = field.as_object()?.clone();
    if column.contains_key("value_type") || column.contains_key("snapshot_tx") {
        return None;
    }
    column.remove("pagination");
    column.remove("values");
    let mut scalars = Vec::with_capacity(values.len());
    for item in values {
        let mut shape = item.as_object()?.clone();
        if shape
            .keys()
            .any(|k| !matches!(k.as_str(), "kind" | "value" | "datatype" | "language"))
        {
            return Some(None);
        }
        let value = shape.remove("value")?;
        match item["kind"].as_str()? {
            "literal" if value.is_string() || value.is_number() || value.is_boolean() => {}
            "iri" | "blank" if value.is_string() => {}
            _ => return None,
        }
        let shape = Value::Object(shape);
        if let Some(first) = column.get("value_type") {
            if first != &shape {
                return Some(None);
            }
        } else {
            column.insert("value_type".into(), shape);
        }
        scalars.push(value);
    }
    column.insert("snapshot_tx".into(), json!(snapshot));
    Some(Some((Value::Object(column), scalars)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REF: &str = "anthropic:ToolResultBlock_123456789_0";

    fn batch() -> Value {
        let rows = (0..26).map(|i| {
            let field = |name: &str, kind: &str, value: Value| {
                let value = if kind == "iri" {
                    json!({"kind":"iri","value":value})
                } else {
                    json!({"kind":"literal","datatype":kind,"language":null,"value":value})
                };
                json!({
                    "property":name,"propertyType":if kind == "iri" {"reference"} else {"value"},
                    "values":[value],
                    "pagination":{"loaded":1,"total":null,"snapshot_tx":721,"has_more":false,"cursor":null}
                })
            };
            let mut row = json!({
                "iri":format!("test:Item_{i}"),"label":format!("Record {i}"),"isSystemLocked":i==1,
                "types":[{"iri":"test:Item","label":"Item"}],"metadata_refs":[i%2],
                "omitted_property_iris":["test:other"],"omitted_metadata":["backlinks"],"has_more":true,
                "properties":[
                    field("test:amount","xsd:decimal",json!(i)),
                    field("test:flag","xsd:boolean",json!(i%2==1)),
                    field("test:peer","iri",json!(format!("test:Peer_{i}"))),
                    field("test:code","xsd:string",json!("000123.000000000000000001")),
                    field("test:label","xsd:string",json!(format!("Medição {i}"))),
                    field("test:tag","xsd:string",json!("A"))
                ]
            });
            row["properties"][0]["unit"] = json!(if i == 1 {"unit:Meter"} else {"unit:Second"});
            row["properties"][0]["aiBehaviorRules"] = json!("Do not estimate a missing reading.");
            row["properties"][5]["values"].as_array_mut().unwrap().push(
                json!({"kind":"literal","value":"B","datatype":"xsd:string","language":null})
            );
            row["properties"][5]["pagination"]["loaded"] = json!(2);
            if i == 2 {
                row["properties"].as_array_mut().unwrap().remove(0);
                row["unavailable_property_iris"] = json!(["test:amount"]);
            }
            row
        }).collect::<Vec<_>>();
        json!({"individuals":rows,"shared_metadata":[
            {"classAiBehaviorRules":["Read only"],"requiredFields":["test:tag"]},
            {"allowedStatuses":[{"iri":"test:Open","label":"Open"}]}
        ]})
    }

    #[test]
    fn request_projection_requires_verified_persistence_and_available_tools() {
        let source = batch().to_string();
        let mut r = ChatMessage::with_blocks(
            "user",
            vec![ContentBlock::ToolResult {
                tool_use_id: "read".into(),
                content: json!(source),
                is_error: Some(false),
            }],
        );
        r.tool_result_refs.push(("read".into(), REF.into()));
        let messages = vec![
            ChatMessage::with_blocks(
                "assistant",
                vec![ContentBlock::ToolUse {
                    id: "read".into(),
                    name: "describe_individual".into(),
                    input: json!({"iris":["test:a","test:b"],"property_iris":["test:key"]}),
                }],
            ),
            r,
        ];
        let data = |ms: &[ChatMessage]| -> String {
            let MessageContent::ContentBlocks(parts) = &ms[1].content else {
                panic!()
            };
            let ContentBlock::ToolResult { content, .. } = &parts[0] else {
                panic!()
            };
            content.as_str().unwrap().to_owned()
        };
        let mut job = Assignment::new("test:job", 1, "test:agent");
        let tools = crate::ai::functions::get_tool_definitions();
        let mut copy = messages.clone();
        prepare(&mut job, &mut copy, &[], 0);
        assert_eq!(data(&copy), source);
        prepare(&mut job, &mut copy, &tools, 0);
        assert_eq!(data(&copy), compact_projected_rows(&source, REF).unwrap());
        assert_eq!(data(&messages), source);
        for duplicate in [false, true] {
            let mut invalid = messages.clone();
            if duplicate {
                invalid[1]
                    .tool_result_refs
                    .push(("read".into(), REF.into()));
            } else {
                invalid[1].tool_result_refs.clear();
            }
            prepare(&mut job, &mut invalid, &tools, 0);
            assert_eq!(data(&invalid), source);
        }
    }

    #[test]
    fn projected_rows_preserve_exact_facts_and_scope_for_26_by_6() {
        let original = batch();
        let source = original.to_string();
        let compact = compact_projected_rows(&source, REF).unwrap();
        eprintln!(
            "projected rows (bytes): {} -> {}",
            source.len(),
            compact.len()
        );
        assert!(compact.len() * 2 < source.len());
        let mut view: Value = serde_json::from_str(&compact).unwrap();
        assert_eq!(
            view["read_property_page"],
            json!({
                "individual_iri":REF,"property_iri":"anthropic:resultContent",
                "paging":{"mode":"legacy","page":1,"page_size":2000,"value_index":0}
            })
        );
        let columns = view["columns"].take();
        let rows = view["individuals"].as_array_mut().unwrap();
        assert_eq!(rows[0]["properties"][0]["values"], json!([0]));
        assert_eq!(rows[0]["properties"][1]["values"], json!([false]));
        assert_eq!(rows[2]["unavailable_property_iris"], json!(["test:amount"]));
        for row in rows {
            for cell in row["properties"].as_array_mut().unwrap() {
                let mut field = columns[cell["column"].as_u64().unwrap() as usize].clone();
                let shape = field.as_object_mut().unwrap().remove("value_type").unwrap();
                let values = cell["values"].as_array().unwrap();
                field["values"] = Value::Array(
                    values
                        .iter()
                        .map(|v| {
                            let mut typed = shape.clone();
                            typed["value"] = v.clone();
                            typed
                        })
                        .collect(),
                );
                let snapshot = field
                    .as_object_mut()
                    .unwrap()
                    .remove("snapshot_tx")
                    .unwrap();
                field["pagination"] = json!({"loaded":values.len(),"total":null,
                    "snapshot_tx":snapshot,"has_more":false,"cursor":null});
                *cell = field;
            }
        }
        assert_eq!(view["individuals"], original["individuals"]);
        assert_eq!(view["shared_metadata"], original["shared_metadata"]);
        assert!(compact_projected_rows(&compact, REF).is_none());
    }

    #[test]
    fn projected_rows_keep_list_cursors_text_previews_and_redaction_separate() {
        let mut raw = batch();
        let props = &mut raw["individuals"][0]["properties"];
        props[2]["values"] = json!([
            {"kind":"iri","value":"test:A"},{"kind":"iri","value":"test:B"},
            {"kind":"iri","value":"test:C"},{"kind":"iri","value":"test:D"},
            {"kind":"iri","value":"test:E"}
        ]);
        props[2]["pagination"] = json!({"loaded":5,"total":null,"snapshot_tx":721,"has_more":true,
            "cursor":{"individual_iri":"test:Item_0","property_iri":"test:peer","snapshot_tx":721,
                "value_key":format!("p1:{}","a".repeat(64)),"value_tx":720,"object_type":"iri",
                "language":null,"datatype":null}});
        props[3]["values"][0] = json!({"kind":"literal","datatype":"xsd:string","language":null,
            "value":"a".repeat(256),"text_ref":format!("t1:721:{}","b".repeat(64)),
            "snapshot_tx":721,"total_chars":56789,"total_bytes":56789,"total_lines":9,"has_more":true});
        props[4]["values"] = json!([]);
        props[4]["pagination"]["loaded"] = json!(0);
        props[4]["isSecret"] = json!(true);
        props[4]["redacted"] = json!(true);
        let view: Value =
            serde_json::from_str(&compact_projected_rows(&raw.to_string(), REF).unwrap()).unwrap();
        for i in 2..=4 {
            assert_eq!(
                view["individuals"][0]["properties"][i],
                raw["individuals"][0]["properties"][i]
            );
        }
        raw["individuals"][0]["properties"][2]["pagination"]["cursor"]["snapshot_tx"] = json!(722);
        assert!(compact_projected_rows(&raw.to_string(), REF).is_none());
    }

    #[test]
    fn projected_rows_leave_untrusted_or_unprofitable_results_untouched() {
        let mut raw = batch();
        assert!(compact_projected_rows("not JSON", REF).is_none());
        assert!(compact_projected_rows(&raw.to_string(), "test:untrusted").is_none());
        let row = &raw["individuals"][0];
        let tiny = json!({"individuals":[
            {"iri":"test:small","properties":[row["properties"][1]]},
            {"iri":"test:other","properties":[]}
        ]});
        assert!(compact_projected_rows(&tiny.to_string(), REF).is_none());
        raw["individuals"][0]["properties"][0]["pagination"]["loaded"] = json!(4);
        assert!(compact_projected_rows(&raw.to_string(), REF).is_none());
    }

    #[test]
    fn projected_rows_still_page_the_original_block_if_over_budget() {
        use crate::ai::{
            context_budget::{admit, Budget},
            openai_responses::OpenAIResponsesProvider,
            providers::ContentBlock,
            AiProvider, ChatMessage, GenerateRequest,
        };
        let provider = AiProvider::OpenAIResponses(OpenAIResponsesProvider::new(
            String::new(),
            "fixture".into(),
            5,
        ));
        let raw = batch();
        let ids: Vec<_> = raw["individuals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| &item["iri"])
            .collect();
        let fields: Vec<_> = raw["individuals"][0]["properties"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["property"])
            .collect();
        let compact = compact_projected_rows(&raw.to_string(), REF).unwrap();
        let mut result = ChatMessage::with_blocks(
            "user",
            vec![ContentBlock::ToolResult {
                tool_use_id: "read".into(),
                content: json!(compact),
                is_error: Some(false),
            }],
        );
        result.tool_result_refs.push(("read".into(), REF.into()));
        let mut request = GenerateRequest {
            messages: vec![
                ChatMessage::text("user", "Read the sample"),
                ChatMessage::with_blocks(
                    "assistant",
                    vec![ContentBlock::ToolUse {
                        id: "read".into(),
                        name: "describe_individual".into(),
                        input: json!({"iris":ids,"property_iris":fields}),
                    }],
                ),
                result,
            ],
            tools: Some(
                crate::ai::functions::get_tool_definitions()
                    .into_iter()
                    .filter(|tool| {
                        matches!(
                            tool.name.as_str(),
                            "read_property_page" | "describe_individual"
                        )
                    })
                    .collect(),
            ),
            system: None,
            blackboard_context: None,
            thinking: None,
            temperature: None,
            max_tokens: Some(512),
            supports_web_tools: false,
            tool_choice: None,
        };
        let budget = Budget {
            preference: Some(2000),
            ..Default::default()
        };
        let report = admit(&provider, &mut request, budget, false).unwrap();
        assert_eq!(report.pages, 1);
        let wire = serde_json::to_string(&request.messages[2].content).unwrap();
        assert!(wire.contains(REF) && wire.contains("anthropic:resultContent"));
        assert!(wire.contains("sample_iris") && wire.contains("test:Item_0"));
        assert!(!wire.contains("000123.000000000000000001"));
    }
}
