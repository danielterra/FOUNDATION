// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798558338582
// @ac foundation:AcceptanceCriterion_1798558338610
//! Read-only, allowlisted procedure hints. No model text, identifiers or tool
//! arguments from the source ever enter a new request.
use crate::{
    ai::{providers::ToolDefinition, GenerateRequest},
    commands::chat::{focus, history_reset},
    owl::{self, Connection, DbExecutor},
};
use std::collections::{BTreeSet, HashSet};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Method {
    Filtered,
    Inspect,
    InvalidFilter,
}

#[derive(Default)]
pub(crate) struct Advice(String);

fn choose(evidence: Vec<Method>) -> Advice {
    let mut text = String::new();
    if evidence.contains(&Method::Filtered) {
        text.push_str(" search by class + verified property filters; check coverage.");
    }
    if evidence.contains(&Method::Inspect) {
        text.push_str(" describe_individual by verified IRI; check requested fields.");
    }
    if text.is_empty() && evidence.contains(&Method::InvalidFilter) {
        text.push_str(
            " A filter previously failed validation. Check current field IRIs and operators first.",
        );
    }
    if text.is_empty() {
        return Advice::default();
    }
    let value=format!("\nPrior evidence (hint only, current rules prevail):{text} Recheck live data; never repeat effects.");
    // ASCII-only templates. A byte budget also bounds byte-fallback tokens.
    if value.len() > 250 || !value.is_ascii() {
        return Advice::default();
    }
    Advice(value)
}

impl Advice {
    // Apply only to the disposable request. Do not change stored prompts,
    // compaction input, transcript, or the reusable provider prefix.
    pub(crate) fn apply(&self, request: &mut GenerateRequest, limit: usize) {
        let enabled = |name: &str| {
            request
                .tools
                .as_ref()
                .is_some_and(|tools| tools.iter().any(|t| t.name == name))
        };
        if self.0.is_empty()
            || !enabled("search")
            || (self.0.contains("describe_individual") && !enabled("describe_individual"))
        {
            return;
        }
        let previous = request.blackboard_context.take();
        request.blackboard_context = Some(format!(
            "{}{}",
            previous.as_deref().unwrap_or_default(),
            self.0
        ));
        if crate::ai::objective_context::estimate(request)
            .saturating_add(request.max_tokens.unwrap_or(0) as usize)
            .saturating_add(512)
            > limit
        {
            request.blackboard_context = previous;
        }
    }
}

pub(crate) enum Work {
    Chat { origin: String },
    Task { task: String },
    Step { node: String, step: String },
}

fn terms(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.chars().count() >= 4 && s.len() <= 48)
        .map(str::to_lowercase)
        .filter(|s| {
            !matches!(
                s.as_str(),
                "para"
                    | "sobre"
                    | "quero"
                    | "como"
                    | "quais"
                    | "this"
                    | "with"
                    | "from"
                    | "that"
                    | "execution"
            )
        })
        .take(12)
        .collect()
}

fn iri(c: &Connection, id: &str, p: &str) -> Option<String> {
    owl::get_iri_property(c, id, p).ok().flatten()
}
fn lit(c: &Connection, id: &str, p: &str) -> Option<String> {
    owl::get_literal_property(c, id, p).ok().flatten()
}
fn tx(c: &Connection, id: &str, p: &str) -> Option<i64> {
    crate::eavto::query::first_by_entity_predicate_as_of(
        c,
        id,
        p,
        owl::current_snapshot_tx(c).ok()?,
    )
    .ok()??
    .tx
    .into()
}

fn own(c: &Connection, origin: &str) -> bool {
    let handler = iri(c, origin, "foundation:handledBy");
    owl::get_all_iri_properties(c, origin, "foundation:hasParticipant").is_ok_and(|ids| {
        ids.iter().any(|i| i == "foundation:ThisUser")
            && ids
                .iter()
                .all(|i| i == "foundation:ThisUser" || Some(i) == handler.as_ref())
    })
}

