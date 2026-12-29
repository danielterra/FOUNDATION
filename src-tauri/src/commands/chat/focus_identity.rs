// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798476348297
use crate::owl::{self, Connection, Individual, Object, Triple};
use serde::{Deserialize, Serialize};

const OBJECTIVE: &str = "foundation:Objective";
const STATUS: &str = "foundation:hasStatus";
const LABEL: &str = "rdfs:label";
const COMMENT: &str = "rdfs:comment";
const PARENT: &str = "foundation:hasParentObjective";
const ORIGIN: &str = "chat_objective";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FocusObjective {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_iri: Option<String>,
}

pub(super) fn new_objective(title: String, summary: String) -> FocusObjective {
    FocusObjective {
        id: format!("foundation:Objective_{}", uuid::Uuid::new_v4().simple()),
        title,
        summary,
        status: "active".into(),
        parent_iri: None,
    }
}

pub(super) fn read_objective(
    conn: &Connection,
    id: &str,
) -> Result<Option<FocusObjective>, String> {
    if !owl::is_instance_of(conn, id, OBJECTIVE) {
        return Ok(None);
    }
    let rows = owl::get_iri_property(conn, id, STATUS).map_err(|error| error.to_string())?;
    let status = match rows.as_deref() {
        Some("foundation:InProgress") => "active",
        Some("foundation:Pending") => "paused",
        Some("foundation:Completed") => "completed",
        Some("foundation:Status_1772570972069") => "abandoned",
        _ => "unavailable",
    };
    Ok(Some(FocusObjective {
        id: id.to_owned(),
        title: owl::get_literal_property(conn, id, LABEL)
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| id.to_owned()),
        summary: owl::get_literal_property(conn, id, COMMENT)
            .map_err(|error| error.to_string())?
            .unwrap_or_default(),
        status: status.to_owned(),
        parent_iri: owl::get_iri_property(conn, id, PARENT).map_err(|error| error.to_string())?,
    }))
}

pub(super) fn create_objective(
    conn: &mut Connection,
    draft: &FocusObjective,
) -> Result<FocusObjective, String> {
    if let Some(existing) = read_objective(conn, &draft.id)? {
        if existing.title == draft.title
            && existing.summary == draft.summary
            && existing.status == draft.status
        {
            return Ok(existing);
        }
        return Err("Objective identity already exists with different facts.".into());
    }
    if !owl::Class::exists(conn, OBJECTIVE)
        || Individual::exists(conn, &draft.id).map_err(|e| e.to_string())?
    {
        return Err("Objective schema or identity is unavailable.".into());
    }
    let mut facts = vec![
        Triple::new(&draft.id, "rdf:type", Object::Iri(OBJECTIVE.into())),
        Triple::new(&draft.id, LABEL, text(&draft.title)),
        Triple::new(
            &draft.id,
            STATUS,
            Object::Iri("foundation:InProgress".into()),
        ),
    ];
    if !draft.summary.is_empty() {
        facts.push(Triple::new(&draft.id, COMMENT, text(&draft.summary)));
    }
    owl::assert_raw_triples(conn, &facts, ORIGIN).map_err(|error| error.to_string())?;
    Ok(draft.clone())
}

pub(super) fn update_objective(
    conn: &mut Connection,
    id: &str,
    action: &str,
    title: Option<&str>,
    summary: Option<&str>,
) -> Result<FocusObjective, String> {
    let original = read_objective(conn, id)?.ok_or("Objective is unavailable.")?;
    if original.status == "unavailable" {
        return Err("Objective status is unavailable.".into());
    }
    let object = Individual::new(id);
    if action == "update" {
        if let Some(title) = title {
            if title.trim().is_empty() {
                return Err("Title is empty".into());
            }
            object
                .replace_property_literals(conn, LABEL, vec![text(title)], ORIGIN)
                .map_err(|error| error.to_string())?;
        }
        if let Some(summary) = summary {
            let values = if summary.is_empty() {
                vec![]
            } else {
                vec![text(summary)]
            };
            object
                .replace_property_literals(conn, COMMENT, values, ORIGIN)
                .map_err(|error| error.to_string())?;
        }
    } else {
        let status = match action {
            "pause" => "foundation:Pending",
            "resume" => "foundation:InProgress",
            "complete" => "foundation:Completed",
            "abandon" => "foundation:Status_1772570972069",
            _ => return Err("Unknown objective action".into()),
        };
        object
            .add_property(conn, STATUS, vec![Object::Iri(status.into())], ORIGIN)
            .map_err(|error| error.to_string())?;
    }
    read_objective(conn, id)?.ok_or_else(|| "Objective disappeared during update.".into())
}

fn text(value: &str) -> Object {
    Object::Literal {
        value: value.into(),
        datatype: Some("xsd:string".into()),
        language: None,
    }
}

