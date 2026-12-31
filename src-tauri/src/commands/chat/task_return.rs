// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798546504160
// @ac foundation:AcceptanceCriterion_1798546504416
// @ac foundation:AcceptanceCriterion_1798546504894
//! A task's terminal commit enqueues an origin-scoped return. Only a new
//! marker is eligible on restart. Historic chat receipts are never replayed.
mod continuation;
pub(crate) mod evidence;
pub(crate) use continuation::Stage;
mod decision;
use super::{
    engine, focus, history_reset, settings, AiCancellationState, ConversationProcessingState,
};
use crate::ai::{ChatMessage, GenerateRequest, GenerateResponse};
use crate::commands::{chat_storage, log_backend};
use crate::owl::{self, Connection, DbExecutor};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Pending {
    pub run: i64,
    pub status: String,
    result_tx: i64,
    epoch: i64,
    agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) effects: Option<evidence::Effects>,
    // Only for a read-only failure without a specialist report. An empty
    // set means no scoped prerequisite was observed. Old receipts lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unreported_reads: Option<std::collections::BTreeSet<String>>,
    #[serde(default)]
    stopped: bool,
}

#[derive(Clone)]
pub(crate) struct Job {
    pub conversation: String,
    pub task: String,
    pub pending: Pending,
    context: continuation::Context,
    question: Option<String>,
    report: String,
}

// @ac foundation:AcceptanceCriterion_1798643381166
// Match direct reads to their actual input. A search result is discovery, not
// evidence of a definition. The caller binds each IRI to the read snapshot.
pub(crate) fn exact_iris(
    name: &str,
    args: &serde_json::Value,
    result: &crate::ai::functions::ToolResult,
) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    let Some(data) = result
        .result
        .as_ref()
        .filter(|_| result.success && result.error.is_none())
    else {
        return ids;
    };
    let (requested, rows) = match name {
        "describe_property" => (&args["operations"], &data["results"]),
        "describe_individual" => (&args["iris"], &data["individuals"]),
        "describe_class" => (&args["iris"], &data["classes"]),
        "get_automation" => {
            if let Some(id) = args["automation_iri"].as_str().filter(|id| !id.is_empty()) {
                if data.as_str().is_some_and(|text| !text.trim().is_empty()) {
                    ids.insert(id.to_owned());
                }
            }
            return ids;
        }
        _ => return ids,
    };
    let (Some(requested), Some(rows)) = (requested.as_array(), rows.as_array()) else {
        return ids;
    };
    if requested.len() != rows.len() {
        return ids;
    }
    for (op, row) in requested.iter().zip(rows) {
        let expected = if name == "describe_property" {
            if !op["query"].is_null()
                || !matches!(
                    row["property_type"].as_str(),
                    Some("object" | "datatype" | "annotation" | "rdf")
                )
            {
                continue;
            }
            op["iri"].as_str()
        } else {
            op.as_str()
        };
        if let Some(id) = expected.filter(|id| !id.trim().is_empty()) {
            if row["iri"] == id && row["error"].is_null() && row["found"] != false {
                ids.insert(id.to_owned());
            }
        }
    }
    ids
}

fn version(conn: &Connection, task: &str, predicate: &str) -> Result<i64, String> {
    let snapshot = owl::current_snapshot_tx(conn)?;
    Ok(
        crate::eavto::query::first_by_entity_predicate_as_of(conn, task, predicate, snapshot)
            .map_err(|e| e.to_string())?
            .map_or(0, |t| t.tx),
    )
}

fn iri(conn: &Connection, id: &str, prop: &str) -> Result<Option<String>, String> {
    owl::get_iri_property(conn, id, prop).map_err(|e| e.to_string())
}

// An authorization check must match a whole reference. Paths, fragments
// and embedded punctuation can distinguish two different entities.
fn mentioned_iris(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace()
        .map(|word| {
            // Strip prose outside the delimiters, preserving punctuation
            // inside the reference (for example, <test:doc!>).
            word.trim_end_matches(['.', ',', ';', '!', '?'])
                .trim_start_matches(|c: char| "`*<([{\"'“".contains(c))
                .trim_end_matches(|c: char| "`*>)]}\"'”".contains(c))
        })
        .filter(|word| word.contains(':'))
}

// Called in the task writer transaction. A child has only a parent, never
// a direct delegation origin. Store no reports, prompts or credentials here.
pub(crate) fn enqueue(
    conn: &mut Connection,
    conv: &str,
    task: &str,
    run: i64,
    status: &str,
) -> Result<(), String> {
    enqueue_observed(conn, conv, task, run, status, None, None)
}

