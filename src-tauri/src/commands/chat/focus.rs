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

const PROPERTY: &str = "foundation:conversationFocusState";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusObjective {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
}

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
    pub objectives: Vec<FocusObjective>,
    pub links: BTreeMap<String, Vec<String>>,
    pub last_focus: Vec<String>,
    #[serde(default)]
    pub task_origins: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub delegation_requests: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub delegation_origins: BTreeMap<String, DelegationOrigin>,
    #[serde(default)]
    pub task_status: BTreeMap<String, String>,
    #[serde(default)]
    pub task_receipts: BTreeMap<String, (String, String)>,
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

fn normalize_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

impl FocusState {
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
            return Err("Ambiguous objective name. Select the intended objective.".into());
        }
        let matches: Vec<String> = names.into_values().flatten().collect();
        if !matches.is_empty() {
            return Ok(normalize_ids(&matches));
        }
        if super::subconscious::is_plain_continuation(&text) {
            return self.validate_ids(&self.last_focus);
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
        let Some(topic) = explicit_new_topic(text).filter(|_| explicit.is_none()) else {
            return Ok((self.select(text, explicit)?, None));
        };
        Ok(self.plan_work_focus(topic))
    }

    pub(super) fn plan_work_focus(&self, topic: &str) -> (Vec<String>, Option<FocusObjective>) {
        let topic = topic.trim();
        let title: String = topic.lines().next().unwrap_or(topic).chars().take(96).collect();
        let summary: String = topic.chars().take(240).collect();
        if let Some(existing) = self.objectives.iter().find(|objective| {
            objective.status == "active" && objective.title == title
                && objective.summary == summary
        }) {
            return (vec![existing.id.clone()], None);
        }
        let objective = FocusObjective {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            summary,
            status: "active".into(),
        };
        (vec![objective.id.clone()], Some(objective))
    }

    pub fn index_text(&self) -> String {
        let mut active: Vec<_> = self
            .objectives
            .iter()
            .filter(|o| o.status == "active")
            .collect();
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
                serde_json::json!({"id": objective.id, "title": objective.title,
                "summary": objective.summary, "status": objective.status, "tasks": counts})
            })
            .collect();
        serde_json::to_string(&entries).unwrap_or_else(|_| "[]".into())
    }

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
    // Legacy messages and summaries are never implicitly assigned to an objective.
    let current = history.iter().rposition(|message| {
        message.role == "user"
            && !message.iri.starts_with("synthetic:")
            && message.content.iter().any(|block| {
                !matches!(
                    block,
                    crate::commands::chat_storage::ContentBlock::ToolResult { .. }
                )
            })
    });
    history
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            let standalone = ids.is_empty()
                && current.is_some_and(|start| index >= start)
                && (state.links.get(&message.iri).is_some_and(Vec::is_empty)
                    || (state.objectives.is_empty() && !state.links.contains_key(&message.iri)));
            if state.includes(&message.iri, ids) || standalone {
                Some(message)
            } else {
                None
            }
        })
        .collect()
}