/// An explicit task target is independent of the message's conversation scope.
/// Only an omitted target uses the originating message, never the current selection.
pub(crate) fn primary_objective(
    conn: &Connection,
    state: &super::focus::FocusState,
    user_message: &str,
    requested: Option<&str>,
) -> Result<String, String> {
    let objective = if let Some(iri) = requested {
        iri.to_owned()
    } else {
        let links = state.links.get(user_message).map(Vec::as_slice).unwrap_or_default();
        match state.validate_ids(links)?.as_slice() {
            [only] => only.clone(),
            [] => return Err("Specify an existing Objective IRI for this task.".into()),
            _ => return Err("Specify the primary Objective IRI for this multi-objective task.".into()),
        }
    };
    if objective.trim().is_empty() || !owl::is_instance_of(conn, &objective, "foundation:Objective") {
        return Err("The requested Objective is unavailable or has the wrong type.".into());
    }
    Ok(objective)
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798552801736
// @ac foundation:AcceptanceCriterion_1798552801752
#[derive(Serialize)]
pub(crate) struct TargetCandidate {
    pub iri: String,
    title: String,
    status: String,
    association: &'static str,
}

#[derive(Default)]
pub(crate) struct TargetDecision {
    pub candidates: Vec<TargetCandidate>,
    pub correction: Option<String>,
}

fn candidate(
    conn: &Connection,
    iri: &str,
    association: &'static str,
) -> Result<Option<TargetCandidate>, String> {
    if !owl::is_instance_of(conn, iri, OBJECTIVE) {
        return Ok(None);
    }
    let title = owl::get_literal_property(conn, iri, LABEL)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let status = owl::get_iri_property(conn, iri, STATUS)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    Ok(Some(TargetCandidate {
        iri: iri.into(),
        title: title.chars().take(96).collect(),
        status,
        association,
    }))
}

/// One scoped lookup in the same transaction as delegation. Never use generated
/// instructions, a prior tool result, the last selection or generic relatedTo as authority.
pub(crate) fn missing_target(
    conn: &Connection,
    conversation: &str,
    state: &super::focus::FocusState,
    origin: &super::focus::DelegationOrigin,
    scope: &crate::ai::tool_scope::Scope,
) -> Result<TargetDecision, String> {
    let mut decision = TargetDecision::default();
    let message = &origin.user_message;
    if !scope.chat_allows("describe_individual")
        || state.is_quarantined(message)
        || super::recovery::is_task_receipt(conn, state, message)
    {
        return Ok(decision);
    }
    let links = state
        .links
        .get(message)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if !links.is_empty() {
        // Multi-target or stale message associations require an explicit choice.
        for id in links.iter().take(8) {
            if let Some(item) = candidate(conn, id, "message")? {
                decision.candidates.push(item);
            }
        }
        return Ok(decision);
    }
    let [block] = origin.content_blocks.as_slice() else {
        return Ok(decision);
    };
    if owl::get_literal_property(conn, message, "foundation:role")
        .map_err(|e| e.to_string())?
        .as_deref()
        != Some("user")
        || !owl::is_instance_of(conn, block, "anthropic:TextBlock")
    {
        return Ok(decision);
    }
    let text = owl::get_literal_property(conn, block, "anthropic:text")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    if text.len() > 2048 || text.contains(['?', '\n', '<', '>', ';']) {
        return Ok(decision);
    }
    let normalized = text.to_lowercase();
    let words = normalized
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    if words.clone().any(|w| {
        matches!(
            w,
            "não"
                | "nao"
                | "sem"
                | "exceto"
                | "ou"
                | "nem"
                | "not"
                | "except"
                | "or"
                | "instead"
                | "se"
                | "if"
        )
    }) {
        return Ok(decision);
    }
    let qualifiers = words
        .filter(|w| matches!(*w, "projeto" | "project" | "objetivo" | "objective"))
        .collect::<Vec<_>>();
    let [kind] = qualifiers.as_slice() else {
        return Ok(decision);
    };
    let project = matches!(*kind, "projeto" | "project");
    // Resolve the complete name after one explicit qualifier. Never match a
    // substring or take the first result of a full-text search.
    let mut tokens = text.split_whitespace();
    if !tokens.any(|token| token.eq_ignore_ascii_case(kind)) {
        return Ok(decision);
    }
    let name = tokens.collect::<Vec<_>>().join(" ");
    let reference = name.trim_end_matches(['.', '!', ',']);
    let refs = super::delegation_routing::referenced_entities(&text);
    if reference.is_empty() || refs.len() > 1 || refs.iter().any(|id| *id != reference) {
        return Ok(decision);
    }
    let (ids, association) = if project {
        let source = if !refs.is_empty() {
            if !owl::is_instance_of(conn, reference, "foundation:Project") {
                return Ok(decision);
            }
            reference.to_string()
        } else {
            if !scope.chat_allows("search") || reference.len() < 2 {
                return Ok(decision);
            }
            let rows = owl::query_by_predicate_literal_value(conn, LABEL, reference)
                .map_err(|e| e.to_string())?;
            let mut projects = rows
                .triples
                .into_iter()
                .map(|t| t.subject)
                .filter(|id| owl::is_instance_of(conn, id, "foundation:Project"));
            let Some(one) = projects.next() else {
                return Ok(decision);
            };
            if projects.next().is_some() {
                return Ok(decision);
            }
            one
        };
        (
            owl::get_all_iri_properties(conn, &source, "foundation:hasObjective")
                .map_err(|e| e.to_string())?,
            "project",
        )
    } else if !refs.is_empty() {
        (vec![reference.to_string()], "explicit")
    } else {
        let name = reference.to_lowercase();
        let ids = super::focus::load_personal(conn, conversation)?
            .into_iter()
            .filter(|o| o.title.trim().to_lowercase() == name)
            .map(|o| o.id)
            .collect::<Vec<_>>();
        (ids, "personal")
    };
    let ids = ids.into_iter().collect::<std::collections::BTreeSet<_>>();
    for id in ids.iter().take(8) {
        if let Some(item) = candidate(conn, id, association)? {
            if ids.len() == 1
                && matches!(
                    item.status.as_str(),
                    "foundation:Pending" | "foundation:InProgress"
                )
            {
                decision.correction = Some(item.iri.clone());
            }
            decision.candidates.push(item);
        }
    }
    Ok(decision)
}