struct Proof {
    source: String,
    start: i64,
    end: i64,
    status: String,
    output: Option<String>,
    rule_sources: Vec<String>,
}
fn recent(c: &Connection, id: &str, key: &str) -> Option<i64> {
    let time = chrono::DateTime::parse_from_rfc3339(&lit(c, id, key)?).ok()?;
    let age = chrono::Utc::now().signed_duration_since(time).num_seconds();
    (0..=30 * 86400).contains(&age).then_some(())?;
    tx(c, id, key)
}

fn proof(c: &Connection, work: &Work, agent: &str, conversation: &str) -> Option<Proof> {
    let handler = iri(c, conversation, "foundation:handledBy")?;
    if let Work::Step { node, step } = work {
        let id = iri(c, conversation, "foundation:generatedByStep")?;
        let process = iri(c, node, "foundation:partOfProcess")?;
        let execution = iri(c, &id, "foundation:belongsToExecution")?;
        let current = iri(c, step, "foundation:belongsToExecution")?;
        if id == *step
            || handler != agent
            || iri(c, &id, "foundation:executesStep")? != *node
            || iri(c, step, "foundation:executesStep")? != *node
            || iri(c, node, "foundation:assignedAgent")? != agent
            || iri(c, &execution, "foundation:executesProcess")? != process
            || iri(c, &current, "foundation:executesProcess")? != process
        {
            return None;
        }
        // For automated work require the same explicit user/control context.
        let control = iri(c, step, "foundation:controlInstance")?;
        if iri(c, &id, "foundation:controlInstance")? != control
            || !(control == "foundation:ThisUser" || own(c, &control))
        {
            return None;
        }
        let start = recent(c, &id, "foundation:stepStartedAt")?;
        let end = tx(c, &id, "foundation:stepFinishedAt")?;
        let status = iri(c, &id, "foundation:hasStatus")?;
        let mut rule_sources = vec![node.clone(), process, handler];
        let output = if status == "foundation:Completed" {
            let expected = iri(c, node, "foundation:outputClass")?;
            let out = iri(c, &id, "foundation:executionOutput")?;
            if !owl::is_instance_of(c, &out, &expected)
                || tx(c, &id, "foundation:executionOutput")? < start
            {
                return None;
            }
            rule_sources.push(expected);
            Some(out)
        } else {
            None
        };
        return Some(Proof {
            source: id,
            start,
            end,
            status,
            output,
            rule_sources,
        });
    }
    let id = iri(c, conversation, "foundation:generatedByTask")?;
    let origin = iri(c, &id, "foundation:delegatedFromConversation")?;
    if !own(c, &origin) || iri(c, &id, "foundation:assignee")? != handler {
        return None;
    }
    let mut rules = vec![handler.clone()];
    match work {
        Work::Task { task } => {
            if task == &id
                || handler != agent
                || iri(c, task, "foundation:assignee")? != handler
                || iri(c, task, "foundation:delegatedFromConversation")? != origin
                || lit(c, &id, "foundation:aiBehaviorRules")
                    != lit(c, task, "foundation:aiBehaviorRules")
                || iri(c, task, "foundation:taskObjective")
                    != iri(c, &id, "foundation:taskObjective")
            {
                return None;
            }
        }
        Work::Chat { origin: expected } => {
            if &origin != expected || iri(c, &origin, "foundation:handledBy")? != agent {
                return None;
            }
            rules.push(agent.into());
        }
        _ => return None,
    }
    let start = recent(c, &id, "foundation:startedAt")?;
    let end = tx(c, &id, "foundation:result")?;
    if end <= start
        || tx(c, &id, "foundation:hasStatus")? < end
        || tx(c, &id, "rdfs:label")? > start
    {
        return None;
    }
    let status = iri(c, &id, "foundation:hasStatus")?;
    let state = focus::load(c, &origin).ok()?;
    if state.task_status.get(&id)? != &status {
        return None;
    }
    let stored = state.delegation_origins.get(&id)?;
    let original = &stored.user_message;
    if &focus::DelegationOrigin::load(c, original).ok()? != stored {
        return None;
    }
    let epoch = history_reset::boundary(c, &origin).ok()?;
    if tx(c, original, "foundation:partOfConversation")? <= epoch
        || iri(c, original, "foundation:partOfConversation")? != origin
    {
        return None;
    }
    let received = state.task_receipts.iter().any(|(k, (msg, digest))| {
        serde_json::from_str::<(String, i64)>(k)
            .is_ok_and(|(t, run)| t == id && run >= start && run < end)
            && !digest.is_empty()
            && iri(c, msg, "foundation:partOfConversation").as_ref() == Some(&origin)
            && tx(c, msg, "foundation:partOfConversation").is_some_and(|n| n >= end)
    });
    if !received {
        return None;
    }
    let output =
        lit(c, &id, "foundation:result").filter(|s| !s.trim().is_empty() && s.len() <= 16384)?;
    Some(Proof {
        source: id,
        start,
        end,
        status,
        output: Some(output),
        rule_sources: rules,
    })
}

