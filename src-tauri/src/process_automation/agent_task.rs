use tauri::{AppHandle, Emitter, Manager};

use crate::ai::functions::get_tool_definitions;
use crate::ai::providers::{ContentBlock, MessageContent, ToolDefinition};
use crate::ai::ChatMessage;
use crate::owl::{
    get_all_iri_properties, get_iri_property, get_literal_property, replace_all_property_iris,
    replace_all_property_literals, DbExecutor, Individual, Object,
};

use super::agent_runner::resolve_agent_config;
use super::executor::{interpolate_with_db, ExecutionContext};
use super::tool_loop::{run_tool_loop, CompletionToolConfig, ToolLoopConfig};

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputPropertyKind {
    Iri,
    Text,
}

fn output_property_kind(conn: &rusqlite::Connection, property: &str) -> Result<OutputPropertyKind> {
    let types = get_all_iri_properties(conn, property, "rdf:type")
        .map_err(|_| format!("cannot read outputProperty type for {property}"))?;
    match (
        types.iter().any(|iri| iri == "owl:ObjectProperty"),
        types.iter().any(|iri| iri == "owl:DatatypeProperty"),
    ) {
        (true, false) => Ok(OutputPropertyKind::Iri),
        (false, true) => Ok(OutputPropertyKind::Text),
        _ => Err(format!(
            "outputProperty {property} must be exactly one of ObjectProperty or DatatypeProperty"
        )),
    }
}

fn valid_iri(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once(':') else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .enumerate()
            .all(|(index, ch)| ch.is_ascii_alphanumeric() || (index > 0 && matches!(ch, '+' | '-' | '.')))
        && !rest.is_empty()
        && !value.chars().any(char::is_whitespace)
}

fn persist_completion_output(
    conn: &mut rusqlite::Connection,
    control: &str,
    property: &str,
    output_iri: &str,
    output_value: &str,
) -> Result<String> {
    let kind = output_property_kind(conn, property)?;
    match (output_iri.is_empty(), output_value.is_empty(), kind) {
        (false, true, OutputPropertyKind::Iri) if valid_iri(output_iri) => {
            if !matches!(Individual::get(conn, output_iri), Ok(Some(_))) {
                return Err(format!(
                    "outputProperty {property} requires an existing IRI deliverable"
                ));
            }
            crate::owl::with_transaction(conn, |conn| {
                replace_all_property_iris(conn, control, property, &[output_iri], "process_automation")
                    .map_err(|error| error.to_string())
            })
                .map_err(|_| {
                    format!("failed to write outputProperty {property} on {control}")
                })?;
            Ok(output_iri.to_string())
        }
        (true, false, OutputPropertyKind::Text) => {
            crate::owl::with_transaction(conn, |conn| {
                replace_all_property_literals(conn, control, property, &[output_value], "process_automation")
                    .map_err(|error| error.to_string())
            })
                .map_err(|_| {
                    format!("failed to write outputProperty {property} on {control}")
                })?;
            Ok(output_value.to_string())
        }
        (true, true, _) => Err(format!(
            "configured outputProperty {property} has no deliverable"
        )),
        _ => Err(format!(
            "deliverable type does not match configured outputProperty {property}"
        )),
    }
}

fn persist_task_completion(
    conn: &mut rusqlite::Connection,
    control: &str,
    property: &str,
    completion: Option<(&str, &str)>,
) -> Result<String> {
    let Some((output_iri, output_value)) = completion else {
        return Err(format!(
            "AgentTask completed without a typed task_complete deliverable for outputProperty {property} on {control}"
        ));
    };
    persist_completion_output(conn, control, property, output_iri, output_value)
}

pub(super) fn to_storage_blocks(
    content: &MessageContent,
) -> Vec<crate::commands::chat_storage::ContentBlock> {
    use crate::commands::chat_storage::ContentBlock as S;
    use ContentBlock as A;

    let blocks = match content {
        MessageContent::ContentBlocks(b) => b.as_slice(),
        MessageContent::Text(t) => return vec![S::Text { text: t.clone() }],
    };

    blocks
        .iter()
        .filter_map(|b| match b {
            A::Text { text } => Some(S::Text { text: text.clone() }),
            A::ToolUse { id, name, input } => Some(S::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
                reason: None,
            }),
            A::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => Some(S::ToolResult {
                tool_use_id: tool_use_id.clone(),
                content: match content {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                },
                is_error: *is_error,
                duration_ms: None,
            }),
            A::Thinking {
                thinking,
                signature,
            } => Some(S::Thinking {
                thinking: thinking.clone(),
                signature: signature.clone(),
            }),
            A::RedactedThinking { data } => Some(S::RedactedThinking { data: data.clone() }),
            A::Image { .. } | A::Document { .. } => None,
        })
        .collect()
}

