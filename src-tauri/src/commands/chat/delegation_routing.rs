use crate::ai::{functions::ToolResult, ToolCall};
use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};
use crate::owl::{get_iri_property, get_literal_property, is_instance_of, Connection};
use serde::Deserialize;
use serde_json::json;

use super::focus::FocusState;
#[cfg(test)]
use super::focus::FocusObjective;

pub(super) const ROUTING_MODEL: &str = "foundation-routing";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SpecialistRoute {
    pub agent_iri: String,
    // Optional, short domain label for semantic routing. Empty starts advertise
    // the capability without adding a second deterministic trigger.
    #[serde(default)]
    pub capability: Option<String>,
    request_starts: Vec<String>,
    required_terms: Vec<Vec<String>>,
    #[serde(default)]
    expected_guidance: Option<String>,
    #[serde(default)]
    verify_entity_class: Option<String>,
    #[serde(default)]
    schema_classes: Vec<String>,
    #[serde(default)]
    existing_objective_required: bool,
    // A follow-up may refer to the immediately preceding human request.
    // Only configured routes opt in. Do not inspect arbitrary past turns.
    #[serde(default)]
    prior_topic_terms: Vec<Vec<String>>,
}

pub(super) struct TurnPlan {
    pub focus_ids: Vec<String>,
    pub delegation: Option<ToolCall>,
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798497907957
pub(super) fn plan_conversation_turn(
    conn: &Connection,
    conversation: &str,
    agent: &str,
    text: &str,
    explicit: Option<&[String]>,
    allow_delegation: bool,
    state: &FocusState,
) -> Result<TurnPlan, String> {
    plan_conversation_input(conn, conversation, agent, text, explicit, allow_delegation, state, false)
}

// @ac foundation:AcceptanceCriterion_1798509833480
pub(super) fn plan_conversation_input(
    conn: &Connection, conversation: &str, agent: &str, text: &str,
    explicit: Option<&[String]>, allow_delegation: bool, state: &FocusState, replaying: bool,
) -> Result<TurnPlan, String> {
    let history = Some((conversation, replaying));
    if conversation != super::conversation::NOVA_CONVERSATION {
        return plan_input(conn, agent, text, explicit, allow_delegation, state, history);
    }
    let personal = super::focus::load_personal(conn, conversation)?;
    let mut available = state.clone();
    for objective in personal {
        if !available.objectives.iter().any(|o| o.id == objective.id) {
            available.objectives.push(objective);
        }
    }
    plan_input(conn, agent, text, explicit, allow_delegation, &available, history)
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798459940925
// @ac foundation:AcceptanceCriterion_1798459940940
#[cfg(test)]
pub(super) fn plan_turn(
    conn: &Connection, agent: &str, text: &str, explicit: Option<&[String]>,
    allow_delegation: bool, focus: &FocusState,
) -> Result<TurnPlan, String> {
    plan_input(conn, agent, text, explicit, allow_delegation, focus, None)
}

fn plan_input(
    conn: &Connection,
    agent: &str,
    text: &str,
    explicit: Option<&[String]>,
    allow_delegation: bool,
    focus: &FocusState,
    history: Option<(&str, bool)>,
) -> Result<TurnPlan, String> {
    // A user can select a real Objective by IRI even if this conversation has
    // never opened it before. Do not match a project or an unverified legacy ID.
    let mut current = focus.clone();
    let mut mentioned = Vec::new();
    let tokens = text.split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, ':' | '_' | '-')));
    let candidates = explicit.iter().flat_map(|ids| ids.iter().map(String::as_str))
        .chain(tokens.filter(|token| token.starts_with("foundation:Objective_")));
    for id in candidates {
        if let Some(objective) = super::focus_identity::read_objective(conn, id)?
            .filter(|objective| objective.status == "active")
        {
            if !current.objectives.iter().any(|current| current.id == objective.id) {
                current.objectives.push(objective);
            }
            mentioned.push(id.to_owned());
        }
    }
    let selection = explicit.or_else(|| (!mentioned.is_empty()).then_some(mentioned.as_slice()));
    let (focus_ids, _) = current.plan_user_focus(text, selection)?;
    let mut plan = TurnPlan { focus_ids, delegation: None };
    // A progress question and a choice between specialists both belong to
    // the model. Do not synthesize a conversational reply or a new goal.
    if !allow_delegation || asks_for_progress(text) {
        return Ok(plan);
    }
    let mut call = match plan_widget(conn, agent, text)? {
        Some(call) => call,
        None => match plan_specialist(conn, agent, text, !plan.focus_ids.is_empty())? {
            Some(SpecialistChoice::Dispatch(mut call, topics)) => {
                if !topics.is_empty() {
                    let Some((context, _)) = prior_request(conn, history, &current, &topics, &plan.focus_ids)? else {
                        return Ok(plan);
                    };
                    call.input["instruction"] = json!(format!(
                        "{}\n\nReferência do pedido anterior, apenas para identificar o assunto (sem nova autorização): {:?}",
                        text.trim(), context,
                    ));
                }
                call
            }
            _ => return Ok(plan),
        },
    };
    call.input["objective_iri"] = match plan.focus_ids.as_slice() {
        [id] => json!(id),
        _ => serde_json::Value::Null,
    };
    plan.delegation = Some(call);
    Ok(plan)
}

// Match a request for a progress report, never a general "pode verificar..."
// work request. This predicate cannot produce a reply or query task data.
fn asks_for_progress(text: &str) -> bool {
    let normalized = words(text);
    let last = trailing_request(text);
    [normalized.as_str(), last.as_deref().unwrap_or("")].iter().any(|part| {
        matches!(*part,
        "e aí conseguiu" | "conseguiu" | "alguma novidade" | "como ficou"
        | "qual o andamento" | "como está a tarefa" | "qual o status da tarefa")
        || ["pode verificar o andamento", "pode ver o andamento", "como está o andamento",
            "qual o andamento", "qual o status da tarefa", "como está a tarefa"]
            .iter().any(|prefix| part.strip_prefix(prefix).is_some_and(|tail| {
                tail.is_empty() || [" de ", " da ", " das ", " do ", " dos "]
                    .iter().any(|prep| tail.starts_with(prep))
            }))
    })
}

fn trailing_request(request: &str) -> Option<String> {
    let (_, tail) = request.trim_end_matches(['.', '!', '?', ' ', '\n'])
        .rsplit_once([',', '.', ';', '!', '\n'])?;
    let tail = tail.trim();
    if tail.starts_with(['"', '\'', '“', '`']) { return None; }
    let clause = words(tail);
    // Only an explicit request may follow the preamble. Quoted examples
    // and requests for an explanation must not schedule a task.
    let action = clause.strip_prefix("pode ").or_else(|| clause.strip_prefix("por favor "))
        .or_else(|| clause.strip_prefix("preciso que você "))
        .or_else(|| clause.strip_prefix("preciso que "))?;
    match action.split_whitespace().next()? {
        "ver" | "verificar" | "conferir" | "comparar" | "organizar" | "avaliar"
        | "analisar" | "identificar" | "revisar" | "deduplicar" | "verifique"
        | "confira" | "compare" | "organize" | "avalie" | "analise" | "revise"
        | "reorganize" | "reorganizar" | "reestruture" | "reclassifique" => Some(clause),
        _ => None,
    }
}