pub(crate) fn enqueue_observed(
    conn: &mut Connection,
    conv: &str,
    task: &str,
    run: i64,
    status: &str,
    mut effects: Option<evidence::Effects>,
    unreported_assignment: Option<&str>,
) -> Result<(), String> {
    if iri(conn, task, "foundation:delegatedFromConversation")?.as_deref() != Some(conv)
        || iri(conn, conv, "foundation:generatedByTask")?.is_some()
        || !crate::core_ontology::conversation::is_active_conversation(conn, conv)
    {
        return Ok(());
    }
    let mut state = focus::load(conn, conv)?;
    if !state.task_origins.contains_key(task)
        || !state.delegation_origins.contains_key(task)
        || state
            .pending_returns
            .get(task)
            .is_some_and(|prior| prior.run >= run)
        || state.task_receipts.keys().any(|key| {
            serde_json::from_str::<(String, i64)>(key)
                .is_ok_and(|(id, attempt)| id == task && attempt >= run)
        })
    {
        return Ok(());
    }
    let Some(agent) = iri(conn, conv, "foundation:handledBy")? else {
        return Ok(());
    };
    let result_tx = version(conn, task, "foundation:result")?;
    if (result_tx <= run && status != "foundation:Status_1772570972069")
        || version(conn, task, "foundation:startedAt")? > run
    {
        return Ok(());
    }
    // @ac foundation:AcceptanceCriterion_1798643381166
    // Only the executor can identify a missing report. Scope the fallback
    // to the instruction that was sent, never the goal or diagnostic text.
    let unreported_reads = effects.as_mut().and_then(|e| {
        let reads = std::mem::take(&mut e.direct_reads);
        let assignment = unreported_assignment?;
        if status != "foundation:Rejected" || !e.only_reads() {
            return None;
        }
        let current = owl::get_literal_property(conn, task, "rdfs:comment")
            .ok()
            .flatten();
        let instruction = assignment
            .split_once("\n\nExpected result\n")
            .filter(|_| current.as_deref() == Some(assignment))
            .map_or("", |(text, _)| text);
        Some(
            mentioned_iris(instruction)
                .filter(|token| reads.contains(*token))
                .map(str::to_owned)
                .collect(),
        )
    });
    let epoch = state.history_through_tx;
    state.pending_returns.insert(
        task.into(),
        Pending {
            run,
            status: status.into(),
            result_tx,
            effects,
            unreported_reads,
            stopped: false,
            epoch,
            agent,
        },
    );
    focus::save(conn, conv, &state)
}

fn pending_boards(conn: &Connection) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    for conv in
        owl::find_entities_with_predicate(conn, crate::core_ontology::chat::CONVERSATION_FOCUS)
            .map_err(|e| e.to_string())?
    {
        if crate::core_ontology::chat::stored_focus(conn, &conv)?.is_some_and(|v| {
            v.get("pendingReturns")
                .and_then(|p| p.as_object())
                .is_some_and(|entries| !entries.is_empty())
        }) {
            result.push(conv);
        }
    }
    Ok(result)
}

fn valid(
    conn: &Connection,
    conv: &str,
    state: &focus::FocusState,
    task: &str,
    p: &Pending,
) -> Result<bool, String> {
    if iri(conn, conv, "foundation:generatedByTask")?.is_some()
        || p.epoch != state.history_through_tx
        || state.pending_returns.get(task) != Some(p)
        || !state.delegation_origins.contains_key(task)
        || iri(conn, conv, "foundation:handledBy")?.as_ref() != Some(&p.agent)
        || iri(conn, task, "foundation:delegatedFromConversation")?.as_deref() != Some(conv)
        || iri(conn, task, "foundation:hasStatus")?.as_ref() != Some(&p.status)
        || version(conn, task, "foundation:startedAt")? > p.run
        || version(conn, task, "foundation:result")? != p.result_tx
    {
        return Ok(false);
    }
    let objective = iri(conn, task, "foundation:taskObjective")?;
    let Some(assignee) = iri(conn, task, "foundation:assignee")? else {
        return Ok(false);
    };
    Ok(owl::is_instance_of(conn, task, "foundation:Task")
        && state.matches_delegation(task, objective.as_deref(), &assignee))
}