// @story foundation:UserStory_1773806491976
// @ac foundation:AcceptanceCriterion_1780672186499
// @ac foundation:AcceptanceCriterion_1780672186645
fn task_complete_tool(output_class: Option<&str>) -> ToolDefinition {
    let (description, output_iri_description) = match output_class {
        Some(class) => (
            format!(
                "Signal explicit completion of this AgentTask. \
                 Use output_iri when the deliverable is an ontology entity (IRI of a {} individual). \
                 Use output_value when the deliverable is textual (a summary, string, or any free-form text). \
                 Pass exactly one of the two; the executor stores it on the configured output property.",
                class
            ),
            format!(
                "The IRI of the {} individual produced by this task (e.g. 'foundation:Task_1234567890'). \
                 Must exist in the ontology before calling this tool. \
                 Use this when the target property is an ObjectProperty (links to an entity). \
                 Use output_value instead when the target property is a DatatypeProperty (stores text).",
                class
            ),
        ),
        None => (
            "Signal explicit completion of this AgentTask. \
             Use output_iri when the deliverable is an ontology entity/IRI (ObjectProperty target). \
             Use output_value when the deliverable is free-form text (DatatypeProperty target, e.g. a summary or description). \
             Pass exactly one of the two; the executor stores it on the configured output property.".to_string(),
            "The single IRI produced by this task (e.g. 'foundation:Foo_123'), forwarded as input to the next step. \
             Use this only when the target property is an ObjectProperty. Use output_value for text deliverables.".to_string(),
        ),
    };
    ToolDefinition {
        name: "task_complete".to_string(),
        description,
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "output_iri": { "type": "string", "description": output_iri_description },
                "output_value": {
                    "type": "string",
                    "description": "The textual deliverable produced by this task (a summary, description, or any string value). Use this when the target output property is a DatatypeProperty. Use output_iri instead when the target property links to an ontology entity."
                },
                "message": { "type": "string", "description": "Optional message summarising the outcome." }
            },
            "required": []
        }),
    }
}

pub async fn create_conversation(
    executor: &DbExecutor,
    origin_iri: &str,
    origin_property: &str,
    task_label: &str,
    agent_iri: Option<&str>,
) -> String {
    // @ac foundation:AcceptanceCriterion_1798544685813
    let conv_iri = format!("foundation:AIConversation_{}", next_conversation_id());
    let conv_label = format!("{} — Execution", task_label);
    let origin = origin_iri.to_string();
    let prop = origin_property.to_string();
    let conv = conv_iri.clone();
    let agent = agent_iri.map(|s| s.to_string());
    executor
        .write(move |conn| {
            let ind = Individual::new(&conv);
            ind.assert(
                conn,
                "foundation:AIConversation",
                &conv_label,
                "smart_toy",
                "process_automation",
            )
            .map_err(|e| e.to_string())?;
            let mut triples = vec![crate::eavto::Triple::new(&conv, &prop, Object::Iri(origin))];
            if let Some(a) = agent {
                triples.push(crate::eavto::Triple::new(
                    &conv,
                    "foundation:handledBy",
                    Object::Iri(a),
                ));
            }
            crate::eavto::store::assert_triples(conn, &triples, "process_automation")
                .map_err(|e| e.to_string())?;
            Ok(conv)
        })
        .await
        .unwrap_or_default()
}

pub async fn persist_messages(
    executor: &DbExecutor,
    conv_iri: &str,
    messages: &[ChatMessage],
    model_identifier: &str,
) {
    for msg in messages {
        let role = msg.role.as_str();
        let model = if role == "assistant" {
            Some(model_identifier)
        } else {
            None
        };
        if let Err(e) = crate::commands::chat_storage::create_message(
            executor,
            conv_iri,
            role,
            to_storage_blocks(&msg.content),
            model,
            None,
            None,
        )
        .await
        {
            crate::commands::log_backend(
                "error",
                &format!("[agent_task] persist_messages failed: {}", e),
            );
        }
    }
}