// @ac foundation:AcceptanceCriterion_1798509833480
fn prior_request(
    conn: &Connection, history: Option<(&str, bool)>, state: &FocusState,
    topics: &[Vec<String>], selected: &[String],
) -> Result<Option<(String, Vec<String>)>, String> {
    let Some((conversation, replaying)) = history else { return Ok(None) };
    let Some(id) = super::recovery::human_message_at(conn, conversation, state, i64::from(replaying))?
        else { return Ok(None) };
    if state.is_quarantined(&id) || super::recovery::is_task_receipt(conn, state, &id) {
        return Ok(None);
    }
    let linked = state.links.get(&id).cloned().unwrap_or_default();
    if linked.len() > 1 || state.validate_ids(&linked).is_err()
        || (!linked.is_empty() && !selected.is_empty() && linked != selected) {
        return Ok(None);
    }
    let blocks = crate::commands::chat_storage::load_content_blocks(conn, &id)?;
    let [ContentBlock::Text { text }] = blocks.as_slice() else { return Ok(None) };
    let text = text.trim();
    if text.chars().count() > 512 { return Ok(None); }
    let normalized = words(text);
    let same_topic = matches_groups(&normalized, topics);
    Ok((same_topic && !no_delegation(&normalized)).then(|| (text.to_owned(), linked)))
}

fn matches_groups(input: &str, groups: &[Vec<String>]) -> bool {
    !groups.is_empty() && groups.iter().all(|terms| {
        terms.iter().map(|term| words(term))
            .any(|term| !term.is_empty() && super::focus::contains_name(input, &term))
    })
}

pub(super) fn configured_routes(conn: &Connection, agent: &str) -> Vec<SpecialistRoute> {
    let setting =
        completed_setting(conn, &format!("specialistDelegationRoutes:{agent}")).and_then(|value| {
            value
                .map(|raw| {
                    serde_json::from_str::<Vec<SpecialistRoute>>(&raw)
                        .map_err(|_| "Invalid specialist route configuration.".to_string())
                })
                .transpose()
        });
    match setting {
        Ok(Some(routes)) => routes,
        Ok(None) => Vec::new(),
        Err(_) => {
            crate::commands::log_backend(
                "warn",
                "[CHAT] Specialist route configuration unavailable",
            );
            Vec::new()
        }
    }
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798510956797
enum SpecialistChoice {
    Dispatch(ToolCall, Vec<Vec<String>>),
    Clarify,
}

fn plan_specialist(conn: &Connection, agent: &str, text: &str, selected: bool) -> Result<Option<SpecialistChoice>, String> {
    let request = super::focus::explicit_new_topic(text)
        .unwrap_or(text)
        .trim();
    let words = words(request);
    if words.is_empty() || no_delegation(&words) {
        return Ok(None);
    }
    let routes = configured_routes(conn, agent);
    let clause = trailing_request(request);
    let mut matching = Vec::new();
    for route in routes {
        let starts = route.request_starts.iter().any(|prefix| {
            let prefix = self::words(prefix);
            let matches = |part: &str| !prefix.is_empty()
                && (part == prefix || part.starts_with(&format!("{prefix} ")));
            matches(&words) || clause.as_deref().is_some_and(matches)
        });
        let terms_match = matches_groups(&words, &route.required_terms);
        // Authorize from the new request alone. Never promote a question,
        // negation, quoted command or conditional into a task on confirmation.
        if (!route.prior_topic_terms.is_empty() || route.capability.is_some()) && (
            request.contains(['?', '"', '“', '`'])
            || (!route.prior_topic_terms.is_empty() && super::focus::explicit_new_topic(text).is_some())
            || ["não", "nao", "sem", "se", "talvez", "exemplo", "como", "apenas", "só", "nunca"]
                .iter().any(|cue| super::focus::contains_name(&words, cue))
        ) { continue; }
        if starts && terms_match {
            matching.push(route);
        }
    }
    let Some(route) = matching.first() else {
        return Ok(None);
    };
    if route.existing_objective_required && !selected {
        // Do not manufacture an Objective to reorganize an unidentified one.
        return Ok(None);
    }
    let target = route.agent_iri.as_str();
    if matching.iter().any(|candidate| candidate.agent_iri != target) {
        return Ok(Some(SpecialistChoice::Clarify));
    }
    if !is_instance_of(conn, target, "foundation:SoftwareAgent")
        || target == agent
        || get_iri_property(conn, target, "foundation:hasStatus")
            .map_err(|error| error.to_string())?
            .as_deref()
            != Some("foundation:Status_1773183515321")
    {
        return Ok(None);
    }
    let title = request.lines().next().unwrap_or(request);
    let mut expected = format!("{title}\n\nEntregue a análise ou o resultado solicitado com as fontes que o sustentam. Preserve o escopo e as autorizações do pedido.");
    if route.capability.is_some() {
        expected.push_str(" Resuma o resultado verificado, as referências e as lacunas. Não amplie a autorização.");
    }
    if let Some(guidance) = &route.expected_guidance {
        expected.push_str("\n\n");
        expected.push_str(guidance);
    }
    // @ac foundation:AcceptanceCriterion_1798505964629
    // Only explicit routes opt into a schema check. Keep the handoff small and
    // stable on retries: include verified class identifiers, never entire schemas.
    if !route.schema_classes.is_empty() {
        let scope = crate::ai::tool_scope::load_scope(conn, agent)?;
        if !scope.chat_allows("describe_class") || route.schema_classes.len() > 8 {
            return Ok(None);
        }
        for class in &route.schema_classes {
            if crate::owl::Class::get(conn, class).map_err(|e| e.to_string())?.is_none() {
                return Ok(None);
            }
        }
        expected.push_str("\n\nClasses verificadas no esquema: ");
        expected.push_str(&route.schema_classes.join(", "));
    }
    if let Some(class) = &route.verify_entity_class {
        let candidates = referenced_entities(request);
        for iri in candidates {
            let status = if is_instance_of(conn, iri, class) {
                "instância vigente verificada"
            } else {
                "IRI não verificado para esta classe; não usar em gravações"
            };
            expected.push_str(&format!("\n- {iri}: {status} ({class})."));
        }
    }
    Ok(Some(SpecialistChoice::Dispatch(ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: "delegate_task".into(),
        input: json!({
            "agent_iri": target,
            "objective_iri": null,
            "reason": "Delegar ao especialista configurado",
            "instruction": text.trim(),
            "expected_result": expected
        }),
    }, route.prior_topic_terms.clone())))
}

pub(super) fn referenced_entities(text: &str) -> std::collections::BTreeSet<&str> {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, ':' | '_' | '-')))
        .filter(|token| {
            token.split_once(':').is_some_and(|(namespace, local)| {
                !namespace.is_empty() && !local.is_empty() && !local.contains(':')
            })
        })
        .collect()
}

