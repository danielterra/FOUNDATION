use super::{batch, individual, ToolResult};
use crate::ai::providers::ToolDefinition;
use crate::commands::chat::{focus, focus_identity::primary_objective};
use crate::owl::{get_iri_property, is_instance_of, Connection};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798424593827
pub(crate) fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "delegate_task".into(),
        description: "Delegate the requested work to a specialist and return the Task. Preserve every requirement. Foundation links the conversation and returns the result.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "agent_iri": {"type": "string", "description": "IRI or unique exact label of the selected active SoftwareAgent."},
                "objective_iri": {"type": ["string", "null"], "description": "IRI of an Objective in the turn selection. Omit only when exactly one Objective is selected."},
                "instruction": {"type": "string", "description": "Complete requirements, target and constraints for the specialist."},
                "expected_result": {"type": "string", "description": "Observable deliverable and acceptance conditions."}
            },
            "required": ["agent_iri", "instruction", "expected_result"]
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delegation {
    agent_iri: String,
    objective_iri: Option<String>,
    instruction: String,
    expected_result: String,
}

fn failure(error: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        result: None,
        error: Some(error.into()),
        concept: None,
    }
}

fn asserted_iri(result: ToolResult) -> Result<String, String> {
    if !result.success {
        return Err(result
            .error
            .unwrap_or_else(|| "Could not create delegation record".into()));
    }
    result
        .result
        .and_then(|value| value["iri"].as_str().map(str::to_owned))
        .ok_or_else(|| "No IRI returned for delegation record".into())
}

fn resolve_specialist(conn: &Connection, reference: &str, sender: &str) -> Result<String, String> {
    let is_active = |iri: &str| -> Result<bool, String> {
        get_iri_property(conn, iri, "foundation:hasStatus")
            .map(|status| status.as_deref() == Some("foundation:Status_1773183515321"))
            .map_err(|error| error.to_string())
    };
    if is_instance_of(conn, reference, "foundation:SoftwareAgent") {
        if reference != sender && is_active(reference)? {
            return Ok(reference.to_owned());
        }
        return Err("Choose a different active SoftwareAgent to delegate this task.".into());
    }
    let candidates =
        crate::eavto::query::get_by_predicate_object(conn, "rdf:type", "foundation:SoftwareAgent")
            .map_err(|error| error.to_string())?;
    let mut matches = std::collections::BTreeSet::new();
    for triple in candidates.triples {
        let iri = triple.subject;
        let label = crate::owl::get_literal_property(conn, &iri, "rdfs:label")
            .map_err(|error| error.to_string())?;
        if iri != sender && label.as_deref() == Some(reference) && is_active(&iri)? {
            matches.insert(iri);
        }
    }
    if matches.len() == 1 {
        return Ok(matches.into_iter().next().unwrap());
    }
    Err("Use the IRI or a unique exact label of a different active SoftwareAgent.".into())
}

