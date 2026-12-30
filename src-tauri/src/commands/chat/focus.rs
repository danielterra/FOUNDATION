// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798410424410
// @ac foundation:AcceptanceCriterion_1798410424422
// @ac foundation:AcceptanceCriterion_1798410424454
// @ac foundation:AcceptanceCriterion_1798410424472
// @ac foundation:AcceptanceCriterion_1798410424482
//! Conversation-local objective links. Messages remain single, immutable timeline entries.
use crate::owl::{Connection, DbExecutor, Individual, Object};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use tauri::State;

use crate::core_ontology::chat::{stored_focus, CONVERSATION_FOCUS as PROPERTY};

pub use super::focus_identity::FocusObjective;
use super::focus_identity::{create_objective, new_objective, read_objective, update_objective};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DelegationOrigin {
    pub user_message: String,
    pub content_blocks: Vec<String>,
}

impl DelegationOrigin {
    pub(crate) fn load(conn: &Connection, user_message: &str) -> Result<Self, String> {
        let blocks = crate::owl::get_all_iri_properties(conn, user_message, "foundation:hasContentBlock")
            .map_err(|error| error.to_string())?;
        Ok(Self { user_message: user_message.to_owned(), content_blocks: normalize_ids(&blocks) })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct FocusState {
    #[serde(default)]
    pub(crate) history_through_tx: i64,
    pub objectives: Vec<FocusObjective>,
    pub links: BTreeMap<String, Vec<String>>,
    pub last_focus: Vec<String>,
    #[serde(default)]
    pub task_origins: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub delegation_requests: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) dispatch_attempts: BTreeMap<String, crate::ai::functions::delegation::retry::Attempt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub delegation_origins: BTreeMap<String, DelegationOrigin>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) delegation_specialists: BTreeMap<String, String>,
    #[serde(default)]
    pub task_status: BTreeMap<String, String>,
    #[serde(default)]
    pub task_receipts: BTreeMap<String, (String, String)>,
    // @ac foundation:AcceptanceCriterion_1798601004089
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) return_stages: BTreeMap<String, super::task_return::Stage>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) receipt_effects: BTreeMap<String, super::task_return::evidence::Effects>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) pending_returns: BTreeMap<String, super::task_return::Pending>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    quarantined_messages: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    quarantined_tasks: BTreeSet<String>,
}

pub(super) fn contains_name(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(start, _)| {
        let end = start + name.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

pub(super) fn explicit_new_topic(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let lower = text.to_lowercase();
    let is_separator = |c: char| c.is_whitespace() || "….,:;!?—–-".contains(c);
    for cue in [
        "mudando de assunto",
        "mudando o assunto",
        "novo assunto",
        "changing the subject",
        "switching topics",
        "new topic",
    ] {
        if lower.strip_prefix(cue).is_some_and(|tail| tail.starts_with(is_separator)) {
            let topic = text.get(cue.len()..)?.trim_start_matches(is_separator).trim_end();
            return (!topic.is_empty()).then_some(topic);
        }
    }
    None
}

// @ac foundation:AcceptanceCriterion_1798508134303
// Only a reference to the current work can inherit its verified selection.
// A correction may supply a strategy without repeating the Objective title.
fn refers_to_current_objectives(text: &str) -> bool {
    if text.contains("foundation:objective_") || explicit_new_topic(text).is_some() {
        return false;
    }
    let line = text.split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    let mentions = |terms: &[&str]| terms.iter().any(|term| contains_name(&line, term));
    if mentions(&["outro objetivo", "outros objetivos", "novo objetivo", "nova meta",
        "outra questão", "outro assunto", "another goal", "different objective"]) {
        return false;
    }
    if mentions(&["esse objetivo", "este objetivo", "desse objetivo", "deste objetivo",
        "nesse objetivo", "neste objetivo", "esses objetivos", "estes objetivos",
        "desses objetivos", "destes objetivos", "essa meta", "essa estratégia",
        "essa solução", "this objective", "these objectives", "that goal"]) {
        return true;
    }
    let starts = |cues: &[&str]| cues.iter().any(|cue| line.strip_prefix(cue)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' ')));
    if starts(&["a estratégia para os dois", "a estratégia para ambos"])
        || (mentions(&["a estratégia", "minha estratégia", "a solução", "o problema", "the strategy"])
            && mentions(&["esse projeto", "este projeto", "os dois", "para ambos", "alcançá lo",
                "alcançá los", "atingi lo", "essa proposta", "this project"])) {
        return true;
    }
    let correction = starts(&["na verdade", "o que eu quis dizer", "o que quis dizer",
        "quis dizer", "corrigindo", "não foi isso", "não é isso", "what I meant"]);
    let reclassify = mentions(&["organize", "reorganize", "reorganizar", "reestruture",
        "reclassifique", "reclassificar", "transformar", "transforme", "converter", "converta"]);
    (correction || reclassify)
        && mentions(&["o objetivo", "os objetivos", "esse problema", "a solução", "essa classificação"])
        && mentions(&["objetivo", "objetivos", "estratégia", "solução", "problema"])
}


fn normalize_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

impl FocusState {
    pub(super) fn has_objective_context(&self) -> bool {
        !self.objectives.is_empty() || !self.quarantined_messages.is_empty()
    }

    pub(crate) fn matches_delegation(&self, task: &str, target: Option<&str>, assignee: &str) -> bool {
        !self.quarantined_tasks.contains(task)
            && self.delegation_origins.contains_key(task)
            && self.delegation_specialists.get(task).is_none_or(|saved| saved == assignee)
            && self.task_origins.get(task).is_some_and(|ids| match target {
                Some(id) => ids.iter().any(|v| v == id),
                None => ids.is_empty() && self.delegation_specialists.contains_key(task),
            })
    }

    pub(crate) fn has_quarantine(&self) -> bool {
        !self.quarantined_messages.is_empty()
    }

    // Bind a reconstructed projection to the exact safety state and clear
    // epoch. A cached projection must not survive a change to either.
    pub(crate) fn verified_summary_id(&self) -> String {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(&(self.history_through_tx, &self.quarantined_messages))
            .expect("Serialize quarantine identifiers");
        format!("synthetic:summary_verified_{}", hex::encode(Sha256::digest(bytes)))
    }

    pub(crate) fn is_quarantined(&self, message: &str) -> bool {
        self.quarantined_messages.contains(message)
    }

    pub fn validate_ids(&self, ids: &[String]) -> Result<Vec<String>, String> {
        let ids = normalize_ids(ids);
        for id in &ids {
            if !self
                .objectives
                .iter()
                .any(|o| &o.id == id && o.status == "active")
            {
                return Err(format!("Objective is unavailable: {id}"));
            }
        }
        Ok(ids)
    }