fn words(text: &str) -> String {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn no_delegation(text: &str) -> bool {
    [
        "não faça nada",
        "sem delegar",
        "sem encaminhar",
        "não encaminhe",
        "não delegue",
        "não delegar",
        "do not delegate",
        "without delegating",
    ]
    .iter()
    .any(|phrase| super::focus::contains_name(text, phrase))
}

fn completed_setting(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    let settings =
        crate::eavto::query::get_by_predicate_literal_value(conn, "foundation:settingKey", key)
            .map_err(|error| error.to_string())?;
    let mut matching = settings
        .triples
        .iter()
        .filter(|triple| is_instance_of(conn, &triple.subject, "foundation:SoftwareSetting"));
    let Some(setting) = matching.next() else {
        return Ok(None);
    };
    if matching.next().is_some() {
        return Err("Há mais de uma configuração de delegação para este agente.".into());
    }
    if get_iri_property(conn, &setting.subject, "foundation:hasStatus")
        .map_err(|error| error.to_string())?
        .as_deref()
        != Some("foundation:Completed")
    {
        return Ok(None);
    }
    get_literal_property(conn, &setting.subject, "foundation:settingValue")
        .map_err(|error| error.to_string())
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798424593827
fn plan_widget(conn: &Connection, agent: &str, text: &str) -> Result<Option<ToolCall>, String> {
    if !is_direct_widget_request(text) && !explicit_widget_handoff(conn, text) {
        return Ok(None);
    }

    let Some(target) = completed_setting(conn, &format!("widgetDesignDelegate:{agent}"))? else {
        return Ok(None);
    };
    if target.trim().is_empty() {
        return Err("A configuração do especialista de widgets não tem um IRI.".into());
    }
    let request = super::focus::explicit_new_topic(text)
        .unwrap_or(text)
        .trim();
    let title = request.lines().next().unwrap_or(request);

    Ok(Some(ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: "delegate_task".into(),
        input: json!({
            "agent_iri": target,
            "objective_iri": null,
            "reason": "Delegar revisão do widget",
            "instruction": text.trim(),
            "expected_result": format!("{title}\n\nApresente evidência para cada entrega solicitada e preserve quantidade, agrupamento, autorização e dados existentes.")
        }),
    }))
}

// A named target may precede the request. Keep the original wording rather
// than asking the model to reconstruct quantity and grouping from a summary.
fn explicit_widget_handoff(conn: &Connection, text: &str) -> bool {
    let text = super::focus::explicit_new_topic(text).unwrap_or(text).trim();
    let Some((target, body)) = text.split_once(',') else { return false };
    let Some((prefix, iri)) = target.trim().rsplit_once(char::is_whitespace) else { return false };
    if !matches!(words(prefix).as_str(), "para o widget de" | "para o widget do" | "para o widget da")
        || !referenced_entities(iri).contains(iri)
        || text.contains('?')
        || no_delegation(&words(text))
    {
        return false;
    }
    let Some((intent, command)) = body.trim_end_matches(['.', '!']).rsplit_once(['.', '!']) else {
        return false;
    };
    let intent = words(intent);
    let command = words(command);
    let affirmative = ["quero ", "preciso ", "gostaria de "].iter()
        .any(|start| intent.starts_with(start));
    let directed = ["encaminhe ", "delegue "].iter().any(|start| command.starts_with(start))
        && ["ao especialista", "ao widget designer"].iter().any(|target| command.ends_with(target));
    affirmative && directed && !intent.contains("não ") && !intent.contains("quero saber")
        && (crate::owl::Class::exists(conn, iri)
            || crate::owl::Individual::exists(conn, iri).unwrap_or(false))
}

fn is_direct_widget_request(text: &str) -> bool {
    let request = super::focus::explicit_new_topic(text)
        .unwrap_or(text)
        .trim();
    let lower = request.to_lowercase();
    let mut tokens = lower
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty());
    let Some(action) = tokens.next() else {
        return false;
    };
    if !matches!(
        action,
        "ajusta"
            | "ajuste"
            | "aplica"
            | "aplique"
            | "atualiza"
            | "atualize"
            | "cria"
            | "crie"
            | "muda"
            | "mude"
            | "reorganiza"
            | "reorganize"
            | "revisa"
            | "revise"
            | "troca"
            | "troque"
    ) {
        return false;
    }
    // Keep requests with an implicit target or advisory wording in the normal chat path.
    !request.contains('?')
        && !no_delegation(&words(request))
        && tokens
            .take(4)
            .any(|word| matches!(word, "widget" | "widgets"))
        && request.split_whitespace().any(|word| {
            let candidate = word.trim_matches(|character: char| {
                !character.is_alphanumeric() && character != '_' && character != '-'
            });
            candidate.split_once(':').is_some_and(|(prefix, suffix)| {
                !prefix.is_empty() && suffix.starts_with(char::is_alphanumeric)
            })
        })
}

fn single_dispatch(history: &[AIConversationMessage]) -> Option<(&[ContentBlock], &str)> {
    let [.., sender, result] = history else {
        return None;
    };
    if sender.role != "assistant" || result.role != "user" {
        return None;
    }
    // Verify a single delegation by the actual receipt, regardless of who
    // proposed it. Pre-tool text or reasoning is not a receipt. Leave mixed
    // tool batches to the normal loop.
    let mut calls = sender.content.iter().filter_map(|block| match block {
        ContentBlock::ToolUse { id, name, .. } => Some((id, name)),
        _ => None,
    });
    let (id, name) = calls.next()?;
    if name != "delegate_task" || calls.next().is_some() {
        return None;
    }
    result.content.iter().any(|block| {
        matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == id)
    }).then_some((&result.content, id))
}

// @ac foundation:AcceptanceCriterion_1798557666752
pub(super) fn latest_receipt(history: &[AIConversationMessage]) -> Option<String> {
    let (blocks, id) = single_dispatch(history)?;
    receipt(blocks, id)
}

// @bug foundation:Bug_1798645844159
// @ac foundation:AcceptanceCriterion_1798645832979
// The tool transaction confirms acceptance only. The task-return worker owns
// the outcome. Never ask the provider to predict it from an older receipt.
pub(super) fn fresh_dispatch_confirmation(
    history: &[AIConversationMessage],
    new_turn_start: Option<usize>,
    recent_work: &[serde_json::Value],
) -> Option<crate::ai::GenerateResponse> {
    let start = new_turn_start?;
    let generated = history.get(start..)?;
    let [earlier @ .., _, _] = generated else { return None };
    let (blocks, id) = single_dispatch(generated)?;
    if id.is_empty() || blocks.len() != 1 || earlier.iter().any(|m| {
        m.content.iter().any(|b| matches!(b, ContentBlock::ToolUse { name, .. } if name == "delegate_task"))
    }) {
        return None;
    }
    let output = dispatch_result(blocks, id)?;
    let [row] = output["results"].as_array()?.as_slice() else { return None };
    let task = row["iri"].as_str()?;
    let user = super::tool_execution::initiating_user_message(history)?;
    // recent_work checks the Task, conversation, request revision, assignee
    // and current status against the same ontology snapshot.
    if task.trim().is_empty() || row["reused"].as_bool() != Some(false) || !recent_work.iter().any(|entry| {
        entry["task"] == task && entry["request"] == user
            && matches!(entry["status"].as_str(), Some("foundation:Pending" | "foundation:InProgress"))
    }) {
        return None;
    }
    Some(crate::ai::GenerateResponse {
        content: format!("Encaminhei a tarefa `{task}` ao especialista. O resultado volta nesta conversa."),
        tool_calls: vec![],
        thinking_blocks: vec![],
        stop_reason: Some("end_turn".into()),
        usage: None,
        model_used: None,
    })
}

// Keep the original correlated ToolResult (including clarification candidates)
// in the provider transcript. A receipt supplies evidence, never a canned final answer.
pub(super) fn after_failed_dispatch(
    history: &[AIConversationMessage], system: &mut String, tools: &mut Vec<crate::ai::providers::ToolDefinition>,
) {
    let Some((blocks, id)) = single_dispatch(history) else { return };
    if receipt(blocks, id).is_some() { return; }
    let retryable = blocks.iter().any(|b| match b {
        ContentBlock::ToolResult { tool_use_id, content, is_error: Some(true), .. } if tool_use_id == id =>
            serde_json::from_str::<ToolResult>(content).ok()
                .is_some_and(|result| !result.success && result.result.is_some_and(|v| v["recovery"] == "correct_once")),
        _ => false,
    });
    system.push_str("\nDelegation is unconfirmed. Use the actual tool error. Never claim success or bypass it with another write. ");
    if retryable {
        tools.retain(|t| matches!(t.name.as_str(), "delegate_task" | "search" | "describe_individual" | "ask_question"));
        system.push_str("One correction only, if verified. Preserve the request. If unsure ask a short question.");
    } else {
        tools.clear();
        system.push_str("Do not retry. Explain the actual issue briefly in the user's language or ask for missing clarification.");
    }
}

fn receipt(blocks: &[ContentBlock], call_id: &str) -> Option<String> {
    dispatch_result(blocks, call_id)?["results"][0]["iri"]
        .as_str().filter(|iri| !iri.is_empty()).map(str::to_owned)
}

