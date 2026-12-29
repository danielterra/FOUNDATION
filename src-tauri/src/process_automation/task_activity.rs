// @story foundation:UserStory_1798067532359
// @ac foundation:AcceptanceCriterion_1798544685644
// @ac foundation:AcceptanceCriterion_1798544685784
// @ac foundation:AcceptanceCriterion_1798544685813
//! Read-only projections for a delegation message and its execution conversation.
//! The executor owns live phases. Notifications only invalidate a projection;
//! subscribers request the current attempt instead of trusting delayed events.
use crate::owl::{get_iri_property, get_literal_property, DbExecutor};
use rusqlite::{Connection, OptionalExtension};
use std::{collections::HashMap, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager};
use crate::commands::chat::step_intent::{self, Purpose};

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Activity {
    task: String,
    parent: String,
    child: Option<String>,
    agent: String,
    phase: &'static str,
    caption: Option<String>,
    intent: Option<Purpose>,
    attempt: i64,
    started_ms: Option<i64>,
}

impl Activity {
    fn notify(&self, app: &AppHandle) {
        let _ = app.emit(
            "delegation-activity",
            serde_json::json!({"task": self.task,"child": self.child}),
        );
    }
    fn matches(&self, task: Option<&str>, conversation: &str) -> bool {
        match task {
            Some(id) => self.task == id && self.parent == conversation,
            None => self.child.as_deref() == Some(conversation),
        }
    }
}

// A claim is exclusive per task. A distinct child identifies each run, even
// after recovery. Never borrow the current result for an older conversation.
#[derive(Default)]
pub(crate) struct Live(Mutex<HashMap<String, Activity>>);

impl Live {
    fn current(&self, task: Option<&str>, conversation: &str) -> Option<Activity> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .find(|a| a.matches(task, conversation))
            .cloned()
    }
    pub(super) fn finish(&self, app: &AppHandle, task: &str) {
        let prior = self
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(task);
        if let Some(a) = prior {
            a.notify(app);
        }
    }
}

fn end_state(status: &str, started: bool, has_result: bool) -> &'static str {
    match status {
        "foundation:Completed" if has_result => "completed",
        "foundation:Rejected" => "failed",
        "foundation:Cancelado" | "foundation:Status_1772570972069" => "cancelled",
        "foundation:Blocked" => "blocked",
        "foundation:Pending" | "foundation:InProgress" if !started && !has_result => "accepted",
        _ => "checking",
    }
}

fn snapshot(
    conn: &Connection,
    task: Option<&str>,
    conversation: &str,
) -> Result<Option<Activity>, String> {
    let link = |id: &str, p: &str| get_iri_property(conn, id, p).map_err(|e| e.to_string());
    let literal = |id: &str, p: &str| get_literal_property(conn, id, p).map_err(|e| e.to_string());
    let id = match task {
        Some(id) => id.to_owned(),
        None => match link(conversation, "foundation:generatedByTask")? {
            Some(t) => t,
            None => return Ok(None),
        },
    };
    let Some(parent) = link(&id, "foundation:delegatedFromConversation")? else {
        return Ok(None);
    };
    if task.is_some() && parent != conversation {
        return Ok(None);
    }
    let latest = conn
        .query_row(
            "SELECT subject,tx FROM triples_current WHERE predicate='foundation:generatedByTask'
         AND object=?1 ORDER BY tx DESC,subject DESC LIMIT 1",
            [&id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let (child, attempt) = latest.map(|(s, t)| (Some(s), t)).unwrap_or_default();
    let previous = task.is_none() && child.as_deref() != Some(conversation);
    let child = if previous {
        Some(conversation.to_owned())
    } else {
        child
    };
    let handler = match child.as_ref() {
        Some(c) => link(c, "foundation:handledBy")?,
        None => None,
    };
    let agent = match handler.or(link(&id, "foundation:assignee")?) {
        Some(a) => literal(&a, "rdfs:label")?,
        None => None,
    }
    .filter(|s| !s.trim().is_empty())
    .unwrap_or_else(|| "Especialista".to_owned());
    let status = link(&id, "foundation:hasStatus")?.unwrap_or_default();
    // Read only existence for the report. Do not copy a private report into IPC.
    let reported:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM triples_current
       WHERE subject=?1 AND predicate='foundation:result' AND tx>=?2 AND length(trim(object_value))>0)",
        rusqlite::params![id,attempt],|row|row.get(0)).map_err(|e|e.to_string())?;
    let mut phase = if previous {
        "previous"
    } else {
        end_state(
            &status,
            child.is_some() || literal(&id, "foundation:startedAt")?.is_some(),
            reported,
        )
    };
    if phase == "accepted"
        && literal(&id, "foundation:scheduledAt")?
            .and_then(|v| chrono::DateTime::parse_from_rfc3339(&v).ok())
            .is_some_and(|time| time > chrono::Utc::now())
    {
        phase = "queued";
    }
    Ok(Some(Activity {
        task: id,
        parent,
        child,
        agent,
        phase,
        caption: None,
        intent: None,
        attempt,
        started_ms: None,
    }))
}

