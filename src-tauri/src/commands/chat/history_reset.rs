// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798497907947
use crate::core_ontology::{chat, conversation};
use crate::owl::{Connection, DbExecutor};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use tauri::{Emitter, State};

use super::{compaction, focus, AiCancellationState, ConversationProcessingState};

const BUSY: &str = "Aguarde o fim da atividade nesta conversa para limpar o chat.";
const EXPIRED: &str = "Esta mensagem pertence ao histórico anterior.";

// The processing queue does not cover preparation, question answers or replay.
// Allow normal actions to overlap as before. Serialize a single-use answer and exclude resets while any action runs.
static ACTIVE: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);
pub(super) struct Reservation(String);

// A remount may request recovery while a submitted message is still being
// prepared. Do not reclaim the same message or cancel its live provider.
pub(super) fn is_reserved(id: &str) -> bool {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).contains_key(id)
}

pub(super) fn reserve(id: &str, exclusive: bool) -> Result<Reservation, String> {
    let mut map = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    match map.get_mut(id) {
        Some(count) if exclusive || *count == 0 => return Err(BUSY.into()),
        Some(count) => *count += 1,
        None => {
            map.insert(id.to_string(), if exclusive { 0 } else { 1 });
        }
    }
    Ok(Reservation(id.to_owned()))
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut map = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = map.get_mut(&self.0) {
            if *n <= 1 {
                map.remove(&self.0);
            } else {
                *n -= 1;
            }
        }
    }
}

pub(crate) struct Window(Option<HashSet<String>>);
impl Window {
    pub(crate) fn visible(&self, id: &str) -> bool {
        self.0.as_ref().is_none_or(|ids| ids.contains(id))
    }
    pub(crate) fn retain(&self, ids: &mut Vec<String>) {
        if self.0.is_some() {
            ids.retain(|id| self.visible(id));
        }
    }
    pub(super) fn require(&self, id: &str) -> Result<(), String> {
        if self.visible(id) {
            Ok(())
        } else {
            Err(EXPIRED.into())
        }
    }
}
pub(crate) fn boundary(conn: &Connection, id: &str) -> Result<i64, String> {
    chat::history_through(conn, id)
}
pub(crate) fn load_window(conn: &Connection, id: &str) -> Result<Window, String> {
    let tx = boundary(conn, id)?;
    if tx == 0 {
        return Ok(Window(None));
    }
    chat::messages_after(conn, id, tx)
        .map(|ids| Window(Some(ids)))
        .map_err(|e| e.to_string())
}

fn ensure_question(conn: &Connection, id: &str, tool: &str) -> Result<(), String> {
    let tx = boundary(conn, id)?;
    if !chat::question_in_window(conn, id, tx, tool).map_err(|e| e.to_string())? {
        return Err(EXPIRED.into());
    }
    Ok(())
}

pub(super) async fn question(executor: &DbExecutor, id: &str, tool: &str) -> Result<(), String> {
    let (conversation, tool) = (id.to_owned(), tool.to_owned());
    executor
        .read(move |conn| ensure_question(conn, &conversation, &tool))
        .await
}

fn clear(conn: &mut Connection, id: &str) -> Result<(), String> {
    if !conversation::is_human_conversation(conn, id).map_err(|e| e.to_string())? {
        return Err("A limpeza está disponível apenas em conversas do usuário.".into());
    }
    let mut state = focus::load(conn, id)?;
    let tx = chat::history_watermark(conn, id).map_err(|e| e.to_string())?;
    if state.history_through_tx >= tx && state.last_focus.is_empty() {
        return Ok(());
    }
    state.history_through_tx = state.history_through_tx.max(tx);
    state.last_focus.clear();
    focus::save(conn, id, &state)
}