pub(crate) fn create(
    conn: &mut Connection,
    conversation: &str,
    assistant_message: &str,
    user_message: &str,
    input: &Value,
    app: Option<&tauri::AppHandle>,
) -> ToolResult {
    let request: Delegation = match serde_json::from_value(input.clone()) {
        Ok(request) => request,
        Err(error) => return failure(format!("Invalid delegation arguments: {error}")),
    };
    let instruction = request.instruction.trim();
    let expected = request.expected_result.trim();
    if instruction.is_empty() || expected.is_empty() {
        return failure("Delegation requires an instruction and an expected result.");
    }

    // Use the same batch path as assert_individual so queued ontology events,
    // recalculation and Task scheduling observe only the committed transaction.
    batch::run_atomic(conn, &json!([null]), app, |conn, _| {
        let result = (|| -> Result<Value, String> {
            let mut state = focus::load(conn, conversation)?;
            for message in [assistant_message, user_message] {
                let owner = get_iri_property(conn, message, "foundation:partOfConversation")
                    .map_err(|error| error.to_string())?;
                if owner.as_deref() != Some(conversation) {
                    return Err("Delegation message does not belong to the conversation.".into());
                }
            }
            let sender = get_iri_property(conn, conversation, "foundation:handledBy")
                .map_err(|error| error.to_string())?
                .ok_or("Conversation has no agent.")?;
            if !crate::ai::tool_scope::load_scope(conn, &sender)?.chat_allows("delegate_task") {
                return Err("Delegation is unavailable in this scope.".into());
            }
            let agent = resolve_specialist(conn, request.agent_iri.trim(), &sender)?;
            let origin = focus::DelegationOrigin::load(conn, user_message)?;
            let ids = state.validate_ids(state.links.get(user_message).map(Vec::as_slice).unwrap_or_default())?;
            let objective = primary_objective(&ids, request.objective_iri.as_deref())?.to_owned();
            if !is_instance_of(conn, &objective, "foundation:Objective") {
                return Err("The selected Objective is no longer available.".into());
            }
            let key_for = |objective: Option<&str>| {
                let identity = json!([user_message, agent, objective, instruction, expected]);
                hex::encode(Sha256::digest(identity.to_string().as_bytes()))
            };
            // Legacy requests hashed null for implicit selection. Check the old
            // key before creating a task, without relinking any historical task.
            let key = key_for(Some(&objective));
            let legacy_key = key_for(None);
            if let Some(task) = state.delegation_requests.get(&key)
                .or_else(|| state.delegation_requests.get(&legacy_key)).cloned()
            {
                let previous = get_iri_property(conn, &task, "foundation:taskObjective")
                    .map_err(|error| error.to_string())?;
                let task_conversation = get_iri_property(conn, &task, "foundation:delegatedFromConversation")
                    .map_err(|error| error.to_string())?;
                if previous.as_deref() != Some(objective.as_str())
                    || task_conversation.as_deref() != Some(conversation)
                    || state.task_origins.get(&task) != Some(&ids)
                    || state.delegation_origins.get(&task).is_some_and(|previous| previous != &origin)
                {
                    return Err("This request has a prior task with a different Objective selection or origin. Review the existing task before delegating again.".into());
                }
                return Ok(json!({"iri":task,"objective_iri":objective,"reused":true}));
            }
            let title: String = expected.lines().next().unwrap_or(expected).chars().take(96).collect();
            let task = asserted_iri(individual::assert_individual_one(
                conn,
                &json!({
                    "class_iri":"foundation:Task","label":title,
                    "comment":format!("{instruction}\n\nExpected result\n{expected}"),
                    "properties":[
                        {"property_iri":"foundation:assignee","values":[agent]},
                        {"property_iri":"foundation:taskObjective","values":[&objective]},
                        {"property_iri":"foundation:delegatedFromConversation","values":[conversation]},
                        {"property_iri":"foundation:hasStatus","values":["foundation:InProgress"]},
                    ],
                }),
            ))?;
            state.delegation_origins.insert(task.clone(), origin);
            state.task_origins.insert(task.clone(), ids.clone());
            state.delegation_requests.insert(key.clone(), task.clone());
            focus::save(conn, conversation, &state)?;
            Ok(json!({"iri":task,"objective_iri":objective,"focus_ids":ids,"reused":false}))
        })();
        match result {
            Ok(value) => ToolResult {
                success: true,
                result: Some(value),
                error: None,
                concept: None,
            },
            Err(error) => failure(error),
        }
    })
}