#[tauri::command]
pub(crate) async fn task__activity(
    app: AppHandle,
    task: Option<String>,
    conversation: String,
) -> Result<Option<Activity>, String> {
    let live = app.state::<Live>();
    if let Some(current) = live.current(task.as_deref(), &conversation) {
        return Ok(Some(current));
    }
    let fallback = app
        .state::<DbExecutor>()
        .read(move |conn| snapshot(conn, task.as_deref(), &conversation))
        .await?;
    Ok(fallback)
}

// @ac foundation:AcceptanceCriterion_1798544685724
pub(super) fn begin(
    app: &AppHandle,
    task: &str,
    parent: String,
    child: &str,
    agent: String,
    attempt: i64,
    purpose: Option<Purpose>,
) {
    let Some(live) = app.try_state::<Live>() else {
        return;
    };
    let activity = Activity {
        task: task.into(),
        parent: parent.clone(),
        child: (!child.is_empty()).then(|| child.to_owned()),
        agent,
        phase: "thinking",
        caption: None,
        intent: purpose,
        attempt,
        started_ms: Some(chrono::Utc::now().timestamp_millis()),
    };
    live.0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(task.into(), activity.clone());
    activity.notify(app);
    if child.is_empty() {
        return;
    }
    // Only the original start path may open the conversation. Reconnects,
    // progress updates and viewer mounts never call this command.
    let child = child.to_owned();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if crate::commands::widget::widget_blackboard__add_widget(
            app.clone(),
            "ai_conversation".into(),
            child,
            None,
            None,
            Some(parent),
            app.state::<DbExecutor>(),
        )
        .await
        .is_err()
        {
            crate::commands::log_backend(
                "warn",
                "[task_manager] Could not open delegation widget. Execution continues.",
            );
        }
    });
}

// @ac foundation:AcceptanceCriterion_1798544685757
fn safe_caption(name: &str, reason: Option<&str>) -> String {
    if let Some(caption) = reason.and_then(|text| step_intent::action(name, text)) {
        return caption;
    }
    match name {
        "search" => "Buscando informações",
        "describe_individual" => "Consultando registros",
        "describe_class" | "describe_property" => "Consultando a estrutura",
        "read_property_page" => "Lendo mais detalhes",
        "assert_individual" => "Criando registros",
        "add_property_values" | "replace_property_values" => "Atualizando registros",
        "delegate_task" => "Encaminhando ao especialista",
        _ => "Executando uma etapa",
    }
    .to_owned()
}
pub(super) fn advance(
    app: Option<&AppHandle>,
    child: &str,
    phase: &'static str,
    tool: Option<(&str, Option<&str>)>,
) {
    let Some(app) = app else { return };
    let Some(live) = app.try_state::<Live>() else {
        return;
    };
    let current = {
        let mut list = live.0.lock().unwrap_or_else(|p| p.into_inner());
        let Some(entry) = list
            .values_mut()
            .find(|e| e.child.as_deref() == Some(child))
        else {
            return;
        };
        let caption = tool.map(|(name, reason)| safe_caption(name, reason));
        if entry.phase == phase && entry.caption == caption {
            return;
        }
        entry.intent = match (entry.phase, phase) {
            ("tool", "thinking") => Some(Purpose::ReviewResults),
            ("stepError", "thinking") => Some(Purpose::ReviewError),
            _ => None,
        };
        entry.phase = phase;
        entry.caption = caption;
        entry.clone()
    };
    current.notify(app);
}