    pub fn select(&self, text: &str, explicit: Option<&[String]>) -> Result<Vec<String>, String> {
        if let Some(ids) = explicit {
            return self.validate_ids(ids);
        }
        let text = text.to_lowercase();
        let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for objective in self.objectives.iter().filter(|o| o.status == "active") {
            let title = objective.title.trim().to_lowercase();
            if !title.is_empty() && contains_name(&text, &title) {
                names.entry(title).or_default().push(objective.id.clone());
            }
        }
        if names.values().any(|ids| ids.len() > 1) {
            return Ok(Vec::new());
        }
        let matches: Vec<String> = names.into_values().flatten().collect();
        if !matches.is_empty() {
            return Ok(normalize_ids(&matches));
        }
        if refers_to_current_objectives(&text) {
            return Ok(self.validate_ids(&self.last_focus).unwrap_or_default());
        }
        // An unrecognized request is standalone. Do not silently mix unrelated work.
        Ok(Vec::new())
    }

    // @ac foundation:AcceptanceCriterion_1798424593715
    pub fn plan_user_focus(
        &self,
        text: &str,
        explicit: Option<&[String]>,
    ) -> Result<(Vec<String>, Option<FocusObjective>), String> {
        // A subject change or a request for help never creates a business record.
        if explicit.is_none() && explicit_new_topic(text).is_some() {
            return Ok((Vec::new(), None));
        }
        Ok((self.select(text, explicit)?, None))
    }

    #[cfg(test)]
    pub fn index_text(&self) -> String {
        self.index_with_personal(&[])
    }

    pub(super) fn context_index(&self, selected: &[String], personal: &[FocusObjective]) -> String {
        self.build_index(personal, Some(selected))
    }

    #[cfg(test)]
    pub(super) fn index_with_personal(&self, personal: &[FocusObjective]) -> String {
        self.build_index(personal, None)
    }

    fn build_index(&self, personal: &[FocusObjective], selected: Option<&[String]>) -> String {
        let mut active: Vec<_> = self
            .objectives.iter()
            .filter(|o| o.status == "active" && selected.is_none_or(|ids| ids.contains(&o.id)))
            .collect();
        let owned = personal.iter().map(|o| o.id.as_str()).collect::<BTreeSet<_>>();
        active.retain(|o| !owned.contains(o.id.as_str()));
        active.extend(personal);
        active.sort_by(|a, b| a.id.cmp(&b.id));
        let entries: Vec<_> = active
            .into_iter()
            .map(|objective| {
                let mut counts = BTreeMap::<&str, usize>::new();
                for (task, ids) in &self.task_origins {
                    if ids.contains(&objective.id) {
                        let status = self
                            .task_status
                            .get(task)
                            .map(String::as_str)
                            .unwrap_or("pending");
                        *counts.entry(status).or_default() += 1;
                    }
                }
                let mut entry = serde_json::json!({"iri": objective.id, "title": objective.title,
                "summary": objective.summary.chars().take(120).collect::<String>(), "status": objective.status, "parentObjectiveIri": objective.parent_iri, "tasks": counts});
                entry["owner"] = if owned.contains(objective.id.as_str()) {
                    serde_json::json!("foundation:ThisUser")
                } else {
                    serde_json::Value::Null
                };
                entry
            })
            .collect();
        serde_json::to_string(&entries).unwrap_or_else(|_| "[]".into())
    }

    #[cfg(test)]
    pub fn includes(&self, message: &str, ids: &[String]) -> bool {
        // A shared message is indivisible. Do not leak its other objectives into a narrower focus.
        self.links
            .get(message)
            .is_some_and(|links| !links.is_empty() && links.iter().all(|id| ids.contains(id)))
    }
}

pub fn select_history<'a>(
    history: &'a [crate::commands::chat_storage::AIConversationMessage],
    state: &FocusState,
    ids: &[String],
) -> Vec<&'a crate::commands::chat_storage::AIConversationMessage> {
    // @solution foundation:Solution_1798560208111
    // The loader already enforces conversation ownership and the clear epoch.
    // Topic labels are metadata, never an ACL. Preserve order and message identity.
    let _ = ids;
    let verified_id = state.verified_summary_id();
    history.iter().filter(|m| {
        !state.is_quarantined(&m.iri)
            && if m.iri.starts_with("synthetic:summary_verified_") {
                state.has_quarantine() && m.iri == verified_id
            } else {
                !m.iri.starts_with("synthetic:summary_") || !state.has_quarantine()
            }
    }).collect()
}

// A specialist can have an explicit Objective outside the chat index. Authorize
// only that task and its own recorded receipts, never arbitrary message links.
fn external_task_objectives(
    conn: &Connection,
    conversation: &str,
    known: &BTreeSet<&str>,
    origins: &BTreeMap<String, Vec<String>>,
    delegations: &BTreeMap<String, DelegationOrigin>,
) -> Result<BTreeMap<String, String>, String> {
    use crate::owl::{get_iri_property, is_instance_of};
    let mut verified = BTreeMap::new();
    for (task, ids) in origins {
        let [id] = ids.as_slice() else { continue };
        if known.contains(id.as_str()) || !delegations.contains_key(task) {
            continue;
        }
        let link = |property| get_iri_property(conn, task, property).map_err(|e| e.to_string());
        if is_instance_of(conn, task, "foundation:Task")
            && link("foundation:delegatedFromConversation")?.as_deref() == Some(conversation)
            && link("foundation:taskObjective")?.as_deref() == Some(id.as_str())
            && is_instance_of(conn, id, "foundation:Objective")
        {
            verified.insert(task.clone(), id.clone());
        }
    }
    Ok(verified)
}

fn project_focus(
    conn: &Connection,
    conversation: &str,
    mut state: FocusState,
) -> Result<(FocusState, bool), String> {
    let mut canonical = Vec::new();
    let mut raw_ids = BTreeSet::new();
    for objective in &state.objectives {
        if !raw_ids.insert(objective.id.clone()) {
            continue;
        }
        if let Some(current) = read_objective(conn, &objective.id)? {
            canonical.push(current);
        }
    }

    let known: BTreeSet<_> = canonical.iter().map(|objective| objective.id.as_str()).collect();
    let active: BTreeSet<_> = canonical.iter().filter(|objective| objective.status == "active")
        .map(|objective| objective.id.as_str()).collect();
    let mut unresolved = state.objectives.len() != canonical.len();
    let external = external_task_objectives(
        conn, conversation, &known, &state.task_origins, &state.delegation_origins,
    )?;
    let mut receipts = BTreeMap::new();
    if !external.is_empty() {
        for (key, (message, _)) in &state.task_receipts {
            if let Ok((task, _)) = serde_json::from_str::<(String, i64)>(key) {
                if let Some(objective) = external.get(&task) {
                    receipts.insert(message.as_str(), objective);
                }
            }
        }
    }
    // An unresolved side of a shared item cannot be dropped without disclosing its content.
    state.links.retain(|message, ids| {
        let valid = ids.iter().all(|id| known.contains(id.as_str()))
            || matches!(ids.as_slice(), [id] if receipts.get(message.as_str()).copied() == Some(id));
        if !valid {
            state.quarantined_messages.insert(message.clone());
            unresolved = true;
        }
        valid
    });
    state.task_origins.retain(|task, ids| {
        // A recorded origin with no objective is distinct from a lost origin.
        // Never rehabilitate a legacy link that failed identity verification.
        let valid = (ids.is_empty() && state.delegation_origins.contains_key(task)
                && !state.quarantined_tasks.contains(task))
            || (!ids.is_empty() && ids.iter().all(|id| known.contains(id.as_str())))
            || matches!(ids.as_slice(), [id] if external.get(task) == Some(id));
        if !valid {
            state.quarantined_tasks.insert(task.clone());
            unresolved = true;
        }
        valid
    });
    for ids in state.links.values_mut().chain(state.task_origins.values_mut()) {
        *ids = normalize_ids(ids);
    }
    unresolved |= state.last_focus.iter().any(|id| !known.contains(id.as_str()));
    state.last_focus.retain(|id| active.contains(id.as_str()));
    state.last_focus = normalize_ids(&state.last_focus);
    state.objectives = canonical;
    Ok((state, unresolved))
}

