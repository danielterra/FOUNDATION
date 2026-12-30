use super::{batch, individual, ToolResult};
pub(crate) mod retry;
use crate::ai::providers::ToolDefinition;
use crate::commands::chat::{focus, focus_identity::primary_objective};
use crate::owl::{get_iri_property, is_instance_of, Connection};
use crate::commands::chat::task_return::Job as ReturnJob;
use std::collections::BTreeMap;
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
                "objective_iri": {"type": ["string", "null"], "description": "Optional. Use a verified, relevant Objective IRI or null. Never create an objective to delegate."},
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
    transact(conn, conversation, assistant_message, user_message, input, app, false, &mut false)
}

#[allow(clippy::too_many_arguments)]
fn transact(
    conn: &mut Connection, conversation: &str, assistant_message: &str, user_message: &str,
    input: &Value, app: Option<&tauri::AppHandle>, reconcile_only: bool,
    rejected_without_effects: &mut bool,
) -> ToolResult {
    transact_scoped(
        conn, conversation, Some(assistant_message), user_message, input, app, reconcile_only,
        rejected_without_effects, None,
    )
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798601004089
// Only the task-return executor holds this capability. No external tool argument
// can opt into a continuation, reset the original attempt or supply its origin.
pub(crate) fn continue_work(
    conn: &mut Connection, job: &ReturnJob, verified: &BTreeMap<String, i64>, input: &Value,
    app: Option<&tauri::AppHandle>,
) -> ToolResult {
    transact_scoped(
        conn, &job.conversation, None, job.human(), input, app, false, &mut false, Some((job, verified)),
    )
}

#[allow(clippy::too_many_arguments)]
fn transact_scoped(
    conn: &mut Connection, conversation: &str, assistant_message: Option<&str>, user_message: &str,
    input: &Value, app: Option<&tauri::AppHandle>, reconcile_only: bool,
    rejected_without_effects: &mut bool,
    continuation: Option<(&ReturnJob, &BTreeMap<String, i64>)>,
) -> ToolResult {
    if assistant_message.is_some() == continuation.is_some() {
        return failure("Missing or ambiguous delegation provenance.");
    }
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
    let attempted = std::cell::Cell::new(false);
    let mut rolled_back = false;
    let outcome = batch::run_atomic_observed(conn, &json!([null]), app, &mut rolled_back, |conn, _| {
        let result = (|| -> Result<Value, String> {
            let mut state = focus::load(conn, conversation)?;
            for message in assistant_message.into_iter().chain([user_message]) {
                let owner = get_iri_property(conn, message, "foundation:partOfConversation")
                    .map_err(|error| error.to_string())?;
                if owner.as_deref() != Some(conversation) {
                    return Err("Delegation message does not belong to the conversation.".into());
                }
            }
            let sender = get_iri_property(conn, conversation, "foundation:handledBy")
                .map_err(|error| error.to_string())?
                .ok_or("Conversation has no agent.")?;
            let scope = crate::ai::tool_scope::load_scope(conn, &sender)?;
            if !scope.chat_allows("delegate_task") {
                return Err("Delegation is unavailable in this scope.".into());
            }
            let agent = resolve_specialist(conn, request.agent_iri.trim(), &sender)?;
            let origin = focus::DelegationOrigin::load(conn, user_message)?;
            // @ac foundation:AcceptanceCriterion_1798552801736
            let window = crate::commands::chat::history_reset::load_window(conn, conversation)?;
            if !window.visible(user_message) || state.is_quarantined(user_message)
                || assistant_message.is_some_and(|m| !window.visible(m) || state.is_quarantined(m))
                || state.is_task_receipt(user_message) {
                return Err("Delegation origin is no longer available.".into());
            }
            let objective = primary_objective(conn, &state, user_message, request.objective_iri.as_deref())?;
            let stage = continuation.map(|(job, verified)| {
                if app.is_some_and(|h| {
                    tauri::Manager::state::<crate::commands::chat::AiCancellationState>(h)
                        .is_cancelled(conversation)
                }) {
                    return Err("Continuation cancelled.".into());
                }
                job.authorize_stage(conn, &agent, objective.as_deref(), verified)
            }).transpose()?;
            // Identity is conversation + exact request revision + specialist + work.
            // Objective metadata may neither authorize nor duplicate a dispatch.
            let digest = |value: Value| hex::encode(Sha256::digest(value.to_string().as_bytes()));
            let key = digest(json!([conversation, origin, agent, instruction, expected]));
            let legacy = |id: Option<&str>| digest(json!([user_message, agent, id, instruction, expected]));
            let existing = state.delegation_requests.get(&key)
                .or_else(|| state.delegation_requests.get(&legacy(objective.as_deref())))
                .or_else(|| state.delegation_requests.get(&legacy(None)))
                .or_else(|| state.delegation_origins.iter().find_map(|(task, prior)| {
                    if prior.user_message != user_message { return None; }
                    // Old ledgers key on objective. An edit cannot authorize a
                    // second effect with exactly the same specialist and work.
                    let old = digest(json!([conversation, prior, agent, instruction, expected]));
                    state.delegation_requests.get(&old).or_else(||
                        state.task_origins.get(task)?.iter().find_map(|id| state.delegation_requests.get(&legacy(Some(id)))))
                }));
            if let Some(task) = existing.cloned() {
                let previous = get_iri_property(conn, &task, "foundation:taskObjective")
                    .map_err(|error| error.to_string())?;
                let task_conversation = get_iri_property(conn, &task, "foundation:delegatedFromConversation")
                    .map_err(|error| error.to_string())?;
                let assignee = get_iri_property(conn, &task, "foundation:assignee")
                    .map_err(|error| error.to_string())?;
                if !is_instance_of(conn, &task, "foundation:Task")
                    || assignee.as_deref() != Some(agent.as_str())
                    || previous != objective
                    || task_conversation.as_deref() != Some(conversation)
                    || !state.matches_delegation(&task, objective.as_deref(), &agent)
                    || state.delegation_origins.get(&task) != Some(&origin)
                {
                    return Err("This request has a prior task with a different Objective selection or origin. Review the existing task before delegating again.".into());
                }
                return Ok(json!({"iri":task,"objective_iri":objective,"reused":true}));
            }
            if reconcile_only {
                return Err("No matching verified receipt. Do not dispatch this request again.".into());
            }
            let title: String = expected.lines().next().unwrap_or(expected).chars().take(96).collect();
            let mut properties = vec![
                json!({"property_iri":"foundation:assignee","values":[agent]}),
                json!({"property_iri":"foundation:delegatedFromConversation","values":[conversation]}),
                json!({"property_iri":"foundation:hasStatus","values":["foundation:InProgress"]}),
            ];
            add_objective(&mut properties, objective.as_deref());
            attempted.set(true);
            let task = asserted_iri(individual::assert_individual_one(
                conn,
                &json!({
                    "class_iri":"foundation:Task","label":title,
                    "comment":format!("{instruction}\n\nExpected result\n{expected}"),
                    "properties":properties,
                }),
            ))?;
            if let Some(link) = stage {
                state.return_stages.insert(task.clone(), link);
            } else {
                retry::record_commit(&mut state, conversation, &origin, &task);
            }
            state.delegation_origins.insert(task.clone(), origin);
            state.delegation_specialists.insert(task.clone(), agent.clone());
            let ids: Vec<_> = objective.iter().cloned().collect();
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
    });
    // The only effect here is the local Task write. Scheduling and
    // notifications run after commit. Don't retry denials before assertion.
    *rejected_without_effects = attempted.get() && rolled_back;
    outcome
}

fn add_objective(properties: &mut Vec<Value>, objective: Option<&str>) {
    if let Some(iri) = objective {
        properties.push(json!({"property_iri":"foundation:taskObjective","values":[iri]}));
    }
}

pub(crate) const SUBTASK_TOOL: &str = "delegate_subtask";
pub(super) const ACTIVE_AGENT: &str = "foundation:Status_1773183515321";

#[derive(Clone)]
pub(crate) struct TaskDelegation {
    parent: String,
    sender: String,
    objective: Option<String>,
    recipients: Vec<String>,
    labels: std::collections::BTreeMap<String, String>,
    conversation: String,
    coordinator: String,
    turn: focus::DelegationOrigin,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubtaskRequest {
    agent_iri: String,
    instruction: String,
    expected_result: String,
    reason: String,
}

impl TaskDelegation {
    pub(crate) fn load(
        conn: &Connection,
        parent: &str,
        sender: &str,
    ) -> Result<Option<Self>, String> {
        let link = |subject: &str, property: &str|
            get_iri_property(conn, subject, property).map_err(|error| error.to_string());
        if !is_instance_of(conn, parent, "foundation:Task")
            || !is_instance_of(conn, sender, "foundation:SoftwareAgent")
            || link(parent, "foundation:assignee")?.as_deref() != Some(sender)
            || link(sender, "foundation:hasStatus")?.as_deref() != Some(ACTIVE_AGENT)
        {
            return Ok(None);
        }
        let Some(origin) = link(parent, "foundation:delegatedFromConversation")? else {
            return Ok(None);
        };
        if !is_instance_of(conn, &origin, "foundation:AIConversation") {
            return Ok(None);
        }
        let objective = link(parent, "foundation:taskObjective")?;
        if objective.as_ref().is_some_and(|iri| !is_instance_of(conn, iri, "foundation:Objective")) {
            return Ok(None);
        }
        // @story foundation:UserStory_1798410400966
        // @ac foundation:AcceptanceCriterion_1798510956797
        // The parent is the provenance link. Never turn a legacy task with no
        // verifiable request, or a child's own conversation, into a new root.
        let Some(coordinator) = link(&origin, "foundation:handledBy")? else {
            return Ok(None);
        };
        let state = focus::load(conn, &origin)?;
        let Some(turn) = state.delegation_origins.get(parent) else { return Ok(None) };
        if coordinator == sender
            || !state.matches_delegation(parent, objective.as_deref(), sender)
            || link(&turn.user_message, "foundation:partOfConversation")?.as_ref() != Some(&origin)
            || focus::DelegationOrigin::load(conn, &turn.user_message)? != *turn
        {
            return Ok(None);
        }
        let mut recipients = crate::owl::get_all_iri_properties(conn, sender, "foundation:delegates")
            .map_err(|error| error.to_string())?;
        recipients.sort();
        recipients.dedup();
        let mut active = Vec::new();
        let mut labels = std::collections::BTreeMap::new();
        for recipient in recipients {
            // A corrective assignment cannot bypass the coordinator's
            // verification by subdelegating straight back to earlier work.
            if state.return_stages.contains_key(parent)
                && state.delegation_origins.iter().any(|(id, prior)| {
                    prior == turn && state.delegation_specialists.get(id) == Some(&recipient)
                })
            {
                continue;
            }
            if recipient != sender && recipient != coordinator
                && is_instance_of(conn, &recipient, "foundation:SoftwareAgent")
                && link(&recipient, "foundation:hasStatus")?.as_deref() == Some(ACTIVE_AGENT)
            {
                if let Some(label) = crate::owl::get_literal_property(conn, &recipient, "rdfs:label")
                    .map_err(|e| e.to_string())?
                    .filter(|s| !s.is_empty() && s.len() <= 96
                        && s.chars().all(|ch| ch.is_alphanumeric() || " -_".contains(ch)))
                {
                    labels.insert(recipient.clone(), label);
                }
                active.push(recipient);
            }
        }
        Ok((!active.is_empty()).then(|| Self {
            parent: parent.to_owned(),
            sender: sender.to_owned(),
            objective,
            recipients: active,
            labels,
            conversation: origin,
            coordinator,
            turn: turn.clone(),
        }))
    }

    fn still_authorized(&self, conn: &Connection, recipient: &str) -> Result<bool, String> {
        let Some(current) = Self::load(conn, &self.parent, &self.sender)? else { return Ok(false) };
        Ok(current.conversation == self.conversation && current.coordinator == self.coordinator
            && current.turn == self.turn && current.objective == self.objective
            && self.recipients.iter().any(|agent| agent == recipient)
            && current.recipients.iter().any(|agent| agent == recipient)
            && get_iri_property(conn, &self.parent, "foundation:hasStatus").map_err(|e| e.to_string())?
                .as_deref() == Some("foundation:InProgress"))
    }

    pub(crate) fn verify_return(&self, conn: &Connection, child: &str, recipient: &str) -> Result<(), String> {
        let field = |p| get_iri_property(conn, child, p).map_err(|e|e.to_string());
        if !self.still_authorized(conn, recipient)?
            || !is_instance_of(conn, child, "foundation:Task")
            || field("foundation:assignee")?.as_deref() != Some(recipient)
            || field("foundation:taskObjective")? != self.objective
            || !crate::owl::has_property_iri(conn, child, "foundation:relatedTo", &self.parent)
            || field("foundation:delegatedFromConversation")?.is_some()
        {
            return Err("Specialist result no longer matches the originating task and permissions.".into());
        }
        Ok(())
    }

    pub(crate) fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: SUBTASK_TOOL.into(),
            description: "Only when a focused lookup is insufficient, request a bounded contribution from an allowed specialist. Share only necessary references. Return verified findings, sources and gaps to this task.".into(),
            input_schema: json!({
                "type":"object",
                "properties": {
                    "agent_iri": {"type":"string","enum":self.recipients,
                        "description":format!("Authorized specialists {}", json!(self.labels))},
                    "instruction": {"type":"string","description":"Requirements and constraints for this specialist."},
                    "expected_result": {"type":"string","description":"The exact contribution needed."}
                },
                "required":["agent_iri","instruction","expected_result"],
                "additionalProperties":false
            }),
        }
    }

    // @story foundation:UserStory_1776084579676
    // @ac foundation:AcceptanceCriterion_1798484524880
    pub(crate) fn create(
        &self,
        conn: &mut Connection,
        input: &Value,
        app: Option<&tauri::AppHandle>,
    ) -> ToolResult {
        let request: SubtaskRequest = match serde_json::from_value(input.clone()) {
            Ok(request) => request,
            Err(error) => return failure(format!("Invalid specialist delegation arguments: {error}")),
        };
        let (recipient, instruction, expected) = (
            request.agent_iri.trim(), request.instruction.trim(), request.expected_result.trim()
        );
        if instruction.is_empty() || expected.is_empty() || request.reason.trim().is_empty() {
            return failure("Specialist delegation requires an instruction, expected result and reason.");
        }
        if !self.recipients.iter().any(|agent| agent == recipient) {
            return failure("The requested specialist is outside this task's delegation profile.");
        }

        batch::run_atomic(conn, &json!([null]), app, |conn, _| {
            let outcome = (|| -> Result<Value, String> {
                // Re-read the scope even for an identical retry. A removed edge
                // must not authorize creating a task or reading its old result.
                if !self.still_authorized(conn, recipient)? {
                    return Err("The parent objective, task state or specialist permission changed.".into());
                }
                let identity = json!([self.parent, recipient, self.objective, instruction, expected]);
                let digest = hex::encode(Sha256::digest(identity.to_string().as_bytes()));
                let child = format!("foundation:Task_DelegatedSubtask_{digest}");
                if is_instance_of(conn, &child, "foundation:Task") {
                    self.verify_return(conn, &child, recipient)?;
                    return Ok(json!({"iri":child,"objective_iri":self.objective,"reused":true}));
                }
                // No delegatedFromConversation: the caller resumes with the structured
                // tool result, rather than receiving a second, standalone chat receipt.
                let title: String = expected.lines().next().unwrap_or(expected).chars().take(96).collect();
                let mut properties = vec![
                    json!({"property_iri":"foundation:assignee","values":[recipient]}),
                    json!({"property_iri":"foundation:relatedTo","values":[self.parent]}),
                    json!({"property_iri":"foundation:hasStatus","values":["foundation:InProgress"]}),
                ];
                add_objective(&mut properties, self.objective.as_deref());
                asserted_iri(individual::assert_individual_at(conn, &json!({
                    "class_iri":"foundation:Task",
                    "label":title,
                    "comment":format!("{instruction}

Expected result
{expected}"),
                    "properties":properties,
                }), Some(&child)))?;
                Ok(json!({"iri":child,"objective_iri":self.objective,"reused":false}))
            })();
            match outcome {
                Ok(result) => ToolResult { success: true, result: Some(result), error: None, concept: None },
                Err(error) => failure(error),
            }
        })
    }
}

// The Task retains the complete result. A receipt is a bounded view with
// an explicit source, never a second copy of a large report.
pub(crate) fn result_preview(result: &str) -> (&str, bool) {
    const MAX_BYTES: usize = 2048;
    if result.len() <= MAX_BYTES { return (result, false); }
    let mut end = MAX_BYTES;
    while !result.is_char_boundary(end) { end -= 1; }
    let prefix = &result[..end];
    let cut = prefix.rfind(char::is_whitespace).filter(|at| *at > MAX_BYTES / 2).unwrap_or(end);
    (&prefix[..cut], true)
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
    for property in ["foundation:assignee", "foundation:hasStatus"] {
        crate::owl::cardinality::add_class_min_cardinality(
            &mut conn, "foundation:Task", property, 1, "test",
        ).unwrap();
    }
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
    fn nova_to_read_only_analyst_to_configured_specialists_reuses_tasks_and_inherits_the_objective() {
        for target in [Some("test:objective"), None] { verify_children(target); }
    }
    fn verify_children(objective: Option<&str>) {
        use crate::eavto::{Object, Triple};
        let mut conn = fixture();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let mut facts = vec![
            iri("foundation:relatedTo", "rdf:type", "owl:ObjectProperty"),
            iri("foundation:relatedTo", "rdfs:domain", "owl:Thing"),
            iri("foundation:relatedTo", "rdfs:range", "owl:Thing"),
            iri("test:analyst", "foundation:delegates", "test:widget-designer"),
            iri("test:analyst", "foundation:delegates", "test:ontologist"),
            iri("test:analyst", "foundation:delegates", "test:automator"),
            iri("test:analyst", "foundation:delegates", "test:analyst"),
            iri("test:nova", "foundation:hasStatus", ACTIVE_AGENT),
            iri("test:analyst", "foundation:delegates", "test:nova"),
            iri("test:analyst", "foundation:delegates", "test:inactive"),
        ];
        for agent in ["test:analyst", "test:ontologist", "test:automator", "test:outsider", "test:inactive"] {
            facts.push(iri(agent, "rdf:type", "foundation:SoftwareAgent"));
            if agent != "test:inactive" {
                facts.push(iri(agent, "foundation:hasStatus", ACTIVE_AGENT));
            }
        }
        crate::owl::assert_raw_triples_with_tx(&mut conn, &facts, "test").unwrap();
        if objective.is_none() {
            focus::save(&mut conn, "test:conversation", &focus::FocusState::default()).unwrap();
        }
        let request = json!({
            "agent_iri":"test:analyst", "objective_iri":objective,
            "instruction":"Coordinate a synthetic report",
            "expected_result":"Validated live report"
        });
        let first = create(&mut conn, "test:conversation", "test:assistant", "test:user", &request, None);
        assert!(first.success, "{:?}", first.error);
        let parent = first.result.unwrap()["results"][0]["iri"].as_str().unwrap().to_owned();
        let scope = crate::ai::tool_scope::Scope::from_names(true, vec!["search".into()]);
        assert!(!scope.catalog_allows("assert_individual"));
        assert!(!scope.catalog_allows(SUBTASK_TOOL));
        let capability = TaskDelegation::load(&conn, &parent, "test:analyst").unwrap().unwrap();
        assert!(capability.definition().input_schema["properties"]["agent_iri"]["description"]
            .as_str().unwrap().contains("Widget Designer"));
        assert_eq!(capability.definition().input_schema["properties"]["agent_iri"]["enum"],
                   json!(["test:automator", "test:ontologist", "test:widget-designer"]));

        let select = |agent| json!({
            "agent_iri": agent, "instruction":"Use synthetic inputs only",
            "expected_result":"Return an evidence-backed contribution", "reason":"Apoiar relatório"
        });
        let before = crate::owl::current_snapshot_tx(&conn).unwrap();
        for target in ["test:outsider", "test:analyst", "test:inactive", "test:nova"] {
            assert!(!capability.create(&mut conn, &select(target), None).success);
        }
        let mut forged = select("test:ontologist");
        forged["objective_iri"] = json!("test:other_objective");
        assert!(!capability.create(&mut conn, &forged, None).success);
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), before);

        let mut child_ids = std::collections::BTreeSet::new();
        for target in ["test:automator", "test:ontologist", "test:widget-designer"] {
            let input = select(target);
            let first = capability.create(&mut conn, &input, None);
            assert!(first.success, "{:?}", first.error);
            let first = first.result.unwrap();
            let child = first["results"][0]["iri"].as_str().unwrap().to_owned();
            assert!(child_ids.insert(child.clone()));
            assert!(TaskDelegation::load(&conn, &child, target).unwrap().is_none());
            capability.verify_return(&conn, &child, target).unwrap();
            assert!(capability.verify_return(&conn, &child, "test:nova").is_err());
            assert_eq!(get_iri_property(&conn, &child, "foundation:assignee").unwrap().as_deref(), Some(target));
            assert_eq!(get_iri_property(&conn, &child, "foundation:taskObjective").unwrap().as_deref(), objective);
            assert!(crate::owl::has_property_iri(&conn, &child, "foundation:relatedTo", &parent));
            assert!(get_iri_property(&conn, &child, "foundation:delegatedFromConversation").unwrap().is_none());

            let before_retry = crate::owl::current_snapshot_tx(&conn).unwrap();
            let retry = capability.create(&mut conn, &input, None).result.unwrap();
            assert_eq!(retry["results"][0]["iri"], child);
            assert_eq!(retry["results"][0]["reused"], true);
            assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), before_retry);
        }

        let removed = crate::eavto::query::get_by_entity_predicate(&conn, "test:analyst", "foundation:delegates")
            .unwrap().triples.into_iter().filter(|triple| triple.object.as_iri() == Some("test:ontologist"))
            .collect::<Vec<_>>();
        crate::eavto::store::retract_triples(&mut conn, &removed, "test").unwrap();
        let before_revoked = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(!capability.create(&mut conn, &select("test:ontologist"), None).success);
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), before_revoked);

        let report = "Sandbox totals: BRL 30; USD 7";
        focus::record_receipt(&mut conn, "test:conversation", &parent, 1, report, "test:result",
            Some("foundation:Completed")).unwrap();
        assert!(focus::receipt_exists(&conn, "test:conversation", &parent, 1, report).unwrap());
        let state = focus::load(&conn, "test:conversation").unwrap();
        assert_eq!(state.links["test:result"], objective.into_iter().collect::<Vec<_>>());
        assert_eq!(state.task_receipts.len(), 1);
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

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798459940940
#[cfg(test)]
mod explicit_objective_tests {
    use super::*;
    use crate::eavto::Triple;
    use crate::owl::{DbExecutor, Object};