fn request_text(
    conn: &Connection,
    state: &focus::FocusState,
    conv: &str,
    task: &str,
    run: i64,
) -> Result<Option<String>, String> {
    let origin = &state.delegation_origins[task];
    let user = &origin.user_message;
    let mut question = None;
    let run = state.return_stages.get(task).map_or(run, |s| s.root_run);
    if !state.is_quarantined(user)
        && !state.is_task_receipt(user)
        && origin
            .content_blocks
            .iter()
            .all(|id| version(conn, id, "anthropic:text").is_ok_and(|v| v <= run))
        && iri(conn, user, "foundation:partOfConversation")?.as_deref() == Some(conv)
        && history_reset::load_window(conn, conv)?.visible(user)
        && focus::DelegationOrigin::load(conn, user)? == *origin
        && owl::get_literal_property(conn, user, "foundation:role")
            .map_err(|e| e.to_string())?
            .as_deref()
            == Some("user")
    {
        // Only the exact original human text. Never attach a later edit,
        // the active topic, thought blocks or the specialist's tool log.
        let parts = origin
            .content_blocks
            .iter()
            .filter(|b| owl::is_instance_of(conn, b, "anthropic:TextBlock"))
            .map(|b| {
                owl::get_literal_property(conn, b, "anthropic:text").map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let Some(parts) = parts.into_iter().collect::<Option<Vec<_>>>() else {
            return Ok(None);
        };
        if !parts.is_empty() {
            question = Some(parts.join("\n"))
        }
    }
    Ok(question)
}
fn next(conn: &Connection, conv: &str) -> Result<Option<Job>, String> {
    let state = focus::load(conn, conv)?;
    let mut jobs = state.pending_returns.iter().collect::<Vec<_>>();
    jobs.sort_by_key(|(_, p)| p.result_tx);
    for (task, pending) in jobs {
        if !valid(conn, conv, &state, task, pending)? {
            continue;
        }
        let question = request_text(conn, &state, conv, task, pending.run)?;
        let context = continuation::Context::load(conn, &state, conv, task, pending)?;
        let report = owl::get_literal_property(conn, task, "foundation:result")
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        return Ok(Some(Job {
            conversation: conv.into(),
            task: task.clone(),
            pending: pending.clone(),
            question,
            context,
            report,
        }));
    }
    Ok(None)
}

impl Job {
    pub(crate) fn current(&self, conn: &Connection) -> Result<bool, String> {
        let state = focus::load(conn, &self.conversation)?;
        if !valid(conn, &self.conversation, &state, &self.task, &self.pending)? {
            return Ok(false);
        }
        Ok(request_text(
            conn,
            &state,
            &self.conversation,
            &self.task,
            self.pending.run,
        )? == self.question)
    }
    fn summary(&self, reply: &GenerateResponse) -> Option<String> {
        let text = answer(reply)?;
        let uncertain = self
            .pending
            .effects
            .as_ref()
            .is_none_or(evidence::Effects::uncertain);
        let intro = match self.pending.status.as_str() {
            "foundation:Rejected" => "O especialista não concluiu o pedido. ",
            "foundation:Completed" if uncertain => {
                "O resultado do especialista ainda precisa de confirmação. "
            }
            "foundation:Completed" => "",
            _ => return None,
        };
        Some(format!(
            "{intro}{text}\n\nDetalhes na tarefa `{}`.",
            self.task
        ))
    }
    fn fallback(&self, stopped: bool) -> String {
        let message = match self.pending.status.as_str() {
            "foundation:Rejected" if stopped => "O especialista não concluiu o pedido. A verificação foi interrompida.",
            "foundation:Rejected" => "O especialista não concluiu o pedido. Não consegui verificar o impedimento. Confira o que ficou pendente antes de tentar novamente.",
            "foundation:Completed" if stopped => {
                "A verificação foi interrompida. O resultado do especialista está disponível."
            }
            "foundation:Completed" => {
                "O especialista registrou um relatório. Não consegui confirmar se o pedido foi atendido. Confira a cobertura antes de repetir qualquer ação."
            }
            "foundation:Status_1772570972069" => "A tarefa foi cancelada.",
            _ => "A tarefa foi interrompida.",
        };
        format!("{message} Consulte a tarefa `{}`.", self.task)
    }
}

fn finished_text(r: &GenerateResponse) -> bool {
    r.tool_calls.is_empty()
        && matches!(
            r.stop_reason.as_deref(),
            Some("stop" | "end_turn" | "completed" | "stop_sequence")
        )
        && !r.content.trim().is_empty()
}

fn answer(r: &GenerateResponse) -> Option<&str> {
    let text = r.content.trim();
    if !finished_text(r) || text.chars().count() > 900 {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if [
        "://",
        "www.",
        "@",
        "<think",
        "</think",
        "<tool",
        "</tool",
        "<|",
        "<start_of_turn>",
        "<end_of_turn>",
        "foundation:",
    ]
    .iter()
    .any(|tag| lower.contains(tag))
        || text.chars().any(|c| c.is_control() && !c.is_whitespace())
    {
        return None;
    }
    Some(text)
}

pub(crate) async fn recover(app: &AppHandle) {
    let ex = app.state::<DbExecutor>();
    match ex.read(pending_boards).await {
        Ok(boards) => {
            for conv in boards {
                wake(app, conv)
            }
        }
        Err(_) => log_backend("warn", "[TASK_RETURN] Could not read pending returns"),
    }
}

pub(crate) fn wake(app: &AppHandle, conv: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut failures = 0;
        loop {
            match step(&app, &conv).await {
                Ok(Step::Idle) => break,
                Ok(Step::More) => {
                    failures = 0;
                    continue;
                }
                Ok(Step::Busy) => {}
                Err(_) => {
                    failures += 1;
                    if failures >= 3 {
                        log_backend(
                            "warn",
                            "[TASK_RETURN] Delivery pending after a storage failure",
                        );
                        break;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    });
}

enum Step {
    Idle,
    Busy,
    More,
}

fn reserve_turn(
    turns: &AiCancellationState,
    processing: &ConversationProcessingState,
    conv: &str,
) -> Option<history_reset::Reservation> {
    let guard = history_reset::reserve(conv, true).ok()?;
    if processing.is_processing(turns, conv) || super::compaction::is_compacting(conv) {
        return None;
    }
    Some(guard)
}

async fn step(app: &AppHandle, conv: &str) -> Result<Step, String> {
    let turns = app.state::<AiCancellationState>();
    let processing = app.state::<ConversationProcessingState>();
    let ex = app.state::<DbExecutor>();
    // Same exclusive reservation as a reset. Never cancel the user's own
    // generation or let concurrent completion events race on one timeline.
    let Some(_guard) = reserve_turn(&turns, &processing, conv) else {
        return Ok(Step::Busy);
    };
    let name = conv.to_string();
    let Some(mut job) = ex.read(move |db| next(db, &name)).await? else {
        return Ok(Step::Idle);
    };
    let mut stopped = job.pending.stopped;
    let mut metadata = None;
    let mut text = job
        .context
        .previous
        .as_deref()
        .map(|id| job.confirmation(id));
    let mut measuring = None;
    if let Some(request) = job.request() {
        let mut cancel = turns.begin(conv);
        let started = std::time::Instant::now();
        tokio::select! {
            biased;
            _=&mut cancel=>{stopped=true;}
            result=decision::run(app,&ex,&job,request,&mut metadata)=> {
                match result {
                    Ok(summary) => text = Some(summary),
                    Err(category) => log_backend("warn", &format!("[TASK_RETURN] decision={category}")),
                }
            }
        }
        if stopped {
            job.stop(&ex).await?;
        }
        // The writer may have committed just before cancellation or loss of
        // its response. A committed stage also takes precedence over
        // an inconclusive or denied acknowledgment from the coordinator.
        if text.is_none() || job.context.next_stage.is_some() {
            let item = job.clone();
            let committed = ex
                .read(move |conn| {
                    let state = focus::load(conn, &item.conversation)?;
                    Ok(state
                        .return_stages
                        .iter()
                        .find_map(|(id, s)| s.from_attempt(&item).then(|| item.confirmation(id))))
                })
                .await?;
            text = committed.or(text);
        }
        measuring = Some(started.elapsed().as_millis() as i64);
    }
    let summary = text.unwrap_or_else(|| job.fallback(stopped));
    let model = metadata.as_ref().map(|(model, _)| model.as_str());
    let usage = metadata.as_ref().and_then(|(_, u)| u.as_ref());
    let tokens = usage.map(|u| {
        (
            u.input_tokens as usize,
            u.output_tokens as usize,
            u.cache_creation_input_tokens as usize,
            u.cache_read_input_tokens as usize,
        )
    });
    // Retry a failed write with the SAME text, never another model call.
    let mut receipt =
        chat_storage::publish_task_return(&ex, job.clone(), &summary, model, tokens, measuring)
            .await;
    if receipt.is_err() {
        receipt =
            chat_storage::publish_task_return(&ex, job, &summary, model, tokens, measuring).await;
    }
    if measuring.is_some() {
        app.emit(
            "ai-status",
            serde_json::json!({"status":null,"conversationId":conv}),
        )
        .ok();
    }
    let Ok(committed) = receipt else {
        log_backend(
            "warn",
            "[TASK_RETURN] Storage unavailable, keeping the return pending",
        );
        return Ok(Step::Idle);
    };
    if let Some(iri) = committed {
        app.emit(
            "chat-message-added",
            serde_json::json!({"conversationId":conv}),
        )
        .ok();
        if let (Some(model), Some(u)) = (model, usage) {
            let _ = chat_storage::log_api_call(
                &ex,
                app,
                model,
                u.input_tokens,
                u.output_tokens,
                u.cache_creation_input_tokens,
                u.cache_read_input_tokens,
                Some(conv),
                Some(&iri),
            )
            .await;
        }
    }
    Ok(Step::More)
}
// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798546504160
// @ac foundation:AcceptanceCriterion_1798546504416
// @ac foundation:AcceptanceCriterion_1798546504894
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::functions::delegation;
    use crate::commands::chat_storage;
    use crate::eavto::{Object, Triple};
    const C: &str = "test:conversation";
    fn fixture() -> (Connection, String, i64) {
        setup(true)
    }
    pub(super) fn setup(linked: bool) -> (Connection, String, i64) {
        let mut conn = delegation::fixture();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let lit = |s: &str, p: &str, o: &str| {
            Triple::new(
                s,
                p,
                Object::Literal {
                    value: o.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[
                iri("foundation:Completed", "rdf:type", "foundation:Status"),
                // The synthetic store uses the last assertion group for a property.
                // Declare the whole lifecycle together, including the initial state.
                iri(
                    "foundation:Task",
                    "foundation:allowedStatus",
                    "foundation:InProgress",
                ),
                iri(
                    "foundation:Task",
                    "foundation:allowedStatus",
                    "foundation:Completed",
                ),
                iri("foundation:Rejected", "rdf:type", "foundation:Status"),
                iri(
                    "foundation:Task",
                    "foundation:allowedStatus",
                    "foundation:Rejected",
                ),
                iri("test:user", "foundation:hasContentBlock", "test:source"),
                iri("test:source", "rdf:type", "anthropic:TextBlock"),
                lit(
                    "test:source",
                    "anthropic:text",
                    "Relate a produção da horta.",
                ),
                lit("test:user", "foundation:role", "user"),
                iri("test:b", "rdf:type", "foundation:Objective"),
                iri("test:b", "foundation:hasStatus", "foundation:InProgress"),
            ],
            "test",
        )
        .unwrap();
        if !linked {
            let mut state = focus::load(&conn, C).unwrap();
            state.links.clear();
            focus::save(&mut conn, C, &state).unwrap();
        }
        let args = serde_json::json!({"agent_iri":"test:widget-designer","objective_iri":linked.then_some("test:objective"),"instruction":"Revisar totais da horta","expected_result":"Total e cobertura"});
        let response = delegation::create(&mut conn, C, "test:assistant", "test:user", &args, None);
        assert!(response.success, "delegation setup: {:?}", response.error);
        let result = response.result.unwrap();
        let task = result["results"][0]["iri"].as_str().unwrap().to_string();
        let run = crate::owl::current_snapshot_tx(&conn).unwrap();
        crate::owl::assert_raw_triples_with_tx(
            &mut conn,
            &[lit(
                &task,
                "foundation:result",
                "Sete itens. Falta o período anterior.",
            )],
            "test",
        )
        .unwrap();
        crate::owl::replace_all_property_iris(
            &mut conn,
            &task,
            "foundation:hasStatus",
            &["foundation:Completed"],
            "test",
        )
        .unwrap();
        let mut s = focus::load(&conn, C).unwrap();
        let mut b = s.objectives[0].clone();
        b.id = "test:b".into();
        s.objectives.push(b);
        s.last_focus = vec!["test:b".into()];
        focus::save(&mut conn, C, &s).unwrap();
        (conn, task, run)
    }

    #[tokio::test]
    async fn pending_survives_reopen_and_result_commits_once_in_origin() {
        let (mut db, id, run) = fixture();
        assert!(pending_boards(&db).unwrap().is_empty());
        enqueue(&mut db, C, &id, run, "foundation:Completed").unwrap();
        enqueue(&mut db, C, &id, run, "foundation:Completed").unwrap();
        assert_eq!(pending_boards(&db).unwrap(), [C]);
        let before = focus::load(&db, C).unwrap();
        assert_eq!(before.pending_returns.len(), 1);
        let job = next(&db, C).unwrap().unwrap();
        let req = job.request().unwrap();
        assert!(
            req.tools
                .as_ref()
                .is_some_and(|ts| ts.iter().any(|t| t.name == "read_property_page"))
                && !req.supports_web_tools
                && req.blackboard_context.is_none()
        );
        assert_eq!(req.messages.len(), 1);
        let crate::ai::providers::MessageContent::Text(prompt) = &req.messages[0].content else {
            panic!("expected a single text payload");
        };
        let data: serde_json::Value = serde_json::from_str(prompt).unwrap();
        assert!(data["pedido"]
            .as_str()
            .unwrap()
            .contains("produção da horta"));
        assert!(data["relatorio"].as_str().unwrap().contains("Sete itens"));
        assert!(!prompt.contains("test:b"));
        let ex = DbExecutor::new_in_memory(db);
        let receipt = chat_storage::publish_task_return(
            &ex,
            job.clone(),
            "A horta teve sete itens. Falta o período anterior.",
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            chat_storage::publish_task_return(&ex, job, "Duplicada", None, None, None)
                .await
                .unwrap()
                .is_none()
        );
        ex.write(move |conn| {
            assert!(pending_boards(conn)?.is_empty());
            enqueue(conn, C, &id, run, "foundation:Completed")?;
            assert!(next(conn, C)?.is_none());
            let state = focus::load(conn, C)?;
            assert_eq!(state.links[&receipt], ["test:objective"]);
            assert_eq!(state.last_focus, before.last_focus);
            assert_eq!(state.task_receipts.len(), 1);
            assert_eq!(state.delegation_requests, before.delegation_requests);
            assert_eq!(
                crate::owl::get_literal_property(conn, &id, "foundation:result")
                    .unwrap()
                    .unwrap(),
                "Sete itens. Falta o período anterior."
            );
            Ok(String::new())
        })
        .await
        .unwrap();
    }
    #[test]
    fn changed_request_is_not_sent_to_provider_and_cancelled_task_never_claims_success() {
        let (mut db, id, run) = fixture();
        enqueue(&mut db, C, &id, run, "foundation:Completed").unwrap();
        crate::owl::assert_raw_triples_with_tx(
            &mut db,
            &[Triple::new(
                "test:user",
                "foundation:hasContentBlock",
                Object::Iri("test:edit".into()),
            )],
            "test",
        )
        .unwrap();
        let job = next(&db, C).unwrap().unwrap();
        assert!(job.request().is_none());
        let halt = "foundation:Status_1772570972069";
        crate::owl::assert_raw_triples_with_tx(
            &mut db,
            &[
                Triple::new(halt, "rdf:type", Object::Iri("foundation:Status".into())),
                Triple::new(
                    "foundation:Task",
                    "foundation:allowedStatus",
                    Object::Iri(halt.into()),
                ),
            ],
            "test",
        )
        .unwrap();
        let second = owl::current_snapshot_tx(&db).unwrap();
        owl::replace_all_property_iris(&mut db, &id, "foundation:hasStatus", &[halt], "test")
            .unwrap();
        enqueue(&mut db, C, &id, second, halt).unwrap();
        assert!(!job.current(&db).unwrap());
        let current = next(&db, C).unwrap().unwrap();
        assert!(current.request().is_none());
        assert!(current.fallback(false).contains("cancelada"));
    }
    #[test]
    fn no_origin_no_wake_and_older_attempt_cannot_win() {
        let (mut db, id, run) = fixture();
        enqueue(&mut db, C, "test:unrelated", run, "foundation:Completed").unwrap();
        assert!(next(&db, C).unwrap().is_none());
        enqueue(&mut db, C, &id, run, "foundation:Completed").unwrap();
        let job = next(&db, C).unwrap().unwrap();
        enqueue(&mut db, C, &id, run - 1, "foundation:Completed").unwrap();
        assert!(job.current(&db).unwrap());
        let mut s = focus::load(&db, C).unwrap();
        s.history_through_tx = crate::owl::current_snapshot_tx(&db).unwrap();
        focus::save(&mut db, C, &s).unwrap();
        assert!(!job.current(&db).unwrap());
    }
    #[test]
    fn no_race_with_send_replay_resets_or_concurrent_workers() {
        let turns = AiCancellationState::new();
        let processing = ConversationProcessingState::new();
        let id = "test:turn-reservation";
        let user = history_reset::reserve(id, false).unwrap();
        assert!(reserve_turn(&turns, &processing, id).is_none());
        drop(user);
        let current = turns.begin(id);
        assert!(reserve_turn(&turns, &processing, id).is_none());
        assert!(turns.has_running_turn(id));
        drop(current);
        assert!(processing.try_acquire(id));
        assert!(reserve_turn(&turns, &processing, id).is_none());
        processing.release(id);
        let first = reserve_turn(&turns, &processing, id).unwrap();
        assert!(reserve_turn(&turns, &processing, id).is_none());
        assert!(history_reset::reserve(id, true).is_err());
        drop(first);
        assert!(reserve_turn(&turns, &processing, id).is_some());
    }

    #[test]
    fn full_report_preserves_late_caveats_and_unavailable_synthesis_stays_linked() {
        let (mut db, id, run) = fixture();
        enqueue(&mut db, C, &id, run, "foundation:Completed").unwrap();
        let mut job = next(&db, C).unwrap().unwrap();
        job.report = "Colheita de teste. ".repeat(400) + "Falta a última semana.";
        let req = job.request().unwrap();
        assert!(
            req.tools
                .as_ref()
                .is_some_and(|ts| ts.iter().any(|t| t.name == "read_property_page"))
                && !req.supports_web_tools
                && req.messages.len() == 1
        );
        let crate::ai::providers::MessageContent::Text(prompt) = &req.messages[0].content else {
            panic!("expected a text payload");
        };
        let data: serde_json::Value = serde_json::from_str(prompt).unwrap();
        assert_eq!(data["relatorio"], job.report);
        assert!(job.report.ends_with("Falta a última semana."));
        let mut reply = GenerateResponse {
            content: "A colheita está documentada até a penúltima semana. Falta a última semana."
                .into(),
            tool_calls: vec![],
            thinking_blocks: vec![],
            stop_reason: Some("end_turn".into()),
            usage: None,
            model_used: None,
        };
        let linked = job.summary(&reply).unwrap();
        assert!(
            linked.contains(&id)
                && linked.contains("Falta a última semana.")
                && !linked.contains("Colheita de teste.")
        );
        for invalid in [
            "",
            "<think>privado</think>",
            "foundation:Task_000",
            "https://invalid.test",
        ] {
            reply.content = invalid.into();
            assert!(job.summary(&reply).is_none());
        }
        job.report = "Material reservado. ".repeat(2000);
        let clipped = job.request().unwrap();
        let crate::ai::providers::MessageContent::Text(brief) = &clipped.messages[0].content else {
            panic!()
        };
        assert!(
            brief.len() < 12000 && brief.contains("trecho omitido") && brief.contains("text_ref")
        );
        let fallback = job.fallback(false);
        assert!(fallback.contains(&id) && !fallback.contains("Material reservado"));
    }
    #[test]
    fn rejection_cancellation_and_bad_provider_do_not_announce_success() {
        let (mut db, id, run) = fixture();
        enqueue(&mut db, C, &id, run, "foundation:Completed").unwrap();
        let mut job = next(&db, C).unwrap().unwrap();
        for status in ["foundation:Rejected", "foundation:Status_1772570972069"] {
            job.pending.status = status.into();
            assert_eq!(job.request().is_some(), status == "foundation:Rejected");
            assert!(!job.fallback(false).contains("concluída"));
        }
        job.pending.status = "foundation:Completed".into();
        assert!(job.fallback(true).contains("interromp"));
        assert!(job.fallback(false).contains(&id));
        let mut r = crate::ai::GenerateResponse {
            content: "Relatório sintético".into(),
            tool_calls: vec![],
            thinking_blocks: vec![],
            stop_reason: Some("end_turn".into()),
            usage: None,
            model_used: None,
        };
        assert!(answer(&r).is_some());
        r.stop_reason = Some("length".into());
        assert!(answer(&r).is_none());
        r.stop_reason = Some("stop".into());
        r.tool_calls.push(crate::ai::ToolCall {
            id: "x".into(),
            name: "delegate_task".into(),
            input: serde_json::json!({}),
        });
        assert!(answer(&r).is_none());
    }
    #[tokio::test]
    async fn two_completions_in_reverse_order_keep_their_own_links_and_one_visible_answer() {
        let (mut db, first, run) = fixture();
        let second = "test:other".to_string();
        let mut state = focus::load(&db, C).unwrap();
        let origin = state.delegation_origins[&first].clone();
        state.delegation_origins.insert(second.clone(), origin);
        state
            .task_origins
            .insert(second.clone(), vec!["test:b".into()]);
        let iri = |p: &str, o: &str| Triple::new(&second, p, Object::Iri(o.into()));
        crate::owl::assert_raw_triples_with_tx(
            &mut db,
            &[
                iri("rdf:type", "foundation:Task"),
                iri("foundation:hasStatus", "foundation:Completed"),
                iri("foundation:delegatedFromConversation", C),
                iri("foundation:taskObjective", "test:b"),
                iri("foundation:assignee", "test:widget-designer"),
                Triple::new(
                    &second,
                    "foundation:result",
                    Object::Literal {
                        value: "O segundo agente entregou a revisão.".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
            ],
            "fixture",
        )
        .unwrap();
        focus::save(&mut db, C, &state).unwrap();
        enqueue(&mut db, C, &second, run, "foundation:Completed").unwrap();
        enqueue(&mut db, C, &first, run, "foundation:Completed").unwrap();
        let ex = DbExecutor::new_in_memory(db);
        for (id, objective) in [(first, "test:objective"), (second, "test:b")] {
            let (tx, rx) = tokio::sync::oneshot::channel();
            ex.write(move |db| {
                let job = next(db, C)?.unwrap();
                assert_eq!(job.task, id);
                let _ = tx.send(job);
                Ok(String::new())
            })
            .await
            .unwrap();
            let job = rx.await.unwrap();
            let text = if objective == "test:b" {
                "A revisão foi entregue."
            } else {
                "A horta teve sete itens."
            };
            let stored = chat_storage::publish_task_return(
                &ex,
                job,
                text,
                Some("test:model"),
                Some((30, 8, 0, 10)),
                Some(1200),
            )
            .await
            .unwrap()
            .unwrap();
            ex.write(move |db| {
                let saved = focus::load(db, C)?;
                assert_eq!(saved.links[&stored], [objective]);
                assert_eq!(saved.last_focus, ["test:b"]);
                assert!(saved.is_task_receipt(&stored));
                assert!(
                    matches!(chat_storage::load_content_blocks(db,&stored)?.as_slice(),
                    [chat_storage::ContentBlock::Text{text:reply}] if reply==text)
                );
                Ok(String::new())
            })
            .await
            .unwrap();
        }
        ex.write(|db| {
            let saved = focus::load(db, C)?;
            assert!(saved.pending_returns.is_empty());
            assert_eq!(saved.task_receipts.len(), 2);
            Ok(String::new())
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn durable_return_reopens_the_synthetic_database_and_keeps_attempts_independent() {
        reopen(true).await;
        reopen(false).await;
    }
    async fn reopen(linked: bool) {
        let (mut db, task, run) = setup(linked);
        enqueue(&mut db, C, &task, run, "foundation:Completed").unwrap();
        crate::owl::assert_raw_triples_with_tx(
            &mut db,
            &[
                Triple::new(
                    "foundation:result",
                    "rdf:type",
                    Object::Iri("owl:DatatypeProperty".into()),
                ),
                Triple::new(
                    "foundation:result",
                    "rdfs:domain",
                    Object::Iri("foundation:Task".into()),
                ),
                Triple::new(
                    "foundation:result",
                    "rdfs:range",
                    Object::Iri("xsd:string".into()),
                ),
            ],
            "test",
        )
        .unwrap();
        // A disk snapshot of the standalone in-memory fixture, never a Foundation profile.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test-return.db");
        db.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
        drop(db);
        let db = Connection::open(path).unwrap();
        assert_eq!(pending_boards(&db).unwrap(), [C]);
        let job = next(&db, C).unwrap().unwrap();
        let ex = DbExecutor::new_in_memory(db);
        let first = chat_storage::publish_task_return(
            &ex,
            job.clone(),
            "Síntese da primeira tentativa.",
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let task2 = task.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        ex.write(move |db| {
            assert!(pending_boards(db)?.is_empty());
            let next_run = owl::current_snapshot_tx(db).unwrap();
            owl::Individual::new(&task2)
                .replace_property_literals(
                    db,
                    "foundation:result",
                    vec![Object::Literal {
                        value: "Período revisado.".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    }],
                    "test",
                )
                .map_err(|e| e.to_string())?;
            enqueue(db, C, &task2, next_run, "foundation:Completed")?;
            let _ = tx.send(next(db, C)?.unwrap());
            Ok(String::new())
        })
        .await
        .unwrap();
        let follow = rx.await.unwrap();
        assert!(follow.pending.run > run);
        assert_eq!(follow.report, "Período revisado.");
        assert!(chat_storage::publish_task_return(
            &ex,
            job,
            "Tentativa atrasada.",
            None,
            None,
            None
        )
        .await
        .unwrap()
        .is_none());
        let second = chat_storage::publish_task_return(
            &ex,
            follow,
            "Síntese após revisão.",
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_ne!(first, second);
        ex.write(move |db| {
            let state = focus::load(db, C)?;
            assert!(state.pending_returns.is_empty());
            assert_eq!(state.task_receipts.len(), 2);
            assert_eq!(state.links[&first], state.links[&second]);
            Ok(String::new())
        })
        .await
        .unwrap();
    }

    #[test]
    fn rejected_attempt_gets_a_real_decision_turn() {
        let (mut db, id, run) = fixture();
        owl::replace_all_property_iris(
            &mut db,
            &id,
            "foundation:hasStatus",
            &["foundation:Rejected"],
            "test",
        )
        .unwrap();
        enqueue(&mut db, C, &id, run, "foundation:Rejected").unwrap();
        let job = next(&db, C).unwrap().unwrap();
        assert!(
            job.request().is_some(),
            "rejection stopped before NOVA could decide"
        );
    }

    #[test]
    fn partial_attempt_allows_verifying_missing_evidence() {
        let (mut db, id, run) = setup(false);
        enqueue(&mut db, C, &id, run, "foundation:Completed").unwrap();
        let job = next(&db, C).unwrap().unwrap();
        let r = job.request().unwrap();
        assert!(
            r.tools
                .unwrap_or_default()
                .iter()
                .any(|t| t.name == "read_property_page"),
            "partial report could only be summarized"
        );
    }
}

#[cfg(test)]
mod scenarios;