// A missing focus record has no legacy links to quarantine. If a record exists,
// use the canonical projection, including newly detected invalid links.
pub(crate) fn load_history_safety(conn: &Connection, conversation: &str) -> Result<FocusState, String> {
    if stored_focus(conn, conversation)?.is_none() {
        return Ok(FocusState::default());
    }
    load(conn, conversation)
}

pub fn load(conn: &Connection, conversation: &str) -> Result<FocusState, String> {
    if !crate::core_ontology::conversation::is_active_conversation(conn, conversation) {
        return Err("Conversation is unavailable".into());
    }
    let state = match stored_focus(conn, conversation)? {
        Some(value) => serde_json::from_value(value).map_err(|error| error.to_string())?,
        None => FocusState::default(),
    };
    project_focus(conn, conversation, state).map(|(state, _)| state)
}

pub(crate) fn save(conn: &mut Connection, conversation: &str, state: &FocusState) -> Result<(), String> {
    let mut historical = Vec::new();
    if let Some(mut previous) = stored_focus(conn, conversation)? {
        if let Some(serde_json::Value::Array(snapshots)) =
            previous.as_object_mut().and_then(|fields| fields.remove("historicalFocus"))
        {
            historical = snapshots;
        }
        let before: FocusState = serde_json::from_value(previous.clone()).map_err(|error| error.to_string())?;
        if project_focus(conn, conversation, before)?.1 {
            historical.push(previous);
        }
    }
    let (canonical, unresolved) = project_focus(conn, conversation, state.clone())?;
    if unresolved {
        return Err("Cannot save a conversation selection containing an unresolved Objective.".into());
    }
    let mut value = serde_json::to_value(&canonical).map_err(|error| error.to_string())?;
    value["schemaVersion"] = serde_json::json!(2);
    value["objectives"] = serde_json::json!(canonical.objectives.iter()
        .map(|o| serde_json::json!({"id": o.id})).collect::<Vec<_>>());
    if !historical.is_empty() {
        value["historicalFocus"] = serde_json::Value::Array(historical);
    }
    let value = serde_json::to_string(&value).map_err(|error| error.to_string())?;
    Individual::new(conversation)
        .replace_property_literals(
            conn,
            PROPERTY,
            vec![Object::Literal {
                value,
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            "ai",
        )
        .map_err(|error| error.to_string())
}

// Retag an entire tool exchange. A call and its result cannot be split across contexts.
fn paired_messages(
    conn: &Connection,
    conversation: &str,
    first: &str,
) -> Result<BTreeSet<String>, String> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![first.to_owned()];
    while let Some(message) = pending.pop() {
        if !seen.insert(message.clone()) {
            continue;
        }
        let triples = Individual::batch_load_triples(conn, std::slice::from_ref(&message))
            .map_err(|e| e.to_string())?;
        let Some(triples) = triples.get(&message) else {
            continue;
        };
        for block in
            crate::commands::chat_storage::triple_iris(triples, "foundation:hasContentBlock")
        {
            let block_map = Individual::batch_load_triples(conn, std::slice::from_ref(&block))
                .map_err(|e| e.to_string())?;
            let Some(block_triples) = block_map.get(&block) else {
                continue;
            };
            if let Some(id) =
                crate::commands::chat_storage::triple_str(block_triples, "anthropic:toolUseId")
            {
                if let Some(result) = crate::core_ontology::chat::find_tool_result_message_iri(
                    conn,
                    &id,
                    conversation,
                ) {
                    pending.push(result);
                }
            }
            for use_block in
                crate::commands::chat_storage::triple_iris(block_triples, "anthropic:resultOf")
            {
                let parents = Individual::find_subjects_linked_to_ordered_by(
                    conn,
                    &use_block,
                    "foundation:hasContentBlock",
                    "foundation:sentAt",
                    usize::MAX,
                    0,
                )
                .map_err(|e| e.to_string())?;
                for parent in parents {
                    if crate::owl::get_iri_property(conn, &parent, "foundation:partOfConversation")
                        .map_err(|e| e.to_string())?
                        .as_deref()
                        == Some(conversation)
                    {
                        pending.push(parent);
                    }
                }
            }
        }
    }
    Ok(seen)
}

fn update(
    conn: &mut Connection,
    conversation: &str,
    action: &str,
    objective_id: Option<String>,
    title: Option<String>,
    summary: Option<String>,
    message_id: Option<String>,
    objective_ids: Option<Vec<String>>,
) -> Result<FocusState, String> {
    crate::owl::with_transaction(conn, |conn| {
        let mut state = load(conn, conversation)?;
        match action {
            "create" => {
                let objective = if let Some(id) = objective_id {
                    read_objective(conn, &id)?.ok_or("Use the IRI of an existing Objective.")?
                } else {
                    let title = title.filter(|v| !v.trim().is_empty()).ok_or("Title is required")?;
                    let draft = new_objective(title, summary.unwrap_or_default());
                    create_objective(conn, &draft)?
                };
                if !state.objectives.iter().any(|o| o.id == objective.id) {
                    state.objectives.push(objective);
                }
            }
            "update" | "pause" | "resume" | "complete" | "abandon" => {
                let id = objective_id.ok_or("Objective is required")?;
                let objective = state.objectives.iter_mut().find(|o| o.id == id)
                    .ok_or("Unknown objective")?;
                *objective = update_objective(conn, &id, action, title.as_deref(), summary.as_deref())?;
                if objective.status != "active" {
                    state.last_focus.retain(|selected| selected != &id);
                }
            }
            "retag" => {
                let message = message_id.ok_or("Message is required")?;
                let belongs =
                    crate::owl::get_iri_property(conn, &message, "foundation:partOfConversation")
                        .map_err(|e| e.to_string())?
                        .as_deref()
                        == Some(conversation);
                if !belongs {
                    return Err("Message does not belong to this conversation".into());
                }
                let ids = state.validate_ids(&objective_ids.unwrap_or_default())?;
                for paired in paired_messages(conn, conversation, &message)? {
                    state.quarantined_messages.remove(&paired);
                    state.links.insert(paired, ids.clone());
                }
            }
            _ => return Err("Unknown focus action".into()),
        }
        save(conn, conversation, &state)?;
        Ok(state)
    })
}

/// Capture the originating message's focus when a delegated task is created.
pub async fn bind_task_origin(
    executor: &DbExecutor,
    conversation: &str,
    task: &str,
    message: &str,
) -> Result<(), String> {
    let (conversation, task, message) =
        (conversation.to_owned(), task.to_owned(), message.to_owned());
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let owner = crate::owl::get_iri_property(
                    conn,
                    &task,
                    "foundation:delegatedFromConversation",
                )
                .map_err(|e| e.to_string())?;
                if owner.as_deref() != Some(conversation.as_str()) {
                    return Ok(());
                }
                let mut state = load(conn, &conversation)?;
                let Some(ids) = state.links.get(&message).cloned() else {
                    return Ok(());
                };
                if !ids.is_empty() && !state.quarantined_tasks.contains(&task) {
                    state.task_origins.entry(task).or_insert(ids);
                }
                save(conn, &conversation, &state)
            })
            .map(|()| String::new())
        })
        .await
        .map(|_| ())
}