    const CONV: &str = "test:conversation";
    const PROJ: &str = "test:project-objective";
    const PO: &str = "test:product-owner";

    fn launch(selection: &[&str]) -> (Connection, Value) {
        let mut conn = fixture();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let mut rows = vec![
            iri(PO, "rdf:type", "foundation:SoftwareAgent"),
            iri(PO, "foundation:hasStatus", ACTIVE_AGENT),
            iri("test:inactive", "rdf:type", "foundation:SoftwareAgent"),
            iri("test:project", "rdf:type", "foundation:Project"),
            iri("test:project", "foundation:hasObjective", PROJ),
            iri(PROJ, "rdf:type", "foundation:Objective"),
            iri(PROJ, "foundation:hasStatus", "foundation:Pending"),
            iri(
                "test:other",
                "foundation:partOfConversation",
                "test:unrelated",
            ),
        ];
        for id in ["test:objective", "test:b", "test:c"] {
            if id != "test:objective" {
                rows.push(iri(id, "rdf:type", "foundation:Objective"));
                rows.push(iri(id, "foundation:hasStatus", "foundation:InProgress"));
            }
            rows.push(iri(id, "foundation:objectiveOwner", "foundation:ThisUser"));
        }
        crate::owl::assert_raw_triples_with_tx(&mut conn, &rows, "test").unwrap();
        let mut state = focus::load(&conn, CONV).unwrap();
        for id in ["test:b", "test:c"] {
            state.objectives.push(focus::FocusObjective {
                id: id.into(),
                title: id.into(),
                summary: String::new(),
                status: "active".into(),
                parent_iri: None,
            });
        }
        state.last_focus = selection.iter().map(|s| s.to_string()).collect();
        for id in ["test:user", "test:assistant"] {
            state.links.insert(id.into(), state.last_focus.clone());
        }
        focus::save(&mut conn, CONV, &state).unwrap();
        (
            conn,
            json!({"agent_iri":PO,"objective_iri":PROJ,"instruction":"Organize as entregas do projeto de teste.","expected_result":"Plano das entregas do projeto"}),
        )
    }
    fn dispatch(conn: &mut Connection, request: &Value) -> ToolResult {
        create(conn, CONV, "test:assistant", "test:user", request, None)
    }