#[cfg(test)]
pub(crate) fn fixture() -> Connection {
    use crate::eavto::{test_helpers::setup_test_db, Triple};
    use crate::owl::Object;
    let mut conn = setup_test_db();
    let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
    let mut triples = Vec::new();
    for class in [
        "Task",
        "SoftwareAgent",
        "AgentCapacity",
        "Objective",
        "Conversation",
        "AIConversation",
        "Status",
    ] {
        triples.push(iri(&format!("foundation:{class}"), "rdf:type", "owl:Class"));
    }
    for (property, domain, range) in [
        ("assignee", "foundation:Task", "foundation:AgentCapacity"),
        ("taskObjective", "foundation:Task", "foundation:Objective"),
        (
            "delegatedFromConversation",
            "foundation:Task",
            "foundation:Conversation",
        ),
        ("hasStatus", "owl:Thing", "foundation:Status"),
        (
            "handledBy",
            "foundation:AIConversation",
            "foundation:SoftwareAgent",
        ),
    ] {
        let p = format!("foundation:{property}");
        triples.extend([
            iri(&p, "rdf:type", "owl:ObjectProperty"),
            iri(&p, "rdfs:domain", domain),
            iri(&p, "rdfs:range", range),
        ]);
    }
    for (s, p, o) in [
        (
            "foundation:SoftwareAgent",
            "rdfs:subClassOf",
            "foundation:AgentCapacity",
        ),
        (
            "foundation:AIConversation",
            "rdfs:subClassOf",
            "foundation:Conversation",
        ),
        (
            "foundation:conversationFocusState",
            "rdf:type",
            "owl:DatatypeProperty",
        ),
        (
            "foundation:conversationFocusState",
            "rdfs:domain",
            "foundation:AIConversation",
        ),
        (
            "foundation:conversationFocusState",
            "rdfs:range",
            "xsd:string",
        ),
        ("foundation:InProgress", "rdf:type", "foundation:Status"),
        (
            "foundation:Status_1773183515321",
            "rdf:type",
            "foundation:Status",
        ),
        (
            "foundation:Task",
            "foundation:allowedStatus",
            "foundation:InProgress",
        ),
        (
            "test:widget-designer",
            "rdf:type",
            "foundation:SoftwareAgent",
        ),
        (
            "test:widget-designer",
            "foundation:hasStatus",
            "foundation:Status_1773183515321",
        ),
        ("test:nova", "rdf:type", "foundation:SoftwareAgent"),
        ("test:objective", "rdf:type", "foundation:Objective"),
        ("test:objective", "foundation:hasStatus", "foundation:InProgress"),
        ("foundation:Objective", "foundation:allowedStatus", "foundation:InProgress"),
        ("test:conversation", "rdf:type", "foundation:AIConversation"),
        ("test:conversation", "foundation:handledBy", "test:nova"),
        (
            "test:assistant",
            "foundation:partOfConversation",
            "test:conversation",
        ),
        (
            "test:user",
            "foundation:partOfConversation",
            "test:conversation",
        ),
    ] {
        triples.push(iri(s, p, o));
    }
    for class in ["foundation:Objective", "foundation:Task"] {
        triples.push(Triple::new(
            class,
            "foundation:hasIcon",
            Object::Literal {
                value: "data:image/svg+xml,fixture".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        ));
    }
    triples.push(Triple::new(
        "test:widget-designer",
        "rdfs:label",
        Object::Literal {
            value: "Widget Designer".into(),
            datatype: Some("xsd:string".into()),
            language: None,
        },
    ));
    crate::owl::assert_raw_triples_with_tx(&mut conn, &triples, "test").unwrap();
    crate::owl::cardinality::add_class_min_cardinality(
        &mut conn, "foundation:Objective", "foundation:hasStatus", 1, "test",
    ).unwrap();
    let mut state = focus::FocusState::default();
    state.objectives.push(focus::FocusObjective {
        id: "test:objective".into(),
        title: "Synthetic focus".into(),
        summary: String::new(),
        status: "active".into(),
        parent_iri: None,
    });
    for message in ["test:assistant", "test:user"] {
        state.links.insert(message.into(), vec!["test:objective".into()]);
    }
    focus::save(&mut conn, "test:conversation", &state).unwrap();
    conn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_persists_a_task_and_its_result_under_the_original_focus() {
        let mut conn = fixture();
        let input = json!({"agent_iri":"test:widget-designer","objective_iri":null, "instruction":"Review the layout", "expected_result":"Validated layout"});
        let execute = |conn: &mut Connection, input: &Value| {
            create(
                conn,
                "test:conversation",
                "test:assistant",
                "test:user",
                input,
                None,
            )
        };
        let result = execute(&mut conn, &input);
        assert!(result.success, "{:?}", result.error);
        let result = result.result.unwrap();
        let task = result["results"][0]["iri"].as_str().unwrap();
        let objective = result["results"][0]["objective_iri"].as_str().unwrap();
        assert!(is_instance_of(&conn, task, "foundation:Task"));
        assert!(is_instance_of(&conn, objective, "foundation:Objective"));
        assert_eq!(
            get_iri_property(&conn, objective, "foundation:hasStatus")
                .unwrap()
                .as_deref(),
            Some("foundation:InProgress")
        );
        assert_eq!(
            get_iri_property(&conn, task, "foundation:taskObjective")
                .unwrap()
                .as_deref(),
            Some(objective)
        );
        assert_eq!(
            get_iri_property(&conn, task, "foundation:assignee")
                .unwrap()
                .as_deref(),
            Some("test:widget-designer")
        );
        let mut by_label = input;
        by_label["agent_iri"] = json!("Widget Designer");
        let again = execute(&mut conn, &by_label).result.unwrap();
        assert_eq!(again["results"][0]["iri"], task);
        assert_eq!(again["results"][0]["reused"], true);
        let mut unrelated = focus::load(&conn, "test:conversation").unwrap();
        unrelated.last_focus.clear();
        focus::save(&mut conn, "test:conversation", &unrelated).unwrap();
        focus::record_receipt(
            &mut conn,
            "test:conversation",
            task,
            1,
            "fixture-result",
            "test:result", None)
        .unwrap();
        let state = focus::load(&conn, "test:conversation").unwrap();
        assert_eq!(state.task_origins[task], ["test:objective"]);
        assert_eq!(state.links["test:result"], ["test:objective"]);
    }

    #[test]
    fn invalid_delegations_do_not_commit_any_facts() {
        let mut conn = fixture();
        let before = crate::owl::current_snapshot_tx(&conn).unwrap();
        let input = json!({"agent_iri":"test:nova","objective_iri":"test:objective","instruction":"Review the layout", "expected_result":"Validated layout"});
        let result = create(
            &mut conn,
            "test:conversation",
            "test:assistant",
            "test:user",
            &input,
            None,
        );
        assert!(!result.success);
        let mut invalid = input;
        invalid["agent_iri"] = json!("test:widget-designer");
        invalid["objective_iri"] = json!("test:conversation");
        let result = create(
            &mut conn,
            "test:conversation",
            "test:assistant",
            "test:user",
            &invalid,
            None,
        );
        assert!(!result.success);
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), before);
        assert!(focus::load(&conn, "test:conversation")
            .unwrap()
            .delegation_requests
            .is_empty());
    }
}