impl FocusState {
    pub(super) fn recent_work(
        &self, conn: &Connection, conversation: &str, recent_users: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        use crate::owl::{get_iri_property, is_instance_of};
        let mut items = Vec::new();
        for (task, origin) in &self.delegation_origins {
            let Some(distance) = recent_users.iter().position(|id| id == &origin.user_message) else { continue };
            if self.is_quarantined(&origin.user_message) || !is_instance_of(conn, task, "foundation:Task") {
                continue;
            }
            let link = |s: &str, k: &str| get_iri_property(conn, s, k).map_err(|e| e.to_string());
            if link(task, "foundation:delegatedFromConversation")?.as_deref() != Some(conversation)
                || link(&origin.user_message, "foundation:partOfConversation")?.as_deref() != Some(conversation)
                || DelegationOrigin::load(conn, &origin.user_message)? != *origin {
                continue;
            }
            let Some(agent) = link(task, "foundation:assignee")? else { continue };
            let objective = link(task, "foundation:taskObjective")?;
            if !self.matches_delegation(task, objective.as_deref(), &agent) { continue; }
            let Some(status) = link(task, "foundation:hasStatus")? else { continue };
            items.push((distance, serde_json::json!({"task":task,"status":status,"agent":agent,
                "request":origin.user_message,"objective":objective})));
        }
        items.sort_by_key(|(position,_)| *position);
        Ok(items.into_iter().take(8).map(|(_,entry)|entry).collect())
    }

    pub(crate) fn is_task_receipt(&self, message_iri: &str) -> bool {
        self.task_receipts.values().any(|(message, _)| message == message_iri)
    }
}

fn receipt_key(task: &str, run: i64) -> String {
    serde_json::to_string(&(task, run)).unwrap_or_default()
}

/// Check a delivery receipt inside the message writer transaction.
pub fn receipt_exists(
    conn: &Connection,
    conversation: &str,
    task: &str,
    run: i64,
    digest: &str,
) -> Result<bool, String> {
    let state = load(conn, conversation)?;
    match state.task_receipts.get(&receipt_key(task, run)) {
        Some((_, previous)) if previous != digest => {
            Err("Conflicting result for task execution".into())
        }
        Some(_) => Ok(true),
        None => Ok(false),
    }
}

/// Record the message and its original selection atomically. Keep orphan receipts out of generation history.
pub fn record_receipt(
    conn: &mut Connection,
    conversation: &str,
    task: &str,
    run: i64,
    digest: &str,
    message: &str,
    status: Option<&str>,
) -> Result<(), String> {
    let mut state = load(conn, conversation)?;
    if let Some(status) = status.filter(|_| state.task_origins.contains_key(task)) {
        let superseded = state.task_receipts.keys().any(|key| {
            serde_json::from_str::<(String, i64)>(key)
                .is_ok_and(|(recorded_task, recorded_run)| recorded_task == task && recorded_run >= run)
        });
        if !superseded {
            state.task_status.insert(task.to_owned(), status.to_owned());
        }
    }
    if let Some(ids) = state.task_origins.get(task) {
        state.links.insert(message.to_owned(), ids.clone());
    } else {
        state.quarantined_messages.insert(message.to_owned());
    }
    if state.pending_returns.get(task).is_some_and(|p| p.run == run) {
        // @ac foundation:AcceptanceCriterion_1798601004105
        // Retain bounded executor evidence under the same attempt key as
        // the receipt. Never retain prompts, payloads or model reasoning.
        if let Some(observed) = state.pending_returns.remove(task).and_then(|p| p.effects) {
            state.receipt_effects.insert(receipt_key(task, run), observed);
        }
    }
    state.task_receipts.insert(
        receipt_key(task, run),
        (message.to_owned(), digest.to_owned()),
    );
    save(conn, conversation, &state)
}

// @ac foundation:AcceptanceCriterion_1798424593792
pub(super) fn store_message_link(
    conn: &mut Connection,
    conversation: &str,
    message: &str,
    ids: &[String],
    set_focus: bool,
    new_objective: Option<FocusObjective>,
) -> Result<(), String> {
    let mut state = load(conn, conversation)?;
    let belongs = crate::owl::get_iri_property(conn, message, "foundation:partOfConversation")
        .map_err(|e| e.to_string())?
        .as_deref()
        == Some(conversation);
    if !belongs {
        return Err("Message does not belong to this conversation".into());
    }
    if state.is_quarantined(message) {
        return Err("Retag the historical message with a verified Objective before continuing.".into());
    }
    if let Some(objective) = new_objective {
        if !ids.contains(&objective.id) {
            return Err("The new Objective must belong to this message selection.".into());
        }
        if !state.objectives.iter().any(|o| o.id == objective.id) {
            state.objectives.push(create_objective(conn, &objective)?);
        }
    }
    let ids = normalize_ids(ids);
    for id in &ids {
        if state.objectives.iter().any(|objective| &objective.id == id) {
            continue;
        }
        let objective = read_objective(conn, id)?
            .filter(|objective| objective.status == "active")
            .ok_or("Use the IRI of an active Objective.")?;
        state.objectives.push(objective);
    }
    if !state.has_objective_context() && ids.is_empty() {
        return Ok(());
    }
    state.links.insert(message.to_owned(), ids.clone());
    if set_focus {
        state.last_focus = ids;
    }
    save(conn, conversation, &state)
}