#[tauri::command]
pub async fn chat__clear_history(
    conversation_id: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
    cancellation: State<'_, AiCancellationState>,
    processing: State<'_, ConversationProcessingState>,
) -> Result<(), String> {
    let _reservation = reserve(&conversation_id, true)?;
    if processing.is_processing(&cancellation, &conversation_id)
        || compaction::is_compacting(&conversation_id)
    {
        return Err(BUSY.into());
    }
    let id = conversation_id.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            crate::owl::with_transaction(conn, |conn| clear(conn, &id))?;
            Ok(String::new())
        })
        .await?;
    let id = conversation_id.clone();
    tokio::task::spawn_blocking(move || crate::ai::local::forget_conversation(&id))
        .await
        .map_err(|e| e.to_string())?;
    let _ = app.emit(
        "chat-history-cleared",
        serde_json::json!({"conversationId":conversation_id}),
    );
    Ok(())
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798497907947
#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::chat_storage::{
        load_compaction_block, load_conversation_history, load_focused_messages,
    };
    use crate::eavto::{store, Object, Triple};
    use crate::owl::{Connection, DbExecutor};

    const C: &str = "test:current";
    const OTHER: &str = "test:other";
    fn iri(s: &str, p: &str, o: &str) -> Triple {
        Triple::new(s, p, Object::Iri(o.into()))
    }
    fn literal(s: &str, p: &str, v: &str) -> Triple {
        Triple::new(
            s,
            p,
            Object::Literal {
                value: v.into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        )
    }
    fn message(id: &str, conv: &str, role: &str) -> Vec<Triple> {
        vec![
            iri(id, "rdf:type", "foundation:AIConversationMessage"),
            iri(id, "foundation:partOfConversation", conv),
            Triple::new(
                id,
                "foundation:sentAt",
                Object::DateTime("2026-01-02T00:00:01Z".into()),
            ),
            literal(id, "foundation:role", role),
            iri(id, "foundation:hasContentBlock", &format!("{id}:text")),
            iri(&format!("{id}:text"), "rdf:type", "anthropic:TextBlock"),
            literal(
                &format!("{id}:text"),
                "anthropic:text",
                match id {
                    "test:new" => "ok",
                    "test:oldreply" => "Posso consultar os dois registros?",
                    _ => "Pedido de consulta em análise",
                },
            ),
        ]
    }
    fn setup(conn: &mut Connection) {
        let prop = "foundation:conversationFocusState";
        let mut rows = vec![
            iri("foundation:AIConversation", "rdf:type", "owl:Class"),
            iri(prop, "rdf:type", "owl:DatatypeProperty"),
            iri(prop, "rdfs:domain", "foundation:AIConversation"),
            iri(prop, "rdfs:range", "xsd:string"),
            iri(C, "rdf:type", "foundation:AIConversation"),
            iri(OTHER, "rdf:type", "foundation:AIConversation"),
            iri(C, "foundation:hasParticipant", "foundation:ThisUser"),
            iri(OTHER, "foundation:hasParticipant", "foundation:ThisUser"),
            iri(C, "foundation:summaryUpToMessage", "test:old"),
            iri(
                "test:oldreply",
                "foundation:hasContentBlock",
                "test:question",
            ),
            iri("test:question", "rdf:type", "anthropic:ToolUseBlock"),
            literal("test:question", "anthropic:toolName", "ask_question"),
            literal("test:question", "anthropic:toolUseId", "pending"),
            iri("test:t", "foundation:taskObjective", "test:a"),
            iri("test:a", "rdf:type", "foundation:Objective"),
            iri("test:b", "rdf:type", "foundation:Objective"),
            iri("test:a", "foundation:hasStatus", "foundation:InProgress"),
            iri("test:b", "foundation:hasStatus", "foundation:InProgress"),
            iri("test:cost", "foundation:generatedByConversation", C),
        ];
        rows.extend(message("test:old", C, "user"));
        rows.extend(message("test:oldreply", C, "assistant"));
        rows.extend(message("test:receipt", C, "assistant"));
        rows.extend(message("test:separate", OTHER, "assistant"));
        store::assert_triples(conn, &rows, "test").unwrap();
        let state:super::super::focus::FocusState=serde_json::from_value(serde_json::json!({
            "objectives":[{"id":"test:a"},{"id":"test:b"}],
            "lastFocus":["test:a"],"links":{"test:old":["test:a","test:b"],"test:receipt":["test:a"]},
            "taskOrigins":{"test:t":["test:a"]},"taskReceipts":{"old":["test:receipt","digest"]},
            "taskStatus":{"test:t":"foundation:Completed"}
        })).unwrap();
        super::super::focus::save(conn, C, &state).unwrap();
    }

    #[tokio::test]
    async fn reset_is_local_durable_and_excludes_old_messages_from_all_history_readers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-history.sqlite");
        let mut conn = crate::eavto::initialize_db(&path).unwrap();
        setup(&mut conn);
        let mut before = super::super::focus::load(&conn, C).unwrap();
        assert_eq!(before.objectives.len(), 2);
        crate::owl::with_transaction(&mut conn, |c| clear(c, C)).unwrap();
        drop(conn);
        let mut conn = crate::eavto::initialize_db(&path).unwrap();
        assert!(!load_window(&conn, C).unwrap().visible("test:old"));
        let after = boundary(&conn, C).unwrap();
        assert!(chat::recent_in_window(&conn, C, after, 1, 0)
            .unwrap()
            .is_empty());
        assert!(chat::recent_in_window(&conn, C, after, 10, 1)
            .unwrap()
            .is_empty());
        assert!(load_window(&conn, OTHER).unwrap().visible("test:separate"));
        assert!(crate::owl::is_instance_of(
            &conn,
            "test:old",
            "foundation:AIConversationMessage"
        ));
        assert_eq!(
            crate::owl::get_iri_property(&conn, "test:t", "foundation:taskObjective")
                .unwrap()
                .as_deref(),
            Some("test:a")
        );
        assert_eq!(
            crate::owl::get_iri_property(&conn, "test:cost", "foundation:generatedByConversation")
                .unwrap()
                .as_deref(),
            Some(C)
        );
        let after = super::super::focus::load(&conn, C).unwrap();
        before.last_focus.clear();
        before.history_through_tx = after.history_through_tx;
        assert_eq!(after, before);
        assert!(!super::super::recovery::has_pending_user_message(&conn, C));
        assert!(ensure_question(&conn, C, "pending").is_err());
        crate::owl::with_transaction(&mut conn, |c| clear(c, C)).unwrap();
        assert_eq!(after, super::super::focus::load(&conn, C).unwrap());
        let executor = DbExecutor::new(conn, path);
        assert!(load_conversation_history(&executor, C, 4096)
            .await
            .unwrap()
            .0
            .is_empty());
        assert!(load_focused_messages(
            &executor,
            C,
            vec!["test:old".into(), "test:receipt".into()],
            4096
        )
        .await
        .unwrap()
        .is_empty());
        assert!(
            load_conversation_history(&executor, OTHER, 4096)
                .await
                .unwrap()
                .0
                .len()
                == 1
        );
        // The new event deliberately has the same wall time as the previous ones.
        executor
            .write(move |conn| {
                store::assert_triples(conn, &message("test:new", C, "user"), "test")
                    .map_err(|e| e.to_string())?;
                let window = load_window(conn, C)?;
                assert!(window.visible("test:new") && !window.visible("test:oldreply"));
                let after = boundary(conn, C)?;
                assert_eq!(chat::recent_in_window(conn, C, after, 1, 0)?, ["test:new"]);
                assert!(chat::recent_in_window(conn, C, after, 1, 1)?.is_empty());
                Ok(String::new())
            })
            .await
            .unwrap();
        let history = load_conversation_history(&executor, C, 4096)
            .await
            .unwrap()
            .0;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].iri, "test:new");
        assert!(
            matches!(history[0].content.as_slice(),[crate::commands::chat_storage::ContentBlock::Text{text}] if text=="ok")
        );
        executor
            .read(|conn| {
                let reloaded = super::super::focus::load(conn, C)?;
                let plan = super::super::delegation_routing::plan_turn(
                    conn,
                    "test:agent",
                    "ok",
                    None,
                    true,
                    &reloaded,
                )?;
                assert!(
                    plan.delegation.is_none()
                        && plan.new_objective.is_none()
                        && plan.focus_ids.is_empty()
                );
                assert!(ensure_question(conn, C, "pending").is_err());
                assert!(load_window(conn, C)?.require("test:old").is_err());
                assert_eq!(reloaded.task_origins.len(), 1);
                assert_eq!(reloaded.task_receipts.len(), 1);
                Ok(())
            })
            .await
            .unwrap();
        let (summary, old) = load_compaction_block(&executor, C).await.unwrap();
        assert!(old.is_empty() && summary.is_none());
    }

    #[test]
    fn an_answer_is_bound_to_one_pending_question_in_one_conversation() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        setup(&mut conn);
        assert!(ensure_question(&conn, OTHER, "pending").is_err());
        assert!(ensure_question(&conn, C, "pending").is_ok());
        let mut reply = message("test:reply", C, "user");
        reply.extend([
            iri("test:reply", "foundation:hasContentBlock", "test:result"),
            iri("test:result", "anthropic:resultOf", "test:question"),
            literal("test:result", "anthropic:resultContent", "ok"),
        ]);
        store::assert_triples(&mut conn, &reply, "test").unwrap();
        assert!(ensure_question(&conn, C, "pending").is_err());
        assert!(ensure_question(&conn, C, "unknown").is_err());
    }

    #[tokio::test]
    async fn live_confirmation_executes_once_and_retry_reuses_the_same_task_and_receipt() {
        use crate::ai::functions::delegation;
        use crate::commands::chat_storage::{create_user_message_raw, ContentBlock};
        let mut conn = delegation::fixture();
        let conversation = "test:conversation";
        let mut input = message("test:user", conversation, "user");
        input.extend(message("test:assistant", conversation, "assistant"));
        input.push(iri(
            conversation,
            "foundation:ingestionInternalSession",
            "test:internal",
        ));
        input.extend([
            iri(
                "test:assistant",
                "foundation:hasContentBlock",
                "test:pending-question",
            ),
            iri(
                "test:pending-question",
                "rdf:type",
                "anthropic:ToolUseBlock",
            ),
            literal(
                "test:pending-question",
                "anthropic:toolName",
                "ask_question",
            ),
            literal("test:pending-question", "anthropic:toolUseId", "request-01"),
            iri("test:foreign", "foundation:partOfConversation", OTHER),
            iri("test:foreign", "foundation:hasContentBlock", "test:aaa"),
            iri("test:aaa", "rdf:type", "anthropic:ToolUseBlock"),
            literal("test:aaa", "anthropic:toolName", "ask_question"),
            literal("test:aaa", "anthropic:toolUseId", "request-01"),
        ]);
        store::assert_triples(&mut conn, &input, "test").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("answers.sqlite");
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
        drop(conn);
        let conn = crate::eavto::initialize_db(&path).unwrap();
        let executor = DbExecutor::new(conn, path);
        question(&executor, conversation, "request-01")
            .await
            .unwrap();
        let answer = serde_json::to_string(&[ContentBlock::ToolResult {
            tool_use_id: "request-01".into(),
            content: "ok".into(),
            is_error: None,
            duration_ms: None,
        }])
        .unwrap();
        let reply = create_user_message_raw(&executor, conversation, &answer)
            .await
            .unwrap();
        assert!(question(&executor, conversation, "request-01")
            .await
            .is_err());
        assert!(question(&executor, OTHER, "request-01").await.is_ok());
        executor.write(move |db|{
            let response=crate::commands::chat_storage::load_content_blocks(db,&reply)?;
            assert!(matches!(response.as_slice(),[ContentBlock::ToolResult{tool_use_id,content,..}] if tool_use_id=="request-01" && content=="ok"));
            // Fixed provider output for the explicitly confirmed read-only review.
            let args=serde_json::json!({"agent_iri":"test:widget-designer","objective_iri":"test:objective","instruction":"Review the layout","expected_result":"Validated layout"});
            let dispatch=|c:&mut Connection|delegation::create(c,conversation,"test:assistant","test:user",&args,None);
            let task=dispatch(db).result.unwrap()["results"][0]["iri"].as_str().unwrap().to_owned();
            let retry=dispatch(db).result.unwrap();
            assert_eq!(retry["results"][0]["iri"],task);
            assert_eq!(retry["results"][0]["reused"],true);
            for _ in 0..2 {
                if !focus::receipt_exists(db,conversation,&task,1,"done")? {
                    focus::record_receipt(db,conversation,&task,1,"done","test:ack",Some("foundation:Completed"))?;
                }
            }
            let state=focus::load(db,conversation)?;
            assert_eq!(state.task_origins.len(),1);
            assert_eq!(state.task_receipts.len(),1);
            assert_eq!(state.links["test:ack"],["test:objective"]);
            Ok(String::new())
        }).await.unwrap();
    }

    #[test]
    fn personal_objectives_survive_real_history_boundary_without_becoming_work_links() {
        use super::super::{
            conversation::NOVA_CONVERSATION as nova, delegation_routing::plan_conversation_turn,
        };
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        setup(&mut conn);
        let mut rows = message("test:pending", nova, "user");
        rows.extend([
            iri(nova, "rdf:type", "foundation:AIConversation"),
            iri(nova, "foundation:hasParticipant", "foundation:ThisUser"),
            iri("test:a", "foundation:objectiveOwner", "foundation:ThisUser"),
            literal("test:a", "rdfs:label", "Horta"),
            iri("test:b", "foundation:relatedTo", "foundation:ThisUser"),
            literal("test:b", "rdfs:label", "Referência"),
        ]);
        store::assert_triples(&mut conn, &rows, "test").unwrap();
        let ask = |db: &Connection| {
            let state = focus::load(db, nova).unwrap();
            assert!(
                state.objectives.is_empty()
                    && state.links.is_empty()
                    && state.task_origins.is_empty()
            );
            let plan = plan_conversation_turn(
                db,
                nova,
                "test:nova",
                "Quais meus objetivos?",
                None,
                true,
                &state,
            )
            .unwrap();
            assert!(plan.new_objective.is_none() && plan.delegation.is_none());
            plan.status_reply.unwrap()
        };
        let before = ask(&conn);
        assert!(before.contains("Horta") && !before.contains("Referência"));
        crate::owl::with_transaction(&mut conn, |db| clear(db, nova)).unwrap();
        assert_eq!(ask(&conn), before);
        assert!(
            chat::recent_in_window(&conn, nova, boundary(&conn, nova).unwrap(), 5, 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn busy_conversation_excludes_reset_in_both_directions() {
        let turn = reserve(C, false).unwrap();
        assert!(reserve(C, true).is_err());
        assert!(reserve(OTHER, true).is_ok());
        drop(turn);
        let clearing = reserve(C, true).unwrap();
        assert!(reserve(C, false).is_err());
        drop(clearing);
        assert!(reserve(C, false).is_ok());
    }
}