fn dispatch_result(blocks: &[ContentBlock], call_id: &str) -> Option<serde_json::Value> {
    for block in blocks {
        let ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } = block
        else {
            continue;
        };
        if tool_use_id != call_id {
            continue;
        }
        if let Ok(result) = serde_json::from_str::<ToolResult>(content) {
            if result.success && *is_error == Some(false) {
                return result.result;
            }
        }
        break;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{Object, Triple};

    #[test]
    fn omitted_target_leaves_clarification_to_the_model() {
        let question = receipt(&[ContentBlock::ToolResult {
            tool_use_id: "ask".into(),
            content: json!({"success":false,"error":"objective missing","result":{
                "code":"objective_required","candidates":[{"title":"Publicar versão"},{"title":"Preparar suporte"}]
            }}).to_string(),
            is_error: Some(true),
            duration_ms: None,
        }], "ask");
        assert!(question.is_none());
    }

    const REQUEST: &str = "mudando de assunto… aplica kanban no widget do foundation:Project ao invés destas listas, vai ficar mais claro. Um kanban para cada classe";

    // @ac foundation:AcceptanceCriterion_1798645832979
    #[test]
    fn only_a_new_verified_dispatch_acknowledges_acceptance_without_a_model_outcome() {
        use crate::ai::functions::delegation;
        let mut db = delegation::fixture();
        let input = json!({"agent_iri":"test:widget-designer", "instruction":"Revisar o quadro",
                           "expected_result":"Quadro validado"});
        let create = |db: &mut Connection| delegation::create(
            db, "test:conversation", "test:assistant", "test:user", &input, None,
        );
        let accepted = create(&mut db);
        let task = accepted.result.as_ref().unwrap()["results"][0]["iri"].as_str().unwrap();
        let state = super::super::focus::load(&db, "test:conversation").unwrap();
        let work = state.recent_work(&db, "test:conversation", &["test:user".into()]).unwrap();
        let message = |role: &str, iri: &str, content| AIConversationMessage {
            iri: iri.into(), role: role.into(), content, timestamp: 0, token_count: None,
            model: None, stop_reason: None, input_tokens: None, output_tokens: None,
            tool_result_refs: vec![],
        };
        let result = |r: &ToolResult| message("user", "test:output", vec![ContentBlock::ToolResult {
            tool_use_id: "call".into(), content: serde_json::to_string(r).unwrap(),
            is_error: Some(!r.success), duration_ms: None,
        }]);
        let mut history = vec![
            message("assistant", "test:older", vec![ContentBlock::Text {
                text: "O especialista não conseguiu concluir o pedido. Consulte a tarefa test:older.".into(),
            }]),
            message("user", "test:user", vec![ContentBlock::Text { text: "Revise o quadro".into() }]),
            message("assistant", "test:assistant", vec![ContentBlock::ToolUse {
                id: "call".into(), name: "delegate_task".into(), input: input.clone(),
                reason: Some("Revisar quadro".into()),
            }]),
            result(&accepted),
        ];
        history[0].stop_reason = Some(crate::commands::chat_storage::TASK_RECEIPT_STOP_REASON.into());
        let check = fresh_dispatch_confirmation;
        let ack = check(&history, Some(2), &work).unwrap();
        assert_eq!(ack.content, format!("Encaminhei a tarefa `{task}` ao especialista. O resultado volta nesta conversa."));
        assert_eq!(ack.stop_reason.as_deref(), Some("end_turn"));
        assert!(ack.tool_calls.is_empty() && ack.thinking_blocks.is_empty() && ack.usage.is_none());
        assert!(check(&history, None, &work).is_none(), "manual retry");
        assert!(check(&history, Some(history.len()), &work).is_none(), "reopened history");
        assert!(check(&history, Some(2), &[]).is_none(), "unverified task");
        let mut pending = work.clone();
        pending[0]["status"] = json!("foundation:Pending");
        assert_eq!(check(&history, Some(2), &pending).unwrap().content, ack.content);
        for (key, value) in [("task", "test:other"), ("request", "test:other"),
            ("status", "foundation:Rejected"), ("status", "foundation:Completed")] {
            let mut other = work.clone();
            other[0][key] = json!(value);
            assert!(check(&history, Some(2), &other).is_none());
        }
        let mut wrong_call = history.clone();
        if let ContentBlock::ToolResult { tool_use_id, .. } = &mut wrong_call[3].content[0] {
            *tool_use_id = "unrelated".into();
        }
        assert!(check(&wrong_call, Some(2), &work).is_none());
        let mut retry = history.clone();
        if let ContentBlock::ToolResult { is_error, .. } = &mut retry[3].content[0] {
            *is_error = Some(true);
        }
        assert!(check(&retry, Some(2), &work).is_none());
        retry.extend_from_slice(&history[2..]);
        assert!(check(&retry, Some(2), &work).is_none(), "recovery after a failed dispatch");
        history[3] = result(&create(&mut db));
        assert!(check(&history, Some(2), &work).is_none(), "reused dispatch");
        history[3] = result(&accepted);
        history[2].content.push(ContentBlock::ToolUse {
            id: "other".into(), name: "search".into(), input: json!({}), reason: None,
        });
        assert!(check(&history, Some(2), &work).is_none(), "mixed batch");
    }

    fn configure_specialist(conn: &mut Connection) {
        let iri = |s, p, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let literal = |s, p, value: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: value.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        crate::owl::assert_raw_triples_with_tx(
            conn,
            &[
                iri(
                    "test:specialist-route",
                    "rdf:type",
                    "foundation:SoftwareSetting",
                ),
                iri(
                    "test:specialist-route",
                    "foundation:hasStatus",
                    "foundation:Completed",
                ),
                literal(
                    "test:specialist-route",
                    "foundation:settingKey",
                    "specialistDelegationRoutes:test:nova",
                ),
                literal(
                    "test:specialist-route",
                    "foundation:settingValue",
                    r#"[{"agent_iri":"test:widget-designer","request_starts":["analise","preciso de uma análise"],
                "required_terms":[["obrigações"],["cobrança"]]}]"#,
                ),
            ],
            "test",
        )
        .unwrap();
    }

    fn coordinated_fixture() -> Connection {
        let mut conn = crate::ai::functions::delegation::fixture();
        configure_specialist(&mut conn);
        let old = crate::eavto::query::get_by_entity_predicate(
            &conn,
            "test:specialist-route",
            "foundation:settingValue",
        )
        .unwrap()
        .triples;
        crate::eavto::store::retract_triples(&mut conn, &old, "test").unwrap();
        let routes = json!([
            {"agent_iri":"test:finance","capability":"análise financeira","request_starts":["analise","avalie","organize"],"required_terms":[["finanças","saúde financeira","dívidas","obrigações financeiras","planejamento financeiro"]]},
            {"agent_iri":"test:ontology","capability":"pesquisa da ontologia e modelagem","request_starts":["investigue","pesquise","modele","mapeie"],"required_terms":[["ontologia","esquema das classes","relações entre classes","modelo de dados"]]},
            {"agent_iri":"test:widget-designer","capability":"criação e ajuste de widgets","request_starts":[],"required_terms":[]},
            {"agent_iri":"test:automation","capability":"criação e alteração de automação e DataSync","request_starts":["crie","configure","ajuste","modifique","altere"],"required_terms":[["automação","automações","datasync","data sync"]]},
            {"agent_iri":"test:analyst","capability":"relatórios e análise de dados","request_starts":["gere","elabore","prepare","construa"],"required_terms":[["relatório","relatórios","análise de dados"]]},
            {"agent_iri":"test:po","capability":"produto, entregas e lançamento","request_starts":["planeje","organize","priorize","estruture"],"required_terms":[["entregas do produto","lançamento do produto","backlog do produto","roadmap do produto"]]}
        ]);
        let lit = |s, p, value: String| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value,
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let mut ts = vec![
            lit(
                "test:specialist-route",
                "foundation:settingValue",
                routes.to_string(),
            ),
            iri("test:widget", "rdf:type", "foundation:SoftwareSetting"),
            iri(
                "test:widget",
                "foundation:hasStatus",
                "foundation:Completed",
            ),
            lit(
                "test:widget",
                "foundation:settingKey",
                "widgetDesignDelegate:test:nova".into(),
            ),
            lit(
                "test:widget",
                "foundation:settingValue",
                "test:widget-designer".into(),
            ),
            iri("test:b", "rdf:type", "foundation:Objective"),
            iri("test:b", "foundation:hasStatus", "foundation:InProgress"),
        ];
        for route in routes.as_array().unwrap() {
            let id = route["agent_iri"].as_str().unwrap();
            ts.push(iri(id, "rdf:type", "foundation:SoftwareAgent"));
            ts.push(iri(
                id,
                "foundation:hasStatus",
                "foundation:Status_1773183515321",
            ));
        }
        crate::owl::assert_raw_triples_with_tx(&mut conn, &ts, "test").unwrap();
        conn
    }

    #[test]
    fn coordination_six_domains_route_one_task_and_one_receipt_to_a_without_displacing_b() {
        use super::super::focus;
        const C: &str = "test:conversation";
        for (target, request) in [
            (
                "test:finance",
                "Analise minhas finanças e identifique os compromissos prioritários.",
            ),
            (
                "test:ontology",
                "Pesquise a ontologia e mapeie as relações entre classes.",
            ),
            (
                "test:widget-designer",
                "Ajuste o widget de foundation:Project para apresentar tarefas.",
            ),
            (
                "test:automation",
                "Configure o DataSync para o projeto de demonstração.",
            ),
            ("test:analyst", "Gere um relatório das entregas por mês."),
            (
                "test:po",
                "Planeje o lançamento do produto e distribua as entregas.",
            ),
        ] {
            let mut conn = coordinated_fixture();
            let ids = vec!["test:objective".to_string()];
            let plan = plan_turn(
                &conn,
                "test:nova",
                request,
                Some(&ids),
                true,
                &focus::load(&conn, C).unwrap(),
            )
            .unwrap();
            let call = plan.delegation.expect(target);
            assert_eq!(call.name, "delegate_task");
            assert_eq!(call.input["agent_iri"], target);
            assert_eq!(call.input["objective_iri"], ids[0]);
            assert_eq!(call.input["instruction"], request);
            let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
            let [ContentBlock::ToolUse { input, .. }] = blocks.as_slice() else {
                panic!()
            };
            let submit = |conn: &mut Connection| {
                crate::ai::functions::delegation::create(
                    conn,
                    C,
                    "test:assistant",
                    "test:user",
                    input,
                    None,
                )
            };
            let sent = submit(&mut conn);
            assert!(sent.success, "{:?}", sent.error);
            let task = sent.result.unwrap()["results"][0]["iri"]
                .as_str()
                .unwrap()
                .to_string();
            let mut state = focus::load(&conn, C).unwrap();
            assert_eq!(state.delegation_origins[&task].user_message, "test:user");
            state.objectives.push(FocusObjective {
                id: "test:b".into(),
                title: "B".into(),
                status: "active".into(),
                summary: String::new(),
                parent_iri: None,
            });
            state.last_focus = vec!["test:b".into()];
            focus::save(&mut conn, C, &state).unwrap();
            let duplicate = submit(&mut conn).result.unwrap();
            assert_eq!(duplicate["results"][0]["iri"], task);
            assert_eq!(duplicate["results"][0]["reused"], true);
            for _ in 0..2 {
                if !focus::receipt_exists(&conn, C, &task, 1, "verified").unwrap() {
                    focus::record_receipt(
                        &mut conn,
                        C,
                        &task,
                        1,
                        "verified",
                        "test:receipt",
                        Some("foundation:Completed"),
                    )
                    .unwrap();
                }
            }
            let state = focus::load(&conn, C).unwrap();
            assert_eq!(state.task_receipts.len(), 1);
            assert_eq!(state.delegation_requests.len(), 1);
            assert_eq!(state.links["test:receipt"], ids);
            assert_eq!(state.last_focus, ["test:b"]);
        }
    }

    #[test]
    fn coordination_status_lookup_existing_flow_and_uncertain_intent_do_not_dispatch() {
        let conn = coordinated_fixture();
        let state = super::super::focus::load(&conn, "test:conversation").unwrap();
        for input in [
            "Qual o andamento da tarefa?",
            "Qual o título da classe?",
            "Execute a automação já configurada.",
            "Analise as finanças apenas se eu autorizar.",
            "Gere um relatório ou planeje o lançamento do produto?",
            "Configure o DataSync sem delegar.",
        ] {
            let plan = plan_turn(&conn, "test:nova", input, None, true, &state).unwrap();
            assert!(
                plan.delegation.is_none(),
                "{input}"
            );
        }
    }

    #[test]
    fn coordination_profile_guides_complex_work_without_imposing_a_read_quota() {
        use super::super::coordination::Coordinator;
        use crate::ai::tool_scope::Scope;
        let conn = coordinated_fixture();
        let scope = Scope::legacy();
        let policy = Coordinator::load(&conn, "test:nova", true, &scope).unwrap();
        assert!(policy.instruction.contains("owner foundation:ThisUser"));
        assert_eq!(policy.instruction.matches("test:").count(), 6);
        assert!(policy.instruction.contains("test:automation"));
        for (human, profile) in [
            (false, scope),
            (true, Scope::from_names(true, vec!["search".into()])),
        ] {
            let disabled = Coordinator::load(&conn, "test:nova", human, &profile).unwrap();
            assert!(disabled.instruction.is_empty());
        }
        assert!(!policy.instruction.contains("até duas"));
        assert!(policy.instruction.contains("Delegue pesquisa ou análise complexa"));
    }

    // @ac foundation:AcceptanceCriterion_1798555052541
    // @ac foundation:AcceptanceCriterion_1798555052582
    #[test]
    fn authorized_reads_survive_multiple_calls_errors_and_catalog_reconstruction() {
        use super::super::{coordination::Coordinator,loop_tools::build_conversation_tools_for_scope,tool_execution::chat_tool_allowed};
        use crate::ai::{functions::{execute_agent_read,ToolCall},tool_scope::Scope};
        let mut db=coordinated_fixture();
        let mut facts=Vec::new();
        let mut ids=Vec::new();
        for label in ["Aurora","Estrela","Planeta","Satélite"] {
            let id=format!("test:Class{}",ids.len());
            facts.push(Triple::new(&id,"rdf:type",Object::Iri("owl:Class".into())));
            facts.push(Triple::new(&id,"rdfs:label",Object::Literal{
                value:label.into(),datatype:Some("xsd:string".into()),language:None
            }));
            ids.push(id);
        }
        crate::owl::assert_raw_triples_with_tx(&mut db,&facts,"test").unwrap();
        let limited=Scope::from_names(true,vec!["search".into()]);
        assert!(chat_tool_allowed(&limited,"search"));
        for forbidden in ["class_graph","describe_class","delegate_task","assert_individual","invalid"]{
            assert!(!chat_tool_allowed(&limited,forbidden));
        }
        let scope=Scope::legacy();
        assert!(!chat_tool_allowed(&scope,"imaginary_read"));
        // Two synthetic adapter payloads: parsed object and serialized arguments.
        for as_string in [false,true] {
            for (i,(name,args)) in [
                ("search",json!({"type":"class","query":"Aurora","limit":4})),
                ("search",json!({"type":"class","query":"Estrela","limit":4})),
                ("search",json!({"type":"class","query":"Planeta","limit":25})),
                ("class_graph",json!({})),
                ("class_graph",json!({"class_iri":ids[0],"max_depth":1})),
                ("describe_class",json!({"iris":ids})),
                ("search",json!({"type":"class","limit":30})),
            ].into_iter().enumerate(){
                let instruction=Coordinator::load(&db,"test:nova",true,&scope).unwrap().instruction;
                assert!(instruction.contains("test:analyst") && instruction.contains("Delegue pesquisa"));
                let tools=build_conversation_tools_for_scope(&scope);
                for required in ["class_graph","search","describe_class","describe_individual","delegate_task","run_automation"]{
                    assert!(tools.iter().any(|tool|tool.name==required),"{required}");
                }
                assert!(chat_tool_allowed(&scope,name));
                let arguments=if as_string {serde_json::from_str(&args.to_string()).unwrap()} else {args};
                let result=execute_agent_read(&db,&ToolCall{name:name.into(),arguments},true);
                assert_eq!(result.success,i!=3,"{name} {i} {:?}",result.error);
                if i<3 {
                    assert!(result.result.unwrap().to_string().contains(&ids[i]));
                }
            }
        }
        assert_eq!(build_conversation_tools_for_scope(&limited).iter().filter(|t|t.name=="class_graph").count(),0);
    }

    #[test]
    fn coordination_leaves_ambiguous_destinations_to_model_without_dispatch() {
        let conn = coordinated_fixture();
        let state = super::super::focus::load(&conn, "test:conversation").unwrap();
        let plan = plan_turn(
            &conn,
            "test:nova",
            "Organize as finanças ou o lançamento do produto",
            None,
            true,
            &state,
        )
        .unwrap();
        assert!(plan.delegation.is_none());
    }

    #[test]
    fn configured_specialist_request_routes_without_an_explicit_new_topic() {
        use super::super::focus::{load, store_message_link};
        let mut conn = crate::ai::functions::delegation::fixture();
        const TEXT: &str =
            "Analise as obrigações atuais e cruze com os e-mails de cobrança de novembro.";
        let state = load(&conn, "test:conversation").unwrap();
        let original = plan_turn(&conn, "test:nova", TEXT, None, true, &state).unwrap();
        assert!(original.delegation.is_none() && original.focus_ids.is_empty());

        configure_specialist(&mut conn);
        let route = plan_turn(&conn, "test:nova", TEXT, None, true, &state).unwrap();
        assert!(route.focus_ids.is_empty());
        let call = route.delegation.unwrap();
        assert_eq!(call.input["agent_iri"], "test:widget-designer");
        assert_eq!(call.input["instruction"], TEXT);
        let ids = route.focus_ids;
        crate::owl::with_transaction(&mut conn, |conn| {
            store_message_link(
                conn,
                "test:conversation",
                "test:user",
                &ids,
                true,
                None,
            )?;
            store_message_link(
                conn,
                "test:conversation",
                "test:assistant",
                &ids,
                false,
                None,
            )
        })
        .unwrap();

        let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
        let [ContentBlock::ToolUse { id, input, .. }] = blocks.as_slice() else {
            panic!("Expected delegation");
        };
        let invoke = |conn: &mut Connection| {
            crate::ai::functions::delegation::create(
                conn,
                "test:conversation",
                "test:assistant",
                "test:user",
                input,
                None,
            )
        };
        let sent = invoke(&mut conn);
        assert!(sent.success, "{:?}", sent.error);
        let outcome = &sent.result.as_ref().unwrap()["results"][0];
        let task = outcome["iri"].as_str().unwrap();
        assert!(outcome["objective_iri"].is_null());
        let repeated = invoke(&mut conn);
        assert_eq!(repeated.result.unwrap()["results"][0]["iri"], task);
        let persisted = load(&conn, "test:conversation").unwrap();
        assert_eq!(persisted.links["test:user"], ids);
        assert_eq!(persisted.links["test:assistant"], ids);
        assert_eq!(persisted.task_origins[task], ids);
        crate::owl::with_transaction(&mut conn, |conn| {
            super::super::focus::record_receipt(
                conn,
                "test:conversation",
                task,
                1,
                "fixture",
                "test:receipt", None)
        })
        .unwrap();
        let persisted = load(&conn, "test:conversation").unwrap();
        assert_eq!(persisted.links["test:receipt"], ids);
        let followup = plan_turn(
            &conn,
            "test:nova",
            "Pode continuar.",
            None,
            true,
            &persisted,
        )
        .unwrap();
        assert_eq!(followup.focus_ids, ids);
        assert!(followup.delegation.is_none());

        let mut multiple = persisted.clone();
        multiple.objectives.push(FocusObjective {
            id: "second".into(),
            title: "Outro trabalho".into(),
            summary: "Uma análise separada".into(),
            status: "active".into(),
            parent_iri: None,
        });
        let selected = vec!["second".into(), "test:objective".into()];
        let combined =
            plan_turn(&conn, "test:nova", TEXT, Some(&selected), true, &multiple).unwrap();
        assert_eq!(combined.focus_ids.len(), 2);
        assert!(combined.delegation.unwrap().input["objective_iri"].is_null());

        for ignored in [
            "Analise as obrigações atuais.",
            "O que significa cobrança de obrigações?",
            "Não analise as obrigações de cobrança.",
            "Analise as obrigações de cobrança sem delegar.",
        ] {
            let plan = plan_turn(&conn, "test:nova", ignored, None, true, &state).unwrap();
            assert!(
                plan.delegation.is_none() && plan.focus_ids.is_empty(),
                "{ignored}"
            );
        }
        assert!(plan_turn(&conn, "test:nova", TEXT, None, false, &state)
            .unwrap()
            .delegation
            .is_none());
        let rejected = ContentBlock::ToolResult {
            tool_use_id: id.to_owned(),
            content: "rejected".into(),
            is_error: Some(true),
            duration_ms: None,
        };
        assert!(receipt(&[rejected], id).is_none());
    }

    #[test]
    fn opted_in_widget_request_creates_one_task_and_preserves_each_class() {
        let mut conn = crate::ai::functions::delegation::fixture();
        assert!(plan_widget(&conn, "test:nova", REQUEST).unwrap().is_none());
        let iri = |s, p, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let literal = |s, p, value: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: value.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri(
                    "test:widget-route",
                    "rdf:type",
                    "foundation:SoftwareSetting",
                ),
                iri(
                    "test:widget-route",
                    "foundation:hasStatus",
                    "foundation:Completed",
                ),
                literal(
                    "test:widget-route",
                    "foundation:settingKey",
                    "widgetDesignDelegate:test:nova",
                ),
                literal(
                    "test:widget-route",
                    "foundation:settingValue",
                    "test:widget-designer",
                ),
            ],
            "test",
        )
        .unwrap();

        crate::owl::assert_raw_triples(&mut conn, &[
            iri("foundation:Project", "rdf:type", "owl:Class"),
        ], "test").unwrap();
        let explicit = "Para o widget de foundation:Project, quero um Kanban para cada classe. Encaminhe esse ajuste visual ao especialista.";
        let call = plan_widget(&conn, "test:nova", explicit).unwrap().expect("keep the complete request");
        assert_eq!(call.input["instruction"], explicit);
        assert!(call.input["expected_result"].as_str().unwrap().contains("um Kanban para cada classe"));
        for ignored in [
            "Para o widget de foundation:Project, quero saber se devo delegar.",
            "Para o widget de test:Missing, quero um calendário. Encaminhe ao especialista.",
            "Para o widget de foundation:Project, quero uma lista. Não encaminhe ao especialista.",
            "Para o widget de foundation:Project, quero saber se pode mudar. Encaminhe ao especialista.",
            "Para o widget de foundation:Project, não encaminhe nenhum pedido.",
            "Para o widget de foundation:Project, quero um quadro. Encaminhe ao especialista?",
            "Para o widget de foundation:Project, quero um quadro. Encaminhe ao financeiro.",
            "O widget tem Kanban?",
            "Não aplique Kanban no widget.",
            "Aplique Kanban no widget sem delegar.",
            "Revise a feature do projeto.",
            "Aplique Kanban no widget aberto.",
            "Revise a resposta que falava sobre o widget de foundation:Project.",
        ] {
            assert!(
                plan_widget(&conn, "test:nova", ignored).unwrap().is_none(),
                "{ignored}"
            );
        }
        let started = std::time::Instant::now();
        let call = plan_widget(&conn, "test:nova", REQUEST).unwrap().unwrap();
        let planned = started.elapsed();
        assert_eq!(call.input["instruction"], REQUEST);
        assert_eq!(call.input["agent_iri"], "test:widget-designer");
        assert!(call.input["objective_iri"].is_null());
        let id = call.id.clone();
        let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
        let [ContentBlock::ToolUse { input, reason, .. }] = blocks.as_slice() else {
            panic!("expected one delegation");
        };
        assert!(reason.is_some());
        let invoke = |conn: &mut Connection| {
            crate::ai::functions::delegation::create(
                conn,
                "test:conversation",
                "test:assistant",
                "test:user",
                input,
                None,
            )
        };
        let result = invoke(&mut conn);
        let delegated = started.elapsed();
        assert!(result.success, "{:?}", result.error);
        let task = result.result.as_ref().unwrap()["results"][0]["iri"]
            .as_str()
            .unwrap();
        let repeated = invoke(&mut conn);
        let repeated = &repeated.result.as_ref().unwrap()["results"][0];
        assert_eq!(repeated["iri"], task);
        assert_eq!(repeated["reused"], true);

        let result_block = |content, is_error| ContentBlock::ToolResult {
            tool_use_id: id.clone(),
            content,
            is_error: Some(is_error),
            duration_ms: None,
        };
        let message = |role: &str, model: Option<&str>, content| AIConversationMessage {
            iri: format!("test:{role}"),
            role: role.into(),
            content,
            timestamp: 0,
            token_count: None,
            model: model.map(str::to_owned),
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
            tool_result_refs: Vec::new(),
        };
        let sender = message("assistant", Some(ROUTING_MODEL), blocks);
        let success = message(
            "user",
            None,
            vec![result_block(serde_json::to_string(&result).unwrap(), false)],
        );
        let failed = message(
            "user",
            None,
            vec![result_block("tool rejected".into(), true)],
        );
        assert!(latest_receipt(&[sender.clone(), success])
            .unwrap()
            .contains(task));
        eprintln!(
            "widget fixture: plan_ms={:.2} task_ms={:.2} receipt_ms={:.2}",
            planned.as_secs_f64() * 1000.0,
            delegated.as_secs_f64() * 1000.0,
            started.elapsed().as_secs_f64() * 1000.0
        );
        let mut generated = sender.clone();
        generated.model = Some("test:provider".into());
        generated.content.insert(0, ContentBlock::Text { text: "Delegado".into() });
        // @ac foundation:AcceptanceCriterion_1798557666752
        assert!(latest_receipt(&[generated, failed.clone()]).is_none());
        let check = |messages: &[AIConversationMessage]| {
            let mut system = String::new();
            let mut tools = vec![crate::ai::functions::delegation::definition()];
            after_failed_dispatch(messages, &mut system, &mut tools);
            (system, tools.len())
        };
        let mut mixed = sender.clone();
        mixed.content.push(ContentBlock::ToolUse {
            id: "lookup".into(), name: "search".into(), input: json!({}), reason: None,
        });
        assert_eq!(check(&[mixed,failed.clone()]),(String::new(),1));
        let mut unrelated = failed.clone();
        unrelated.content = vec![ContentBlock::Text { text: "new request".into() }];
        assert_eq!(check(&[sender.clone(),unrelated]),(String::new(),1));
        let mut recoverable = failed.clone();
        let mut err = crate::ai::functions::ToolResult {
            success:false, error:Some("Invalid Objective".into()),
            result: Some(json!({"recovery":"correct_once"})), concept:None,
        };
        recoverable.content = vec![result_block(serde_json::to_string(&err).unwrap(),true)];
        let (prompt,count) = check(&[sender.clone(),recoverable.clone()]);
        assert!(count==1 && prompt.contains("One correction"));
        err.result = Some(json!({"recovery":"stop"}));
        recoverable.content = vec![result_block(serde_json::to_string(&err).unwrap(),true)];
        let (prompt,count) = check(&[sender.clone(),recoverable]);
        assert!(count==0 && prompt.contains("Do not retry"));
        assert_eq!(check(&[sender.clone(),failed.clone()]).1,0);
        assert!(latest_receipt(&[sender, failed]).is_none());
    }
    fn people_fixture() -> Connection {
        use crate::eavto::{Object, Triple};
        let mut conn = crate::ai::functions::delegation::fixture();
        configure_specialist(&mut conn);
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[
            iri("foundation:Person", "rdf:type", "owl:Class"),
            iri("test:person-a", "rdf:type", "foundation:Person"),
            iri("test:ontologist", "rdf:type", "foundation:SoftwareAgent"),
            iri("test:ontologist", "foundation:hasStatus", "foundation:Status_1773183515321"),
        ], "test").unwrap();
        let value = crate::eavto::query::get_by_entity_predicate(
            &conn, "test:specialist-route", "foundation:settingValue"
        ).unwrap().triples;
        crate::eavto::store::retract_triples(&mut conn, &value, "test").unwrap();
        let routes = json!([{
            "agent_iri":"test:ontologist",
            "request_starts":["avalie","compare","pode","deduplique","verifique"],
            "required_terms":[["mesclagem","fusão","duplicadas","duplicatas","deduplique"],["pessoas","registros de pessoa"]],
            "verify_entity_class":"foundation:Person",
            "expected_guidance":"Avalie somente por leitura. Peça confirmação antes de editar."
        }]);
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[Triple::new(
            "test:specialist-route", "foundation:settingValue", Object::Literal {
                value: routes.to_string(), datatype: Some("xsd:string".into()), language: None
            }
        )], "test").unwrap();
        conn
    }

    #[test]
    fn person_merge_plan_routes_one_read_only_evaluation_and_checks_iris() {
        let conn = people_fixture();
        let state = super::super::focus::load(&conn, "test:conversation").unwrap();
        let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        let plan = plan_turn(&conn, "test:nova",
            "Avalie a mesclagem das pessoas test:person-a e test:person-missing.",
            None, true, &state).unwrap();
        let call = plan.delegation.unwrap();
        assert_eq!(call.name, "delegate_task");
        assert_eq!(call.input["agent_iri"], "test:ontologist");
        assert!(call.input["objective_iri"].is_null() && plan.focus_ids.is_empty());
        let expected = call.input["expected_result"].as_str().unwrap();
        assert!(expected.contains("Avalie somente por leitura"));
        assert!(expected.contains("test:person-a: instância vigente verificada"));
        assert!(expected.contains("test:person-missing: IRI não verificado"));
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), tx);
        assert!(plan_turn(&conn, "test:nova", "Avalie este resumo sobre pessoas.", None, true, &state)
            .unwrap().delegation.is_none());
    }

    // @ac foundation:AcceptanceCriterion_1798459940925
    // @ac foundation:AcceptanceCriterion_1798459940940
    #[test]
    fn preamble_followed_by_a_request_routes_once_without_a_goal() {
        use super::super::focus::{load, store_message_link};
        let mut conn = people_fixture();
        let initial = load(&conn, "test:conversation").unwrap();
        let request = "Eu notei que algumas pessoas estão duplicadas, pode ver se consegue organizar os cadastros?";
        let plan = plan_turn(&conn, "test:nova", request, None, true, &initial).unwrap();
        let call = plan.delegation.expect("missing configured route");
        assert_eq!(call.input["agent_iri"], "test:ontologist");
        assert_eq!(call.input["instruction"], request);
        let ids = plan.focus_ids;
        assert!(ids.is_empty() && call.input["objective_iri"].is_null());
        crate::owl::with_transaction(&mut conn, |conn| {
            store_message_link(conn, "test:conversation", "test:user", &ids, true, None)?;
            store_message_link(conn, "test:conversation", "test:assistant", &ids, false, None)
        }).unwrap();
        assert!(load(&conn, "test:conversation").unwrap().last_focus.is_empty());
        let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
        let [ContentBlock::ToolUse { input, .. }] = blocks.as_slice() else { panic!() };
        let mut wrong = input.clone();
        wrong["objective_iri"] = json!("foundation:Objective_not_verified");
        let invoke = |conn: &mut Connection, args: &serde_json::Value| {
            crate::ai::functions::delegation::create(
                conn, "test:conversation", "test:assistant", "test:user", args, None)
        };
        assert!(!invoke(&mut conn, &wrong).success);
        assert!(load(&conn, "test:conversation").unwrap().task_origins.is_empty());
        let first = invoke(&mut conn, input);
        assert!(first.success, "{:?}", first.error);
        let task = first.result.unwrap()["results"][0]["iri"].as_str().unwrap().to_owned();
        let retry = invoke(&mut conn, input).result.unwrap();
        assert_eq!(retry["results"][0]["iri"], task);
        assert_eq!(retry["results"][0]["reused"], true);
        let state = load(&conn, "test:conversation").unwrap();
        assert_eq!(state.task_origins.len(), 1);
        assert_eq!(state.task_origins[&task], ids);
        assert_eq!(state.links["test:user"], ids);
        assert_eq!(state.links["test:assistant"], ids);
        assert_eq!(state.objectives, initial.objectives);
        let status = plan_turn(&conn, "test:nova", "Como está a tarefa?", None, true, &state).unwrap();
        assert_eq!(status.focus_ids, ids);
        assert!(status.delegation.is_none());
        assert_eq!(load(&conn, "test:conversation").unwrap(), state);
    }

    // @ac foundation:AcceptanceCriterion_1798495035981
    #[test]
    fn progress_question_is_read_only_without_taking_an_unrelated_selection() {
        let conn = people_fixture();
        let mut state = super::super::focus::load(&conn, "test:conversation").unwrap();
        state.last_focus = state.objectives.iter().map(|o| o.id.clone()).collect();
        for question in [
            "Pode verificar o andamento das pessoas duplicadas?",
            "Pessoas duplicadas, pode verificar o andamento?",
            "Como está a tarefa?",
            "E aí, conseguiu?",
        ] {
            let plan = plan_turn(&conn, "test:nova", question, None, true, &state).unwrap();
            assert!(plan.delegation.is_none(), "{question}");
            assert!(plan.focus_ids.is_empty(), "{question}");
        }
        for text in [
            "Há pessoas duplicadas, não delegue.",
            "Há pessoas duplicadas, pode explicar o que isso significa?",
            "Há pessoas duplicadas, pode buscar outro assunto?",
            "O exemplo diz: “pode organizar as pessoas duplicadas?”",
            "Não faça nada, avalie apenas se há pessoas duplicadas.",
        ] {
            assert!(plan_turn(&conn, "test:nova", text, None, true, &state)
                .unwrap().delegation.is_none(), "{text}");
        }
    }


    // @ac foundation:AcceptanceCriterion_1798505964629
    #[test]
    fn objective_reorganization_uses_schema_and_only_acknowledges_verified_dispatch() {
        let mut conn = people_fixture();
        let mut state = super::super::focus::load(&conn, "test:conversation").unwrap();
        state.last_focus = vec!["test:objective".into()];
        let request = "Quero que você organize o objetivo como uma solução para o problema. A estratégia é o projeto Aurora.";
        let plan = |conn: &Connection, text: &str| plan_turn(conn, "test:nova", text, None, true, &state).unwrap();
        assert!(plan(&conn, request).delegation.is_none());
        let old = crate::eavto::query::get_by_entity_predicate(
            &conn, "test:specialist-route", "foundation:settingValue"
        ).unwrap().triples;
        crate::eavto::store::retract_triples(&mut conn, &old, "test").unwrap();
        let route = json!([{
            "agent_iri":"test:ontologist",
            "request_starts":["reorganize","quero que você organize","preciso que você reorganize"],
            "required_terms":[["objetivo"],["problema","solução"]],
            "existing_objective_required":true,
            "schema_classes":["foundation:Objective","foundation:Problem","foundation:Solution"],
            "expected_guidance":"Distinguir o objetivo, o obstáculo, a solução e o projeto. Confirmar alterações por leitura."
        }]);
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[Triple::new(
            "test:specialist-route", "foundation:settingValue", Object::Literal {
                value: route.to_string(), datatype: Some("xsd:string".into()), language: None
            }
        )], "test").unwrap();
        assert!(plan(&conn, request).delegation.is_none(), "missing schema");
        let classes = ["foundation:Problem","foundation:Solution","foundation:Objective"];
        for name in classes {
            if !crate::owl::Class::exists(&conn, name) {
                crate::owl::assert_raw_triples_with_tx(&mut conn, &[
                    Triple::new(name,"rdf:type",Object::Iri("owl:Class".into()))
                ],"test").unwrap();
            }
        }
        let unselected = plan_turn(&conn, "test:nova", request, None, true,
            &super::super::focus::FocusState::default()).unwrap();
        assert!(unselected.delegation.is_none());
        let before = crate::owl::current_snapshot_tx(&conn).unwrap();
        for negative in ["Como organizar o objetivo e a solução?", "Reorganize o objetivo e a solução sem delegar.",
            "Reorganize os documentos.", "Não reorganize o objetivo e a solução.", "Como está a tarefa?"] {
            assert!(plan(&conn, negative).delegation.is_none(), "{negative}");
        }
        let follow = plan(&conn,"Aqui está o problema. Preciso que você reorganize esse objetivo.");
        assert!(follow.delegation.is_some());
        let result = plan(&conn, request);
        assert_eq!(result.focus_ids, state.last_focus);
        let call = result.delegation.unwrap();
        assert_eq!(call.input["instruction"], request);
        assert_eq!(call.input["agent_iri"], "test:ontologist");
        assert_eq!(call.input["objective_iri"], "test:objective");
        for name in classes { assert!(call.input["expected_result"].as_str().unwrap().contains(name)); }
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(),before);
        for (msg, is_human) in [("test:user", true), ("test:assistant", false)] {
            super::super::focus::store_message_link(&mut conn, "test:conversation", msg, &result.focus_ids, is_human, None).unwrap();
        }
        let action = |conn: &mut Connection, input: &serde_json::Value| {
            crate::ai::functions::delegation::create(conn, "test:conversation", "test:assistant", "test:user", input, None)
        };
        let ack = |r: &ToolResult| receipt(&[ContentBlock::ToolResult {
            tool_use_id:"attempt".into(), content:serde_json::to_string(r).unwrap(),
            is_error:Some(!r.success), duration_ms:None
        }], "attempt");
        let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
        let [ContentBlock::ToolUse { input, reason: Some(_), .. }] = blocks.as_slice() else {
            panic!("missing normalized delegation");
        };
        let mut wrong = input.clone();
        wrong["objective_iri"] = json!("test:unknown");
        let refused = action(&mut conn,&wrong);
        assert!(!refused.success && ack(&refused).is_none());
        let first = action(&mut conn,input);
        assert!(first.success, "{:?}", first.error);
        let message = ack(&first).unwrap();
        let task = first.result.unwrap()["results"][0]["iri"].as_str().unwrap().to_owned();
        assert_eq!(message, task);
        let retry = action(&mut conn,input).result.unwrap();
        assert_eq!(retry["results"][0]["iri"], task);
        assert_eq!(retry["results"][0]["reused"], true);
        let saved = super::super::focus::load(&conn, "test:conversation").unwrap();
        for msg in ["test:user", "test:assistant"] {
            assert_eq!(saved.links[msg], state.last_focus);
        }
        assert_eq!(saved.select("A minha estratégia é esse projeto",None).unwrap(), state.last_focus);
        let progress = plan_turn(&conn, "test:nova", "Como está a tarefa?", None, true, &saved).unwrap();
        assert!(progress.delegation.is_none());
        assert_eq!(saved.task_origins.len(), 1);
        assert_eq!(saved.task_origins[&task], state.last_focus);
        assert_eq!(saved.objectives.len(), state.objectives.len());
    }

}