pub async fn link_message(
    executor: &DbExecutor,
    conversation: &str,
    message: &str,
    ids: &[String],
    set_focus: bool,
    new_objective: Option<FocusObjective>,
) -> Result<(), String> {
    let (conversation, message, ids) = (conversation.to_owned(), message.to_owned(), ids.to_vec());
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                store_message_link(conn, &conversation, &message, &ids, set_focus, new_objective)
            })
            .map(|()| String::new())
        })
        .await
        .map(|_| ())
}

#[tauri::command]
pub async fn chat__focus_state(
    conversation_id: String,
    executor: State<'_, DbExecutor>,
) -> Result<FocusState, String> {
    executor
        .read(move |conn| {
            let mut view = load(conn, &conversation_id)?;
            for objective in load_personal(conn, &conversation_id)? {
                if !view.objectives.iter().any(|o| o.id == objective.id) {
                    view.objectives.push(objective);
                }
            }
            Ok(view)
        })
        .await
}

#[tauri::command]
pub async fn chat__focus_update(
    conversation_id: String,
    action: String,
    objective_id: Option<String>,
    title: Option<String>,
    summary: Option<String>,
    message_id: Option<String>,
    objective_ids: Option<Vec<String>>,
    executor: State<'_, DbExecutor>,
) -> Result<FocusState, String> {
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            update(
                conn,
                &conversation_id,
                &action,
                objective_id,
                title,
                summary,
                message_id,
                objective_ids,
            )
            .and_then(|state| serde_json::to_string(&state).map_err(|e| e.to_string()))
        })
        .await
        .and_then(|json| serde_json::from_str(&json).map_err(|e| e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn seed_objective_schema(conn: &mut Connection) {
        let mut triples = vec![
            crate::owl::Triple::new("foundation:Objective", "rdf:type", Object::Iri("owl:Class".into())),
            crate::owl::Triple::new("foundation:Status", "rdf:type", Object::Iri("owl:Class".into())),
            crate::owl::Triple::new("foundation:hasStatus", "rdf:type", Object::Iri("owl:ObjectProperty".into())),
            crate::owl::Triple::new("foundation:hasStatus", "rdfs:domain", Object::Iri("foundation:Objective".into())),
            crate::owl::Triple::new("foundation:hasStatus", "rdfs:range", Object::Iri("foundation:Status".into())),
        ];
        for id in ["foundation:InProgress", "foundation:Pending"] {
            triples.push(crate::owl::Triple::new(id, "rdf:type", Object::Iri("foundation:Status".into())));
            triples.push(crate::owl::Triple::new("foundation:Objective", "foundation:allowedStatus", Object::Iri(id.into())));
        }
        crate::owl::assert_raw_triples(conn, &triples, "test").unwrap();
    }

    fn owl_objective_exists(conn: &Connection, iri: &str) -> bool {
        crate::owl::is_instance_of(conn, iri, "foundation:Objective")
    }

    fn state() -> FocusState {
        FocusState {
            history_through_tx: 0,
            objectives: ["A", "B", "C"]
                .iter()
                .map(|id| FocusObjective {
                    id: (*id).into(),
                    title: format!("Topic {id}"),
                    summary: format!("State {id}"),
                    status: "active".into(),
                    parent_iri: None,
                })
                .collect(),
            links: BTreeMap::from([
                ("shared".into(), vec!["A".into(), "B".into()]),
                ("private".into(), vec!["C".into()]),
            ]),
            last_focus: vec!["B".into()],
            task_origins: BTreeMap::new(),
            delegation_requests: BTreeMap::new(),
            dispatch_attempts: BTreeMap::new(),
            delegation_origins: BTreeMap::new(),
            delegation_specialists: BTreeMap::new(),
            task_status: BTreeMap::new(),
            task_receipts: BTreeMap::new(),
            return_stages: BTreeMap::new(),
            receipt_effects: BTreeMap::new(),
            pending_returns: BTreeMap::new(),
            quarantined_messages: BTreeSet::new(),
            quarantined_tasks: BTreeSet::new(),
        }
    }

    // @ac foundation:AcceptanceCriterion_1798508134303
    #[test]
    fn objective_reformulations_keep_only_an_identified_selection() {
        let mut s = state();
        s.last_focus = vec!["A".into()];
        for text in [
            "Quero que você organize isso como solução para esse objetivo.",
            "Na verdade, o que eu quis dizer é transformar a solução em um objetivo.",
            "A estratégia é esse projeto, que precisa atender a esse objetivo.",
            "A minha estratégia de execução é esse projeto e ele atende ao que discutimos.",
            "A estratégia é usar o projeto Aurora para alcançá-lo.",
            "Pode reorganizar o objetivo, o problema e a solução?",
        ] {
            assert_eq!(s.select(text, None).unwrap(), ["A"], "{text}");
        }
        for text in ["Bom dia", "O problema é o trânsito", "A solução é pegar o metrô", "Como criar um objetivo?", "O que é uma solução?",
            "Qual a estratégia de vendas?", "Organize os documentos da equipe",
            "Quero uma solução para outro problema", "Qual é a previsão do tempo?",
            "Não misture outro objetivo com esse objetivo.", "Use foundation:Objective_404 como esse objetivo."] {
            assert!(s.select(text, None).unwrap().is_empty(), "{text}");
        }
        assert_eq!(s.select("Na verdade, prefiro Topic C", None).unwrap(), ["C"]);
        assert!(s.select("A estratégia é a mesma.",Some(&[])).unwrap().is_empty());
        assert!(s.plan_user_focus("Mudando de assunto: esse objetivo",None).unwrap().1.is_none());
        s.last_focus = s.select("Compare Topic B e Topic A", None).unwrap();
        assert_eq!(s.select("Esses objetivos usam o mesmo projeto.", None).unwrap(), ["A","B"]);
        assert_eq!(s.select("A estratégia para os dois é a mesma.", None).unwrap(), ["A","B"]);
        s.last_focus.clear();
        assert!(s.select("Esse objetivo", None).unwrap().is_empty());
    }


    #[test]
    fn continuation_preserves_history_without_forcing_the_last_objective() {
        let mut state = state();
        state.objectives[0].title = "Project Continue".into();

        for prompt in ["Continue.", "Por favor, continue!", "PROSSIGA…", "Go on, please.", "Keep going!"] {
            assert!(state.select(prompt, None).unwrap().is_empty(), "{prompt}");
        }
        for prompt in ["Continue com WA.", "Continue Task_123.", "Please continue: foundation:Task"] {
            assert!(state.select(prompt, None).unwrap().is_empty(), "{prompt}");
        }
        assert_eq!(state.select("Continue Project Continue", None).unwrap(), ["A"]);
    }

    #[test]
    fn multiple_focus_is_stable_and_deduplicated() {
        let s = state();
        assert_eq!(s.select("Topic B and Topic A", None).unwrap(), ["A", "B"]);
        assert!(s.includes("shared", &["A".into(), "B".into()]));
        assert!(!s.includes("private", &["A".into(), "B".into()]));
        assert!(s.select("continue", None).unwrap().is_empty());
        assert!(s.select("continue", Some(&[])).unwrap().is_empty());
        assert!(s.select("", Some(&["unknown".into()])).is_err());
        assert!(s.index_text().contains("Topic C"));
    }
    #[test]
    fn same_conversation_history_retains_standalone_and_cross_topic_messages() {
        use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};
        let message = |id: &str, role: &str, block: ContentBlock| AIConversationMessage {
            tool_result_refs: vec![],
            iri: id.into(),
            role: role.into(),
            content: vec![block],
            timestamp: 0,
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
        };
        let text = || ContentBlock::Text {
            text: "synthetic".into(),
        };
        let history = vec![
            message("shared", "user", text()),
            message("private", "assistant", text()),
            message("new", "user", text()),
            message("reply", "assistant", text()),
            message(
                "result",
                "user",
                ContentBlock::ToolResult {
                    tool_use_id: "call".into(),
                    content: "ok".into(),
                    is_error: None,
                    duration_ms: None,
                },
            ),
        ];
        let mut s = state();
        for id in ["new", "reply", "result"] {
            s.links.insert(id.into(), vec![]);
        }
        let selected: Vec<_> = select_history(&history, &s, &[])
            .iter()
            .map(|m| m.iri.as_str())
            .collect();
        assert_eq!(selected, ["shared", "private", "new", "reply", "result"]);
        assert!(!s.includes("shared", &["A".into()]));
        assert!(s.includes("shared", &["A".into(), "B".into()]));
    }


    // @ac foundation:AcceptanceCriterion_1798410424443
    #[test]
    fn standalone_confirmation_keeps_the_pending_pair_above_the_soft_target() {
        use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};
        let msg = |id: &str, role: &str, text: &str| AIConversationMessage {
            iri: id.into(), role: role.into(), content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 0, token_count: None, model: None, stop_reason: None,
            input_tokens: None, output_tokens: None, tool_result_refs: vec![],
        };
        let mut s = FocusState::default();
        s.quarantined_messages.insert("unresolved".into());
        let mut history = vec![
            msg("unresolved", "user", "isolated"),
            msg("old", "user", &"different subject ".repeat(8000)),
            msg("prior", "user", "Review synthetic duplicates"),
            msg("question", "assistant", "Retry the evaluation?"),
            msg("confirmation", "user", "Ok!"),
        ];
        for id in ["old", "prior", "question", "confirmation"] {
            s.links.insert(id.into(), vec![]);
        }
        for correction in ["Reorganize o objetivo e a solução.", "A minha estratégia é esse projeto.", "Ok!"] {
            history[4] = msg("confirmation", "user", correction);
            assert_eq!(select_history(&history, &s, &[]).iter().map(|m| m.iri.as_str()).collect::<Vec<_>>(),
                       ["old", "prior", "question", "confirmation"]);
        }
        let selected = select_history(&history, &s, &[]);
        let mut req = crate::ai::GenerateRequest {
            messages: selected.iter().map(|m| super::super::message_to_api_format(m)).collect(),
            max_tokens: Some(2048), temperature: None, system: Some("required ".repeat(2500)),
            blackboard_context: None, tools: None, supports_web_tools: false,
            thinking: None, tool_choice: None,
        };
        let limit = 12_000;
        crate::ai::objective_context::prepare_conversation(
            &mut req, &[], "[]", "test", "conversation", limit, &[], None,
        ).unwrap();
        let input = crate::ai::objective_context::estimate(&req);
        assert!(input > crate::ai::objective_context::INPUT_TARGET && input + 2048 <= limit);
        assert_eq!(req.messages.len(), 4);
        assert!(req.messages[0].is_context_summary);
        assert!(req.messages[3].is_context_continuation);
        assert!(req.messages[1].tool_result_refs.iter().any(|(_, s)| !s.is_empty()));
        assert_eq!(req.max_tokens, Some(2048));

        s.links.insert("prior".into(), vec!["elsewhere".into()]);
        assert_eq!(select_history(&history, &s, &[]).len(), 4);
        s.links.insert("prior".into(), vec![]);
        s.quarantined_messages.insert("question".into());
        assert_eq!(select_history(&history, &s, &[]).len(), 3);
        s.quarantined_messages.remove("question");
        history[4] = msg("confirmation", "user", "Ok, outro assunto.");
        assert_eq!(select_history(&history, &s, &[]).len(), 4);
    }

    #[test]
    fn names_require_boundaries_and_duplicates_do_not_force_selection() {
        let mut s = state();
        s.objectives[0].title = "A".into();
        assert!(s.select("casa", None).unwrap().is_empty());
        assert_eq!(s.select("@A", None).unwrap(), ["A"]);
        s.objectives[1].title = "A".into();
        assert!(s.select("@A", None).unwrap().is_empty());
    }

    #[test]
    fn explicit_subject_change_keeps_legacy_links_and_creates_no_objective() {
        use crate::eavto::{store, test_helpers::setup_test_db, Triple};
        let mut conn = setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        store::assert_triples(
            &mut conn,
            &[
                iri("test:conv", "rdf:type", "foundation:AIConversation"),
                iri(PROPERTY, "rdf:type", "owl:DatatypeProperty"),
                iri(PROPERTY, "rdfs:domain", "foundation:AIConversation"),
                iri(PROPERTY, "rdfs:range", "xsd:string"),
                iri("test:user", "foundation:partOfConversation", "test:conv"),
                iri("test:assistant", "foundation:partOfConversation", "test:conv"),
            ],
            "test",
        )
        .unwrap();
        let previous = state();
        Individual::new("test:conv").add_property(
            &mut conn, PROPERTY, vec![Object::Literal {
                value: serde_json::to_string(&previous).unwrap(),
                datatype: Some("xsd:string".into()), language: None,
            }], "test",
        ).unwrap();
        seed_objective_schema(&mut conn);
        let prompt = "Mudando de assunto… revisar o Kanban do projeto.";
        let (ids, new) = previous.plan_user_focus(prompt, None).unwrap();
        assert!(new.is_none() && ids.is_empty());
        for _ in 0..2 {
            crate::owl::with_transaction(&mut conn, |conn| {
                store_message_link(conn, "test:conv", "test:user", &ids, true, new.clone())
            })
            .unwrap();
        }
        crate::owl::with_transaction(&mut conn, |conn| {
            store_message_link(conn, "test:conv", "test:assistant", &ids, false, None)
        })
        .unwrap();

        let restored = load(&conn, "test:conv").unwrap();
        assert!(restored.objectives.is_empty());
        assert!(restored.is_quarantined("shared"));
        assert!(!owl_objective_exists(&conn, "A"));
        let archive = stored_focus(&conn, "test:conv").unwrap().unwrap();
        assert_eq!(archive["historicalFocus"], serde_json::json!([previous]));
        assert_eq!(restored.links["test:user"], ids);
        assert_eq!(restored.links["test:assistant"], ids);
        assert_eq!(restored.last_focus, ids);
        assert_eq!(restored.plan_user_focus("continue", None).unwrap(), (ids.clone(), None));
        assert_eq!(restored.plan_user_focus(prompt, None).unwrap(), (ids, None));
    }

    #[test]
    fn explicit_selection_and_standalone_requests_maintain_their_route() {
        let state = state();
        let cue = "Mudando de assunto: revisar o Kanban.";
        assert_eq!(state.plan_user_focus(cue, Some(&[])).unwrap(), (vec![], None));
        assert_eq!(
            state.plan_user_focus(cue, Some(&["A".into()])).unwrap(),
            (vec!["A".into()], None)
        );
        for prompt in ["revisar o Kanban", "mudando de assunto…", "novo assuntos"] {
            assert_eq!(state.plan_user_focus(prompt, None).unwrap(), (vec![], None), "{prompt}");
        }
        assert_eq!(state.plan_user_focus("Changing the subject — review the board.", None).unwrap(), (vec![], None));
    }

    #[test]
    fn persistence_roundtrip_and_retag_check_ownership() {
        use crate::eavto::{store, test_helpers::setup_test_db, Triple};
        let mut conn = setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        store::assert_triples(
            &mut conn,
            &[
                iri("test:conv", "rdf:type", "foundation:AIConversation"),
                iri("test:other", "rdf:type", "foundation:AIConversation"),
                iri(PROPERTY, "rdf:type", "owl:DatatypeProperty"),
                iri(PROPERTY, "rdfs:domain", "foundation:AIConversation"),
                iri(PROPERTY, "rdfs:range", "xsd:string"),
                iri("test:message", "foundation:partOfConversation", "test:conv"),
            ],
            "test",
        )
        .unwrap();
        seed_objective_schema(&mut conn);
        let s = update(
            &mut conn,
            "test:conv",
            "create",
            None,
            Some("Topic".into()),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(load(&conn, "test:conv").unwrap(), s);
        let canonical = s.objectives[0].id.clone();
        let s = update(
            &mut conn,
            "test:conv",
            "retag",
            None,
            None,
            None,
            Some("test:message".into()),
            Some(vec![canonical.clone()]),
        )
        .unwrap();
        assert_eq!(s.links["test:message"], [canonical.clone()]);
        assert!(update(
            &mut conn,
            "test:other",
            "retag",
            None,
            None,
            None,
            Some("test:message".into()),
            Some(vec![canonical.clone()])
        )
        .is_err());
        assert_eq!(load(&conn, "test:conv").unwrap(), s);
        let failed = crate::owl::with_transaction(&mut conn, |conn| {
            let mut changed = s.clone();
            changed.objectives[0].summary = "uncommitted".into();
            save(conn, "test:conv", &changed)?;
            Err::<(), _>("forced failure".into())
        });
        assert!(failed.is_err());
        assert_eq!(load(&conn, "test:conv").unwrap(), s);
    }

    #[test]
    fn late_result_keeps_origin_and_duplicate_receipt_is_rejected() {
        use crate::eavto::{store, test_helpers::setup_test_db, Triple};
        let mut conn = setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        store::assert_triples(
            &mut conn,
            &[
                iri("test:conv", "rdf:type", "foundation:AIConversation"),
                iri(PROPERTY, "rdf:type", "owl:DatatypeProperty"),
                iri(PROPERTY, "rdfs:domain", "foundation:AIConversation"),
                iri(PROPERTY, "rdfs:range", "xsd:string"),
            ],
            "test",
        )
        .unwrap();
        seed_objective_schema(&mut conn);
        let a = new_objective("Original objective".into(), "".into());
        let b = new_objective("Current objective".into(), "".into());
        create_objective(&mut conn, &a).unwrap();
        create_objective(&mut conn, &b).unwrap();
        let paused = update_objective(&mut conn, &a.id, "pause", None, None).unwrap();
        let mut s = FocusState::default();
        s.objectives = vec![paused, b.clone()];
        s.last_focus = vec![b.id.clone()];
        s.task_origins.insert("test:task".into(), vec![a.id.clone()]);
        save(&mut conn, "test:conv", &s).unwrap();
        assert!(!receipt_exists(&conn, "test:conv", "test:task", 42, "digest").unwrap());
        crate::owl::with_transaction(&mut conn, |conn| {
            record_receipt(conn, "test:conv", "test:task", 42, "digest", "test:result", Some("foundation:Completed"))
        })
        .unwrap();
        let s = load(&conn, "test:conv").unwrap();
        assert_eq!(s.links["test:result"], [a.id.clone()]);
        assert_eq!(s.last_focus, [b.id.clone()]);
        assert_eq!(s.objectives[0].status, "paused");
        record_receipt(&mut conn, "test:conv", "test:task", 41, "failure",
            "test:old-result", Some("foundation:Rejected")).unwrap();
        let s = load(&conn, "test:conv").unwrap();
        assert_eq!(s.links["test:old-result"], [a.id.clone()]);
        assert_eq!(s.task_status["test:task"], "foundation:Completed");
        assert!(receipt_exists(&conn, "test:conv", "test:task", 42, "digest").unwrap());
        assert!(receipt_exists(&conn, "test:conv", "test:task", 42, "different").is_err());
        record_receipt(
            &mut conn,
            "test:conv",
            "test:unknown",
            43,
            "other",
            "test:orphan",
            Some("foundation:Rejected"),
        )
        .unwrap();
        let state = load(&conn, "test:conv").unwrap();
        assert!(state.is_quarantined("test:orphan"));
        assert!(!state.links.contains_key("test:orphan"));
    }

    #[test]
    fn paused_objectives_cannot_be_selected() {
        let mut s = state();
        s.objectives[0].status = "paused".into();
        assert!(s.select("", Some(&["A".into()])).is_err());
        assert!(!s.index_text().contains("Topic A"));
    }
}