pub fn load(conn: &Connection, conversation: &str) -> Result<FocusState, String> {
    if !crate::core_ontology::conversation::is_active_conversation(conn, conversation) {
        return Err("Conversation is unavailable".into());
    }
    match crate::owl::get_literal_property(conn, conversation, PROPERTY) {
        Ok(Some(value)) if !value.is_empty() => serde_json::from_str(&value)
            .map_err(|e| format!("Invalid conversation focus state: {e}")),
        Ok(_) => Ok(FocusState::default()),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn save(conn: &mut Connection, conversation: &str, state: &FocusState) -> Result<(), String> {
    let value = serde_json::to_string(state).map_err(|e| e.to_string())?;
    Individual::clear_property(conn, conversation, PROPERTY, "ai").map_err(|e| e.to_string())?;
    Individual::new(conversation)
        .add_property(
            conn,
            PROPERTY,
            vec![Object::Literal {
                value,
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            "ai",
        )
        .map_err(|e| e.to_string())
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
                let title = title
                    .filter(|v| !v.trim().is_empty())
                    .ok_or("Title is required")?;
                let id = objective_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                if state.objectives.iter().any(|o| o.id == id) {
                    return Err("Objective already exists".into());
                }
                state.objectives.push(FocusObjective {
                    id,
                    title,
                    summary: summary.unwrap_or_default(),
                    status: "active".into(),
                });
            }
            "update" | "pause" | "resume" | "complete" | "abandon" => {
                let id = objective_id.ok_or("Objective is required")?;
                let o = state
                    .objectives
                    .iter_mut()
                    .find(|o| o.id == id)
                    .ok_or("Unknown objective")?;
                if action == "update" {
                    if let Some(t) = title {
                        if t.trim().is_empty() {
                            return Err("Title is empty".into());
                        }
                        o.title = t;
                    }
                    if let Some(s) = summary {
                        o.summary = s;
                    }
                } else {
                    o.status = match action {
                        "pause" => "paused",
                        "resume" => "active",
                        "complete" => "completed",
                        _ => "abandoned",
                    }
                    .into();
                    if o.status != "active" {
                        state.last_focus.retain(|v| v != &id);
                    }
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
                state.task_origins.insert(task, ids);
                save(conn, &conversation, &state)
            })
            .map(|()| String::new())
        })
        .await
        .map(|_| ())
}

/// Update derived progress only for a task with a recorded origin. Never change objective status.
pub async fn record_task_status(
    executor: &DbExecutor,
    conversation: &str,
    task: &str,
    status: &str,
) -> Result<(), String> {
    let (conversation, task, status) =
        (conversation.to_owned(), task.to_owned(), status.to_owned());
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            crate::owl::with_transaction(conn, |conn| {
                let mut state = load(conn, &conversation)?;
                if !state.task_origins.contains_key(&task)
                    || state.task_status.get(&task) == Some(&status)
                {
                    return Ok(());
                }
                state.task_status.insert(task, status);
                save(conn, &conversation, &state)
            })
            .map(|()| String::new())
        })
        .await
        .map(|_| ())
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
    if state.objectives.is_empty() {
        return Ok(false);
    }
    match state.task_receipts.get(&receipt_key(task, run)) {
        Some((_, previous)) if previous != digest => {
            Err("Conflicting result for task execution".into())
        }
        Some(_) => Ok(true),
        None => Ok(false),
    }
}