fn stable(c: &Connection, id: &str, start: i64) -> bool {
    owl::entity_last_tx(c, id)
        .ok()
        .flatten()
        .is_some_and(|ver| ver <= start)
}
fn verified_read(
    c: &Connection,
    call: &str,
    block: &str,
    method: &str,
    proof: &Proof,
) -> Option<Method> {
    let input = lit(c, call, "anthropic:toolInput")?;
    if input.len() > 8192 {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(&input).ok()?;
    let body = lit(c, block, "anthropic:resultContent")?;
    if body.len() > 32768 {
        return None;
    }
    let failed = lit(c, block, "anthropic:isError")?;
    if failed == "true" {
        if matches!(
            proof.status.as_str(),
            "foundation:Rejected" | "foundation:Status_1772993026091"
        ) && method == "search"
            && body.contains("Unsupported search filter operator")
            && stable(c, args["class_iri"].as_str()?, proof.start)
        {
            return Some(Method::InvalidFilter);
        }
        return None;
    }
    if failed != "false" || proof.status != "foundation:Completed" {
        return None;
    }
    let output = proof.output.as_deref()?;
    let result: serde_json::Value = serde_json::from_str(&body).ok()?;
    if result["partial"] == true || result["has_more"] == true {
        return None;
    }
    let (rows, key, hint) = match method {
        "search" => {
            let filters = args["filters"].as_array()?;
            if filters.is_empty()
                || filters.len() > 5
                || !stable(c, args["class_iri"].as_str()?, proof.start)
            {
                return None;
            }
            for filter in filters {
                if !stable(c, filter["detail"].as_str()?, proof.start) {
                    return None;
                }
            }
            let items = result["entities"].as_array()?;
            if result["total"].as_u64()? != items.len() as u64 {
                return None;
            }
            (items, "id", Method::Filtered)
        }
        "describe_individual" => {
            let items = result["individuals"].as_array()?;
            if args["iris"].as_array()?.len() != items.len() {
                return None;
            }
            (items, "iri", Method::Inspect)
        }
        _ => return None,
    };
    if rows.is_empty() || rows.len() > 8 {
        return None;
    }
    for row in rows {
        let id = row[key].as_str()?;
        if !id.contains(':')
            || !output
                .split(|ch: char| !ch.is_alphanumeric() && !"_:-".contains(ch))
                .any(|s| s == id)
            || !stable(c, id, proof.start)
            || !stable(c, &iri(c, id, "rdf:type")?, proof.start)
        {
            return None;
        }
        if method == "describe_individual"
            && (!args["iris"].as_array()?.contains(&row[key]) || row.get("error").is_some())
        {
            return None;
        }
    }
    Some(hint)
}

// Only follow verified resultOf links within this very execution. Do not
// deserialize historical chat messages, user text, or reasoning blocks.
fn inspect(c: &Connection, conversation: &str, p: &Proof, allowed: &[String]) -> Option<Method> {
    if p.end < p.start || p.rule_sources.iter().any(|s| !stable(c, s, p.start)) {
        return None;
    }
    let messages =
        crate::core_ontology::chat::find_messages_by_conversation(c, conversation, 12, 0).ok()?;
    let mut blocks = HashSet::new();
    for msg in messages {
        let chunks = owl::get_all_iri_properties(c, &msg, "foundation:hasContentBlock").ok()?;
        if blocks.len() + chunks.len() > 48 {
            return None;
        }
        blocks.extend(chunks);
    }
    let mut ordered: Vec<_> = blocks.iter().collect();
    ordered.sort();
    for block in ordered.into_iter().rev() {
        let Some(call) = iri(c, block, "anthropic:resultOf").filter(|call| blocks.contains(call))
        else {
            continue;
        };
        let Some(name) = lit(c, &call, "anthropic:toolName") else {
            continue;
        };
        if !allowed.contains(&name) || !matches!(name.as_str(), "search" | "describe_individual") {
            continue;
        }
        if tx(c, &call, "anthropic:toolName")? < p.start
            || tx(c, block, "anthropic:resultOf")? > p.end
            || !stable(c, &call, p.end)
            || !stable(c, block, p.end)
        {
            continue;
        }
        if let Some(method) = verified_read(c, &call, block, &name, p) {
            return Some(method);
        }
    }
    None
}

fn select(
    c: &Connection,
    work: &Work,
    agent: &str,
    wanted: &BTreeSet<String>,
    allowed: &[String],
    hits: Vec<String>,
) -> Advice {
    let mut evidence = Vec::new();
    let mut seen = HashSet::new();
    for conversation in hits.into_iter().take(8) {
        let Some(label) = lit(c, &conversation, "rdfs:label") else {
            continue;
        };
        let have = terms(&label);
        let common = have.intersection(wanted).count();
        if common < 2 || 3 * common < 2 * have.len().max(wanted.len()) {
            continue;
        }
        let Some(proof) = proof(c, work, agent, &conversation) else {
            continue;
        };
        if seen.contains(&proof.source) {
            continue;
        }
        if let Some(method) = inspect(c, &conversation, &proof, allowed) {
            seen.insert(proof.source);
            evidence.push(method);
            if evidence.contains(&Method::Filtered) && evidence.contains(&Method::Inspect) {
                break;
            }
        }
    }
    choose(evidence)
}

pub(crate) async fn retrieve(
    executor: &DbExecutor,
    work: Work,
    agent: &str,
    outcome: &str,
    tools: &[ToolDefinition],
) -> Advice {
    let wanted = terms(outcome);
    let allowed = tools
        .iter()
        .filter(|t| matches!(t.name.as_str(), "search" | "describe_individual"))
        .map(|t| t.name.clone())
        .collect::<Vec<_>>();
    if wanted.len() < 2 || !allowed.iter().any(|t| t == "search") {
        return Advice::default();
    }
    let agent = agent.to_owned();
    let started = std::time::Instant::now();
    let result = executor
        .read(move |conn| {
            if started.elapsed().as_millis() > 50 {
                return Ok(Advice::default());
            }
            let query = wanted.iter().cloned().collect::<Vec<_>>().join(" ");
            let hits = crate::search::search(&query, Some("foundation:AIConversation"), 8);
            Ok(select(conn, &work, &agent, &wanted, &allowed, hits))
        })
        .await
        .unwrap_or_default();
    if started.elapsed().as_millis() > 100 {
        Advice::default()
    } else {
        result
    }
}

#[cfg(test)]
mod tests;