// The claim is held but the agent and its execution conversation are not ready yet.
// This phase is never inferred from an InProgress triple alone.
pub(super) fn preparing(app: &AppHandle, task: &str, parent: &str, agent: &str) {
    let Some(live) = app.try_state::<Live>() else {
        return;
    };
    let pending = Activity {
        task: task.to_owned(),
        parent: parent.to_owned(),
        agent: agent.to_owned(),
        child: None,
        phase: "preparing",
        caption: None,
        intent: None,
        attempt: 0,
        started_ms: None,
    };
    live.0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(task.to_owned(), pending.clone());
    pending.notify(app);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};

    #[test]
    fn accepted_does_not_imply_waiting_or_success() {
        assert_eq!(end_state("foundation:Pending", false, false), "accepted");
        assert_eq!(end_state("foundation:InProgress", true, false), "checking");
        assert_eq!(end_state("foundation:Completed", true, false), "checking");
        assert_eq!(end_state("foundation:Completed", true, true), "completed");
        assert_eq!(end_state("foundation:Rejected", true, true), "failed");
        assert_eq!(end_state("foundation:Cancelado", true, false), "cancelled");
        assert_eq!(end_state("foundation:Status_1772570972069", true, false), "cancelled");
    }

    #[test]
    fn projection_is_scoped_to_origin_and_latest_attempt() {
        let mut conn = setup_test_db();
        let link = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        store::assert_triples(
            &mut conn,
            &[
                link(
                    "test:task",
                    "foundation:delegatedFromConversation",
                    "test:chat",
                ),
                link("test:task", "foundation:assignee", "test:analyst"),
                link("test:task", "foundation:hasStatus", "foundation:InProgress"),
                link("test:one", "foundation:generatedByTask", "test:task"),
            ],
            "test",
        )
        .unwrap();
        assert!(snapshot(&conn, Some("test:task"), "test:other")
            .unwrap()
            .is_none());
        let first = snapshot(&conn, None, "test:one").unwrap().unwrap();
        assert_eq!(first.parent, "test:chat");
        assert_eq!(first.phase, "checking");
        store::assert_triples(
            &mut conn,
            &[link("test:two", "foundation:generatedByTask", "test:task")],
            "test",
        )
        .unwrap();
        let from_chat = snapshot(&conn, Some("test:task"), "test:chat")
            .unwrap()
            .unwrap();
        assert_eq!(from_chat.child.as_deref(), Some("test:two"));
        assert_eq!(
            snapshot(&conn, None, "test:one").unwrap().unwrap().phase,
            "previous"
        );
        assert!(snapshot(&conn, None, "test:unrelated").unwrap().is_none());
    }
}

#[cfg(test)]
mod lifecycle {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
    #[test]
    fn projected_completion_requires_a_report_from_this_attempt() {
        let mut conn = setup_test_db();
        let link = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let value = |p: &str, s: &str| {
            Triple::new(
                "t",
                p,
                Object::Literal {
                    value: s.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        store::assert_triples(
            &mut conn,
            &[
                link("t", "foundation:delegatedFromConversation", "c"),
                link("t", "foundation:hasStatus", "foundation:Completed"),
                value("foundation:result", "prior report"),
            ],
            "test",
        )
        .unwrap();
        store::assert_triples(
            &mut conn,
            &[link("execution", "foundation:generatedByTask", "t")],
            "test",
        )
        .unwrap();
        assert_eq!(
            snapshot(&conn, Some("t"), "c").unwrap().unwrap().phase,
            "checking"
        );
        store::assert_triples(
            &mut conn,
            &[value("foundation:result", "new report")],
            "test",
        )
        .unwrap();
        let a = snapshot(&conn, None, "execution").unwrap().unwrap();
        assert_eq!(a.phase, "completed");
        assert!(!serde_json::to_string(&a).unwrap().contains("report"));
    }
    #[test]
    fn confirmed_schedule_and_separate_live_attempts() {
        let mut conn = setup_test_db();
        store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "t",
                    "foundation:delegatedFromConversation",
                    Object::Iri("c".into()),
                ),
                Triple::new(
                    "t",
                    "foundation:hasStatus",
                    Object::Iri("foundation:InProgress".into()),
                ),
                Triple::new(
                    "t",
                    "foundation:scheduledAt",
                    Object::DateTime("2199-01-01T00:00:00Z".into()),
                ),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(
            snapshot(&conn, Some("t"), "c").unwrap().unwrap().phase,
            "queued"
        );
        let live = Live::default();
        for (i, phase) in [(1, "thinking"), (2, "report")] {
            let task = format!("task{i}");
            let a = Activity {
                task: task.clone(),
                parent: "chat".into(),
                child: Some(format!("child{i}")),
                agent: "agent".into(),
                phase,
                caption: None,
                intent: None,
                attempt: i,
                started_ms: Some(200),
            };
            live.0.lock().unwrap().insert(task, a);
        }
        assert_eq!(live.current(None, "child1").unwrap().phase, "thinking");
        assert_eq!(live.current(Some("task2"), "chat").unwrap().phase, "report");
        assert!(live.current(Some("task2"), "child1").is_none());
        assert!(live.current(None, "chat").is_none());
    }
}

#[test]
fn specialist_labels_never_fall_back_to_payloads() {
    assert_eq!(
        safe_caption("search", Some("Ler objetivos do projeto V22")),
        "Lendo os objetivos do projeto V22"
    );
    assert_eq!(
        safe_caption("search", Some("private@example.invalid")),
        "Buscando informações"
    );
    assert_eq!(
        safe_caption("describe_class", None),
        "Consultando a estrutura"
    );
    assert_eq!(safe_caption("internal_v1", None), "Executando uma etapa");
}