/// Record the message and its original focus atomically. An orphan gets no focus.
pub fn record_receipt(
    conn: &mut Connection,
    conversation: &str,
    task: &str,
    run: i64,
    digest: &str,
    message: &str,
) -> Result<(), String> {
    let mut state = load(conn, conversation)?;
    if state.objectives.is_empty() {
        return Ok(());
    }
    let ids = state.task_origins.get(task).cloned().unwrap_or_default();
    state.links.insert(message.to_owned(), ids);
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
    if let Some(objective) = new_objective {
        if !state.objectives.iter().any(|o| o.id == objective.id) {
            state.objectives.push(objective);
        }
    }
    let ids = normalize_ids(ids);
    if ids
        .iter()
        .any(|id| !state.objectives.iter().any(|o| &o.id == id))
    {
        return Err("Unknown objective".into());
    }
    if state.objectives.is_empty() && ids.is_empty() {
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
        .read(move |conn| load(conn, &conversation_id))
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
    fn state() -> FocusState {
        FocusState {
            objectives: ["A", "B", "C"]
                .iter()
                .map(|id| FocusObjective {
                    id: (*id).into(),
                    title: format!("Topic {id}"),
                    summary: format!("State {id}"),
                    status: "active".into(),
                })
                .collect(),
            links: BTreeMap::from([
                ("shared".into(), vec!["A".into(), "B".into()]),
                ("private".into(), vec!["C".into()]),
            ]),
            last_focus: vec!["B".into()],
            task_origins: BTreeMap::new(),
            delegation_requests: BTreeMap::new(),
            delegation_origins: BTreeMap::new(),
            task_status: BTreeMap::new(),
            task_receipts: BTreeMap::new(),
        }
    }
    #[test]
    fn continuation_without_new_subject_keeps_the_last_focus() {
        let mut state = state();
        state.objectives[0].title = "Project Continue".into();

        for prompt in ["Continue.", "Por favor, continue!", "PROSSIGA…", "Go on, please.", "Keep going!"] {
            assert_eq!(state.select(prompt, None).unwrap(), ["B"], "{prompt}");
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
        assert_eq!(s.select("continue", None).unwrap(), ["B"]);
        assert!(s.select("continue", Some(&[])).unwrap().is_empty());
        assert!(s.select("", Some(&["unknown".into()])).is_err());
        assert!(s.index_text().contains("Topic C"));
    }
    #[test]
    fn standalone_and_shared_messages_do_not_leak() {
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
        assert_eq!(selected, ["new", "reply", "result"]);
        assert!(!s.includes("shared", &["A".into()]));
        assert!(s.includes("shared", &["A".into(), "B".into()]));
    }

    #[test]
    fn names_require_boundaries_and_duplicates_require_selection() {
        let mut s = state();
        s.objectives[0].title = "A".into();
        assert!(s.select("casa", None).unwrap().is_empty());
        assert_eq!(s.select("@A", None).unwrap(), ["A"]);
        s.objectives[1].title = "A".into();
        assert!(s.select("@A", None).is_err());
    }

    #[test]
    fn explicit_subject_change_creates_and_links_a_single_new_objective() {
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
        save(&mut conn, "test:conv", &previous).unwrap();
        let prompt = "Mudando de assunto… revisar o Kanban do projeto.";
        let (ids, new) = previous.plan_user_focus(prompt, None).unwrap();
        assert_eq!(new.as_ref().unwrap().title, "revisar o Kanban do projeto.");
        assert!(!previous.last_focus.contains(&ids[0]));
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
        assert_eq!(restored.objectives.len(), previous.objectives.len() + 1);
        assert_eq!(&restored.objectives[..previous.objectives.len()], previous.objectives);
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
        assert_eq!(
            state.plan_user_focus("Changing the subject — review the board.", None)
                .unwrap().1.unwrap().title,
            "review the board."
        );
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
        let s = update(
            &mut conn,
            "test:conv",
            "create",
            Some("A".into()),
            Some("Topic".into()),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(load(&conn, "test:conv").unwrap(), s);
        let s = update(
            &mut conn,
            "test:conv",
            "retag",
            None,
            None,
            None,
            Some("test:message".into()),
            Some(vec!["A".into()]),
        )
        .unwrap();
        assert_eq!(s.links["test:message"], ["A"]);
        assert!(update(
            &mut conn,
            "test:other",
            "retag",
            None,
            None,
            None,
            Some("test:message".into()),
            Some(vec!["A".into()])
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
        let mut s = state();
        s.objectives[0].status = "paused".into();
        s.task_origins.insert("test:task".into(), vec!["A".into()]);
        save(&mut conn, "test:conv", &s).unwrap();
        assert!(!receipt_exists(&conn, "test:conv", "test:task", 42, "digest").unwrap());
        crate::owl::with_transaction(&mut conn, |conn| {
            record_receipt(conn, "test:conv", "test:task", 42, "digest", "test:result")
        })
        .unwrap();
        let s = load(&conn, "test:conv").unwrap();
        assert_eq!(s.links["test:result"], ["A"]);
        assert_eq!(s.last_focus, ["B"]);
        assert_eq!(s.objectives[0].status, "paused");
        assert!(receipt_exists(&conn, "test:conv", "test:task", 42, "digest").unwrap());
        assert!(receipt_exists(&conn, "test:conv", "test:task", 42, "different").is_err());
        record_receipt(
            &mut conn,
            "test:conv",
            "test:unknown",
            43,
            "other",
            "test:orphan",
        )
        .unwrap();
        assert!(load(&conn, "test:conv").unwrap().links["test:orphan"].is_empty());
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
    fn explicit_change_with_old_objective_name_opens_new_focus() {
        let mut state = FocusState::default();
        state.objectives.push(FocusObjective {
            id: "A".into(),
            title: "Project".into(),
            summary: "Assunto anterior".into(),
            status: "active".into(),
        });
        state.last_focus = vec!["A".into()];
        let (ids, new) = state.plan_user_focus(
            "Mudando de assunto… aplica kanban no widget do foundation:Project. Um Kanban por classe.",
            None,
        ).unwrap();
        assert!(new.is_some());
        assert_ne!(ids, ["A"]);
        state.objectives.push(new.unwrap());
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
            assert_eq!(projected.iter().map(|msg| msg.iri.as_str()).collect::<Vec<_>>(), ["test:new"]);
        }
    }
}