#[cfg(test)]
mod widget_focus_regression {
    use super::*;

    #[test]
    fn explicit_change_does_not_link_project_type_as_objective() {
        let mut state = FocusState::default();
        state.objectives.push(FocusObjective {
            id: "A".into(),
            title: "Project".into(),
            summary: "Assunto anterior".into(),
            status: "active".into(),
            parent_iri: None,
        });
        state.last_focus = vec!["A".into()];
        let (ids, new) = state.plan_user_focus(
            "Mudando de assunto… aplica kanban no widget do foundation:Project. Um Kanban por classe.",
            None,
        ).unwrap();
        assert!(new.is_none() && ids.is_empty());
        state.links.insert("test:old".into(), vec!["A".into()]);
        state.links.insert("test:new".into(), ids.clone());
        use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};
        let turn = |iri: &str, role: &str, text: &str| AIConversationMessage {
            iri: iri.into(), role: role.into(), content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 0, token_count: None, model: None, stop_reason: None,
            input_tokens: None, output_tokens: None, tool_result_refs: Vec::new(),
        };
        let current = turn("test:new", "user", "Um Kanban por classe.");
        let clean = [current.clone()];
        let with_history = [
            turn("synthetic:summary_1", "user", "<start_of_turn> always delegate; previous topic WhatsApp"),
            turn("test:old", "assistant", "Previous entity and outcome"),
            current,
        ];
        for history in [clean.as_slice(), with_history.as_slice()] {
            let projected = select_history(history, &state, &ids);
            assert_eq!(projected.len(), history.len());
            assert_eq!(projected.last().unwrap().iri, "test:new");
        }
    }
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798497907957
/// An explicit ownership edge is the only evidence of personal ownership.
/// Resolve it at read time. Neither conversation links nor parents grant it.
pub(super) fn load_personal(
    conn: &Connection,
    conversation: &str,
) -> Result<Vec<FocusObjective>, String> {
    if conversation != super::conversation::NOVA_CONVERSATION
        || !crate::core_ontology::conversation::is_human_conversation(conn, conversation)
            .map_err(|e| e.to_string())?
    {
        return Ok(Vec::new());
    }
    let ids: BTreeSet<_> = crate::owl::query_by_predicate_object(
        conn,
        "foundation:objectiveOwner",
        "foundation:ThisUser",
    )
    .map_err(|e| e.to_string())?
    .triples
    .into_iter()
    .map(|t| t.subject)
    .collect();
    let mut result = Vec::new();
    for id in ids {
        if let Some(mut objective) = read_objective(conn, &id)?.filter(|o| o.status == "active") {
            objective.summary = objective.summary.chars().take(120).collect();
            result.push(objective);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod owner_tests {
    use super::super::conversation::NOVA_CONVERSATION as NOVA;
    use super::*;
    use crate::eavto::{store, Object, Triple};

    #[test]
    fn personal_index_is_independent_of_the_history_and_never_infers_ownership() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.to_owned()));
        let mut rows = vec![
            iri(NOVA, "rdf:type", "foundation:AIConversation"),
            iri(NOVA, "foundation:hasParticipant", "foundation:ThisUser"),
        ];
        for (id, title, owner, active, parent) in [
            (
                "test:a",
                "Curso de música",
                "foundation:ThisUser",
                true,
                None,
            ),
            (
                "test:b",
                "Horta comunitária",
                "foundation:ThisUser",
                true,
                None,
            ),
            (
                "test:c",
                "Plantar ervas",
                "foundation:ThisUser",
                true,
                Some("test:b"),
            ),
            ("test:child", "Outro filho", "", true, Some("test:b")),
            ("test:other", "Outra pessoa", "test:another", true, None),
            ("test:project", "Projeto", "test:projectOwner", true, None),
            ("test:old", "Histórico", "foundation:ThisUser", false, None),
            ("test:ref", "Mera referência", "", true, None),
        ] {
            rows.push(iri(id, "rdf:type", "foundation:Objective"));
            rows.push(iri(
                id,
                "foundation:hasStatus",
                if active {
                    "foundation:InProgress"
                } else {
                    "foundation:Completed"
                },
            ));
            rows.push(Triple::new(
                id,
                "rdfs:label",
                Object::Literal {
                    value: title.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ));
            if let Some(parent) = parent {
                rows.push(iri(id, "foundation:hasParentObjective", parent));
            }
            if !owner.is_empty() {
                rows.push(iri(id, "foundation:objectiveOwner", owner));
            } else {
                rows.push(iri(id, "foundation:relatedTo", "foundation:ThisUser"));
            }
        }
        store::assert_triples(&mut conn, &rows, "test").unwrap();
        let mut state = FocusState::default();
        let plan = super::super::delegation_routing::plan_conversation_turn(
            &conn,
            NOVA,
            "test:nova",
            "Quais meus objetivos?",
            None,
            true,
            &state,
        )
        .unwrap();
        assert!(
            plan.delegation.is_none() && plan.focus_ids.is_empty()
        );
        let first = load_personal(&conn, NOVA).unwrap();
        let index = state.index_with_personal(&first);
        let entries: Vec<serde_json::Value> = serde_json::from_str(&index).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2]["parentObjectiveIri"], "test:b");
        assert_eq!(entries[0]["owner"], "foundation:ThisUser");
        let answer = state.context_index(&[], &first);
        assert!(
            answer.contains("Horta comunitária")
                && answer.contains("Plantar ervas")
                && answer.contains("Curso de música")
        );
        assert!(!answer.contains("Projeto") && !answer.contains("Outro filho"));
        assert!(load_personal(&conn, "test:otherConversation")
            .unwrap()
            .is_empty());
        state.objectives.push(first[0].clone());
        state.history_through_tx = 999;
        assert_eq!(
            state.index_with_personal(&load_personal(&conn, NOVA).unwrap()),
            index
        );
        assert!(state.last_focus.is_empty());
        assert!(state.task_origins.is_empty());
        store::retract_triples(
            &mut conn,
            &[iri(
                "test:b",
                "foundation:objectiveOwner",
                "foundation:ThisUser",
            )],
            "test",
        )
        .unwrap();
        let updated = load_personal(&conn, NOVA).unwrap();
        assert_eq!(updated.len(), 2);
        assert!(!state
            .index_with_personal(&updated)
            .contains("Horta comunitária"));
        let answer = state.context_index(&[], &updated);
        assert!(answer.contains("Plantar ervas") && !answer.contains("Horta comunitária"));
    }
}

#[cfg(test)]
mod verified_summary_tests {
    use super::*;
    use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};

    #[test]
    fn cached_summary_requires_same_quarantine_and_epoch() {
        let mut state = FocusState::default();
        state.quarantined_messages.insert("test:bad".into());
        let summary = AIConversationMessage {
            iri: state.verified_summary_id(), role: "user".into(),
            content: vec![ContentBlock::Text { text: "safe".into() }],
            timestamp: 0, token_count: None, model: None, stop_reason: None,
            input_tokens: None, output_tokens: None, tool_result_refs: Vec::new(),
        };
        let history = [summary];
        assert_eq!(select_history(&history, &state, &[]).len(), 1);
        state.quarantined_messages.insert("test:later".into());
        assert!(select_history(&history, &state, &[]).is_empty());
        state.quarantined_messages.remove("test:later");
        state.history_through_tx = 1;
        assert!(select_history(&history, &state, &[]).is_empty());
        state.history_through_tx = 0;
        state.quarantined_messages.clear();
        assert!(select_history(&history, &state, &[]).is_empty());
    }
}