    fn with_request(text: &str, multiple: bool) -> (Connection, Value) {
        let (mut conn, mut args) = launch(&[]);
        args["objective_iri"] = Value::Null;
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
        let mut rows = vec![
            lit("test:user", "foundation:role", "user"),
            iri("test:user", "foundation:hasContentBlock", "test:block"),
            iri("test:block", "rdf:type", "anthropic:TextBlock"),
            lit("test:block", "anthropic:text", text),
            lit("test:project", "rdfs:label", "V22"),
            lit(PROJ, "rdfs:label", "Publicar versão"),
            lit("test:c", "rdfs:label", "Cuidar da horta"),
        ];
        if multiple {
            rows.extend([
                iri("test:project", "foundation:hasObjective", PROJ),
                iri("test:project", "foundation:hasObjective", "test:second"),
                iri("test:second", "rdf:type", "foundation:Objective"),
                iri(
                    "test:second",
                    "foundation:hasStatus",
                    "foundation:InProgress",
                ),
                lit("test:second", "rdfs:label", "Preparar suporte"),
            ]);
        }
        crate::owl::assert_raw_triples_with_tx(&mut conn, &rows, "test").unwrap();
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, "test:project", "foundation:hasObjective").unwrap().len(),
            if multiple { 2 } else { 1 },
        );
        (conn, args)
    }

    // @ac foundation:AcceptanceCriterion_1798552801736
    #[tokio::test]
    async fn omitted_target_resolves_only_verified_origin_and_keeps_one_receipt() {
        use crate::commands::chat_storage::create_delegated_result_message;
        for text in [
            "Revise o escopo do projeto V22",
            "Use meu objetivo test:c",
        ] {
            let (mut conn, args) = with_request(text, false);
            let result = dispatch(&mut conn, &args);
            assert!(result.success, "{:?}", result.error);
            let row = &result.result.unwrap()["results"][0];
            assert!(row["objective_iri"].is_null());
            let task = row["iri"].as_str().unwrap().to_string();
            let repeated = dispatch(&mut conn, &args).result.unwrap();
            assert_eq!(repeated["results"][0]["iri"], task);
            assert_eq!(repeated["results"][0]["reused"], true);
            let state = focus::load(&conn, CONV).unwrap();
            assert!(state.links["test:user"].is_empty() && state.last_focus.is_empty());
            assert_eq!(state.delegation_origins[&task].user_message, "test:user");
            assert_eq!(state.delegation_requests.len(), 1);
            let executor = DbExecutor::new_in_memory(conn);
            let reply = || {
                create_delegated_result_message(
                    &executor,
                    CONV,
                    &task,
                    7,
                    "foundation:Completed",
                    "Resultado",
                )
            };
            assert!(reply().await.unwrap().is_some());
            assert!(reply().await.unwrap().is_none());
        }
    }

    #[test]
    fn ambiguous_target_does_not_invent_a_link_or_require_clarification() {
        for multiple in [true, false] {
            let (mut conn, args) = with_request("Revise o projeto V22", multiple);
            let before = focus::load(&conn, CONV).unwrap();
            let response = dispatch(&mut conn, &args);
            let task = response.result.unwrap()["results"][0]["iri"].as_str().unwrap().to_string();
            let after = focus::load(&conn, CONV).unwrap();
            assert_eq!(before.links, after.links);
            assert_eq!(before.objectives, after.objectives);
            assert!(after.task_origins[&task].is_empty());
            assert_eq!(after.delegation_specialists[&task], PO);
            assert!(get_iri_property(&conn, &task, "foundation:taskObjective").unwrap().is_none());
            let mut changed = args.clone();
            changed["objective_iri"] = json!(PROJ);
            let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
            assert!(!dispatch(&mut conn,&changed).success);
            assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), tx);
        }
    }

    // @ac foundation:AcceptanceCriterion_1798514958722
    #[tokio::test]
    async fn pending_project_outside_chat_survives_retry_and_one_late_receipt() {
        use crate::commands::chat_storage::create_delegated_result_message;
        for selected in [&[][..], &["test:objective"][..], &["test:b", "test:c"][..]] {
            let (mut conn, args) = launch(selected);
            let before = focus::load(&conn, CONV).unwrap();
            let sent = dispatch(&mut conn, &args);
            assert!(sent.success, "{:?}: {:?}", selected, sent.error);
            let result = sent.result.unwrap();
            let task = result["results"][0]["iri"].as_str().unwrap().to_owned();
            for (p, value) in [
                ("foundation:taskObjective", PROJ),
                ("foundation:assignee", PO),
                ("foundation:delegatedFromConversation", CONV),
            ] {
                assert_eq!(
                    get_iri_property(&conn, &task, p).unwrap().as_deref(),
                    Some(value)
                );
            }
            let mut state = focus::load(&conn, CONV).unwrap();
            assert_eq!(state.last_focus, before.last_focus);
            assert_eq!(state.links, before.links);
            assert_eq!(state.objectives, before.objectives);
            assert_eq!(state.task_origins[&task], [PROJ]);
            assert_eq!(state.delegation_origins[&task].user_message, "test:user");
            // Another topic is active when the provider retries and the PO replies.
            state.last_focus = vec!["test:c".into()];
            focus::save(&mut conn, CONV, &state).unwrap();
            let retry = dispatch(&mut conn, &args).result.unwrap();
            assert_eq!(retry["results"][0]["iri"], task);
            assert_eq!(retry["results"][0]["reused"], true);
            assert_eq!(
                get_iri_property(&conn, PROJ, "foundation:hasStatus")
                    .unwrap()
                    .as_deref(),
                Some("foundation:Pending")
            );
            assert!(get_iri_property(&conn, PROJ, "foundation:objectiveOwner")
                .unwrap()
                .is_none());
            assert_eq!(
                crate::owl::query_by_predicate_object(
                    &conn,
                    "foundation:objectiveOwner",
                    "foundation:ThisUser"
                )
                .unwrap()
                .triples
                .len(),
                3
            );
            assert_eq!(
                crate::owl::query_by_predicate_object(
                    &conn,
                    "foundation:delegatedFromConversation",
                    CONV
                )
                .unwrap()
                .triples
                .len(),
                1
            );
            let executor = DbExecutor::new_in_memory(conn);
            let reply = || {
                create_delegated_result_message(
                    &executor,
                    CONV,
                    &task,
                    7,
                    "foundation:Completed",
                    "Plano de teste",
                )
            };
            let id = reply().await.unwrap().unwrap();
            assert!(reply().await.unwrap().is_none());
            assert!(create_delegated_result_message(
                &executor,
                CONV,
                &task,
                7,
                "foundation:Completed",
                "Outro resultado"
            )
            .await
            .is_err());
            executor
                .write(move |conn| {
                    let stored = focus::load(conn, CONV)?;
                    assert_eq!(stored.task_receipts.len(), 1);
                    assert_eq!(stored.delegation_requests.len(), 1);
                    assert_eq!(stored.links[&id], [PROJ]);
                    assert_eq!(stored.links["test:user"], before.links["test:user"]);
                    assert_eq!(
                        stored.links["test:assistant"],
                        before.links["test:assistant"]
                    );
                    assert_eq!(stored.last_focus, ["test:c"]);
                    assert_eq!(
                        get_iri_property(conn, &id, "foundation:partOfConversation")
                            .unwrap()
                            .as_deref(),
                        Some(CONV)
                    );
                    Ok(String::new())
                })
                .await
                .unwrap();
        }
    }

    // @ac foundation:AcceptanceCriterion_1798514958792
    #[test]
    fn no_guess_from_last_focus_and_no_mutation_when_verification_fails() {
        for selected in [&[][..], &["test:b", "test:c"][..]] {
            let (mut conn, request) = launch(selected);
            let mut state = focus::load(&conn, CONV).unwrap();
            state.last_focus = vec!["test:objective".to_string()];
            focus::save(&mut conn, CONV, &state).unwrap();
            let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
            for invalid in [
                json!(""),
                json!("test:project"),
                json!("test:missing"),
            ] {
                let mut bad = request.clone();
                bad["objective_iri"] = invalid;
                assert!(!dispatch(&mut conn, &bad).success);
            }
            for key in ["agent_iri", "instruction", "expected_result"] {
                let mut bad = request.clone();
                bad[key] = if key == "agent_iri" {
                    json!("test:inactive")
                } else {
                    json!(" ")
                };
                assert!(!dispatch(&mut conn, &bad).success);
            }
            for (user, assistant) in [
                ("test:other", "test:assistant"),
                ("test:user", "test:other"),
            ] {
                assert!(!create(&mut conn, CONV, assistant, user, &request, None).success);
            }
            assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), tx);
            crate::owl::assert_raw_triples_with_tx(
                &mut conn,
                &[Triple::new(
                    "test:nova",
                    "foundation:allowedTools",
                    Object::Iri("test:unavailable".into()),
                )],
                "test",
            )
            .unwrap();
            let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
            assert!(!dispatch(&mut conn, &request).success);
            assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), tx);
            assert!(focus::load(&conn, CONV)
                .unwrap()
                .delegation_requests
                .is_empty());
        }
    }

    #[test]
    fn implicit_single_objective_stays_unambiguous_and_retry_checks_identity() {
        let (mut conn, mut req) = launch(&["test:objective"]);
        req.as_object_mut().unwrap().remove("objective_iri");
        let first = dispatch(&mut conn, &req).result.unwrap();
        let task = first["results"][0]["iri"].as_str().unwrap();
        assert_eq!(first["results"][0]["objective_iri"], "test:objective");
        req["objective_iri"] = json!("test:objective");
        let mut state = focus::load(&conn, CONV).unwrap();
        state
            .links
            .insert("test:user".into(), vec!["test:b".into()]);
        focus::save(&mut conn, CONV, &state).unwrap();
        assert_eq!(
            dispatch(&mut conn, &req).result.unwrap()["results"][0]["iri"],
            task
        );
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[Triple::new(
                "test:user",
                "foundation:hasContentBlock",
                Object::Iri("test:edited".into()),
            )],
            "test",
        )
        .unwrap();
        let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        assert!(!dispatch(&mut conn, &req).success);
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), tx);
        let saved = focus::load(&conn, CONV).unwrap();
        assert_eq!(saved.task_origins[task], ["test:objective"]);
        assert_eq!(saved.links["test:user"], ["test:b"]);
        assert_eq!(saved.delegation_requests.len(), 1);
    }

    include!("delegation/task_schema_tests.rs");
}