// @story foundation:UserStory_1773785292797
// @ac foundation:AcceptanceCriterion_1780672049602
// @ac foundation:AcceptanceCriterion_1780672049643
// @ac foundation:AcceptanceCriterion_1780672049680
// @ac foundation:AcceptanceCriterion_1780672049767
pub async fn execute_agent_task(
    app: &AppHandle,
    node_iri: &str,
    ctx: &ExecutionContext,
    step_iri: &str,
    exec_iri: &str,
) -> Result<String> {
    let executor = app.state::<DbExecutor>();

    let (label, instructions, agent_iri, node_scope, output_class, output_property_iri) =
        executor
            .read({
                let node_iri = node_iri.to_string();
                move |conn| {
                    let label = get_literal_property(conn, &node_iri, "rdfs:label")
                        .map_err(|e| e.to_string())?
                        .unwrap_or_else(|| node_iri.clone());

                    let instructions =
                        get_literal_property(conn, &node_iri, "foundation:instructions")
                            .map_err(|e| e.to_string())?
                            .unwrap_or_default();

                    let agent_iri = get_iri_property(conn, &node_iri, "foundation:assignedAgent")
                        .map_err(|e| e.to_string())?
                        .unwrap_or_else(|| "foundation:LocalAIAssistant".to_string());

                    let node_scope = crate::ai::tool_scope::load_scope(conn, &node_iri)?;

                    let output_class = get_iri_property(conn, &node_iri, "foundation:outputClass")
                        .map_err(|e| e.to_string())?;

                    let output_property_iri =
                        get_iri_property(conn, &node_iri, "foundation:outputProperty")
                            .map_err(|e| e.to_string())?;

                    Ok((
                        label,
                        instructions,
                        agent_iri,
                        node_scope,
                        output_class,
                        output_property_iri,
                    ))
                }
            })
            .await?;

    let agent_config = resolve_agent_config(&executor, &agent_iri).await?;

    let resolved_instructions = interpolate_with_db(&instructions, ctx, &executor).await;

    let ctx_section = if ctx.is_empty() {
        String::new()
    } else {
        let ctx_snapshot: Vec<(String, String)> =
            ctx.iter().map(|(k, v)| (k.clone(), v.clone())).collect();

        let entity_blocks = executor
            .read(move |conn| {
                let mut blocks = Vec::new();
                for (key, value) in &ctx_snapshot {
                    if !value.contains(':') || value.contains(' ') {
                        continue;
                    }
                    if let Ok(Some(individual)) = Individual::get(conn, value) {
                        let type_labels: Vec<&str> =
                            individual.types.iter().map(|t| t.label.as_str()).collect();
                        let props: Vec<String> = individual
                            .properties
                            .iter()
                            .filter(|(k, _)| k != "foundation:hasStatus")
                            .map(|(k, v)| {
                                let val = match v {
                                    Object::Iri(s) => s.clone(),
                                    Object::Literal { value, .. } => value.clone(),
                                    Object::Integer(i) => i.to_string(),
                                    Object::Number(n) => n.to_string(),
                                    Object::Boolean(b) => b.to_string(),
                                    Object::DateTime(s) => s.clone(),
                                    Object::Blank(s) => s.clone(),
                                };
                                format!("  {}: {}", k, val)
                            })
                            .collect();
                        let status_iri = individual
                            .properties
                            .iter()
                            .find(|(k, _)| k == "foundation:hasStatus")
                            .and_then(|(_, v)| {
                                if let Object::Iri(s) = v {
                                    Some(s.as_str())
                                } else {
                                    None
                                }
                            });
                        let status_line = status_iri
                            .map(|s| format!("\n  status: {}", s))
                            .unwrap_or_default();
                        let comment_line = individual
                            .comment
                            .as_deref()
                            .map(|c| format!("\n  description: {}", c))
                            .unwrap_or_default();
                        blocks.push(format!(
                            "**{}** = `{}` ({})\n  label: {}{}{}\n{}",
                            key,
                            individual.iri,
                            type_labels.join(", "),
                            individual.label.as_deref().unwrap_or(&individual.iri),
                            status_line,
                            comment_line,
                            props.join("\n")
                        ));
                    } else {
                        blocks.push(format!("**{}** = `{}`", key, value));
                    }
                }
                Ok::<_, String>(blocks)
            })
            .await
            .unwrap_or_default();

        format!("\n\n## Input Data\n{}", entity_blocks.join("\n\n"))
    };

    let current_datetime = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let task_prompt = format!(
        "currentDateTime: {}\n\nYou are executing the automation task: **{}**{}\n\n## Instructions\n{}\n\nComplete this task and respond with the result.",
        current_datetime, label, ctx_section, resolved_instructions
    );

    let effective_scope = agent_config.tool_scope.intersect(&node_scope);
    let mut tools: Vec<ToolDefinition> = get_tool_definitions()
        .into_iter()
        .filter(|tool| effective_scope.allows(&tool.name))
        .collect();
    tools.push(task_complete_tool(output_class.as_deref()));
    for tool in tools.iter_mut() {
        crate::commands::chat::loop_tools::inject_reason_into_schema(&mut tool.input_schema);
    }

    let initial_messages = vec![ChatMessage {
        tool_result_refs: Vec::new(),
        is_context_summary: false,
        is_context_continuation: false,
        role: "user".to_string(),
        content: MessageContent::ContentBlocks(vec![ContentBlock::Text { text: task_prompt }]),
    }];

    let procedure = super::procedures::retrieve(
        &executor, super::procedures::Work::Step { node: node_iri.into(), step: step_iri.into() },
        &agent_iri, &label, &tools,
    ).await;
    let loop_config = ToolLoopConfig {
        procedure,
        budget: agent_config.budget,
        system: Some(agent_config.system_prompt),
        tools,
        max_iterations: 50,
        completion_tool: Some(CompletionToolConfig {
            tool_name: "task_complete".to_string(),
            output_class: output_class.clone(),
        }),
        ..ToolLoopConfig::default()
    };

    let output = run_tool_loop(
        &executor,
        Some(app),
        &agent_config.provider,
        initial_messages,
        loop_config,
    )
    .await?;

    let (persisted_output, output_delivery_error) = if let Some(prop) = output_property_iri.as_deref() {
        let control = ctx.get("self").cloned().ok_or_else(|| {
            format!("AgentTask {} has outputProperty {} but no control instance", node_iri, prop)
        })?;
        let completion = output
            .completion
            .as_ref()
            .map(|completion| (completion.output_iri.clone(), completion.output_value.clone()));
        let control_for_write = control.clone();
        let property_for_write = prop.to_string();
        let delivery_result = executor
            .write(move |conn| {
                persist_task_completion(
                    conn,
                    &control_for_write,
                    &property_for_write,
                    completion
                        .as_ref()
                        .map(|(output_iri, output_value)| (output_iri.as_str(), output_value.as_str())),
                )
            })
            .await;
        match delivery_result {
            Ok(delivery) => (Some(delivery), None),
            Err(error) => {
                crate::commands::log_backend(
                    "error",
                    &format!(
                        "[agent_task] output delivery failed node={} control={} property={}: {}",
                        node_iri, control, prop, error
                    ),
                );
                (None, Some(error))
            }
        }
    } else {
        (None, None)
    };

    let conv_iri = create_conversation(
        &executor,
        step_iri,
        "foundation:generatedByStep",
        &label,
        Some(&agent_iri),
    )
    .await;
    persist_messages(
        &executor,
        &conv_iri,
        &output.messages,
        &agent_config.model_identifier,
    )
    .await;

    app.emit(
        "automation-step-message",
        serde_json::json!({
            "executionIri": exec_iri,
            "stepIri": step_iri,
            "lastText": output.last_text,
        }),
    )
    .ok();

    if let Some(error) = output_delivery_error {
        return Err(error);
    }
    if let Some(delivery) = persisted_output {
        return Ok(delivery);
    }
    match output.completion {
        Some(c) => Ok(if !c.output_iri.is_empty() {
            c.output_iri
        } else if !c.output_value.is_empty() {
            c.output_value
        } else {
            c.message
        }),
        None => Ok(output.last_text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Triple};

    fn seed_property(conn: &mut rusqlite::Connection, property: &str, kind: OutputPropertyKind) {
        let class = match kind {
            OutputPropertyKind::Iri => "owl:ObjectProperty",
            OutputPropertyKind::Text => "owl:DatatypeProperty",
        };
        store::assert_triples(
            conn,
            &[Triple::new(property, "rdf:type", Object::Iri(class.to_string()))],
            "test",
        )
        .unwrap();
    }

    #[test]
    fn fake_task_completion_persists_text_and_iri_to_matching_properties() {
        let mut conn = setup_test_db();
        seed_property(&mut conn, "test:textOutput", OutputPropertyKind::Text);
        seed_property(&mut conn, "test:iriOutput", OutputPropertyKind::Iri);
        store::assert_triples(
            &mut conn,
            &[
                Triple::new("test:deliverable", "rdf:type", Object::Iri("test:Report".into())),
                Triple::new("test:control", "rdf:type", Object::Iri("test:Control".into())),
            ],
            "test",
        )
        .unwrap();

        let completion = |output_iri: &str, output_value: &str| super::super::tool_loop::CompletionResult {
            output_iri: output_iri.into(),
            output_value: output_value.into(),
            message: "completed".into(),
        };
        assert_eq!(
            persist_completion_output(&mut conn, "test:control", "test:textOutput", "", &completion("", "summary").output_value).unwrap(),
            "summary"
        );
        assert_eq!(
            persist_completion_output(&mut conn, "test:control", "test:iriOutput", &completion("test:deliverable", "").output_iri, "").unwrap(),
            "test:deliverable"
        );
        assert_eq!(
            crate::owl::get_literal_property(&conn, "test:control", "test:textOutput").unwrap().as_deref(),
            Some("summary")
        );
        assert_eq!(
            crate::owl::get_iri_property(&conn, "test:control", "test:iriOutput").unwrap().as_deref(),
            Some("test:deliverable")
        );
    }

    #[test]
    fn configured_output_rejects_missing_invalid_and_mismatched_completion() {
        let mut conn = setup_test_db();
        seed_property(&mut conn, "test:textOutput", OutputPropertyKind::Text);
        seed_property(&mut conn, "test:iriOutput", OutputPropertyKind::Iri);
        assert!(persist_completion_output(&mut conn, "test:control", "test:textOutput", "", "").is_err());
        assert!(persist_completion_output(&mut conn, "test:control", "test:textOutput", "bad iri", "").is_err());
        assert!(persist_completion_output(&mut conn, "test:control", "test:textOutput", "", "text").is_ok());
        assert!(persist_completion_output(&mut conn, "test:control", "test:iriOutput", "", "text").is_err());
        assert!(persist_completion_output(&mut conn, "test:control", "test:iriOutput", "bad iri", "").is_err());
    }

    #[test]
    fn missing_completion_fails_without_touching_preexisting_or_concurrent_output() {
        let mut conn = setup_test_db();
        seed_property(&mut conn, "test:textOutput", OutputPropertyKind::Text);
        persist_completion_output(&mut conn, "test:control", "test:textOutput", "", "preexisting").unwrap();
        persist_completion_output(&mut conn, "test:control", "test:textOutput", "", "concurrent").unwrap();

        let error = persist_task_completion(&mut conn, "test:control", "test:textOutput", None)
            .expect_err("a property change cannot substitute for task_complete from this run");
        assert!(error.contains("task_complete") && error.contains("test:textOutput"));
        assert!(!error.contains("concurrent"), "failure must not expose output content");
        assert_eq!(
            crate::owl::get_literal_property(&conn, "test:control", "test:textOutput").unwrap().as_deref(),
            Some("concurrent"),
            "missing completion must leave the concurrent value untouched",
        );
    }

    #[test]
    fn output_persistence_failure_is_propagated() {
        let mut conn = setup_test_db();
        seed_property(&mut conn, "test:textOutput", OutputPropertyKind::Text);
        store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:control",
                "test:textOutput",
                Object::Literal { value: "previous".into(), datatype: Some("xsd:string".into()), language: None },
            )],
            "test",
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_agent_task_output BEFORE INSERT ON triples
             WHEN NEW.subject = 'test:control' AND NEW.predicate = 'test:textOutput'
             BEGIN SELECT RAISE(ABORT, 'synthetic output write failure'); END;",
        )
        .unwrap();
        let error = persist_completion_output(&mut conn, "test:control", "test:textOutput", "", "synthetic")
            .expect_err("the synthetic trigger must reject the new output");
        assert!(error.contains("test:textOutput") && error.contains("test:control"));
        assert!(!error.contains("synthetic"), "failure should not include deliverable content");
        assert_eq!(
            crate::owl::get_literal_property(&conn, "test:control", "test:textOutput").unwrap().as_deref(),
            Some("previous"),
            "the failed replacement must roll back its retraction",
        );

        let mut read_only_conn = setup_test_db();
        seed_property(&mut read_only_conn, "test:textOutput", OutputPropertyKind::Text);
        read_only_conn.execute_batch("PRAGMA query_only = ON").unwrap();
        assert!(persist_completion_output(&mut read_only_conn, "test:control", "test:textOutput", "", "synthetic").is_err());
    }
}

fn next_conversation_id() -> u64 {
    static LAST: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *last = (chrono::Utc::now().timestamp_millis() as u64).max(*last + 1);
    *last
}

#[test]
fn parallel_specialists_receive_distinct_conversations() {
    let runs: Vec<_> = (0..8).map(|_| std::thread::spawn(next_conversation_id)).collect();
    let ids: std::collections::HashSet<_> = runs.into_iter().map(|r| r.join().unwrap()).collect();
    assert_eq!(ids.len(), 8);
}
