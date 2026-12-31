// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798601004089
// @ac foundation:AcceptanceCriterion_1798601004105
// @ac foundation:AcceptanceCriterion_1798601004112
use super::*;
use crate::ai::{
    functions,
    providers::{ContentBlock, MessageContent},
    GenerateOnce, ToolCall, UsageInfo,
};
use crate::eavto::{Object, Triple};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

const C: &str = "test:conversation";
const O: &str = "test:ontologist";
const FIRST: &str = "test:widget-designer";
const ACTIVE: &str = "foundation:Status_1773183515321";
const DONE: &str = "foundation:Completed";
const FAIL: &str = "foundation:Rejected";

fn link(id: &str, p: &str, v: &str) -> Triple {
    Triple::new(id, p, Object::Iri(v.into()))
}
fn lit(id: &str, p: &str, v: &str) -> Triple {
    Triple::new(
        id,
        p,
        Object::Literal {
            value: v.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        },
    )
}
fn add(db: &mut Connection, facts: &[Triple]) {
    owl::assert_raw_triples_with_tx(db, facts, "synthetic").unwrap();
}
fn project(status: &str, effects: Option<evidence::Effects>) -> (Connection, Job) {
    let (mut db, id, run) = tests::setup(false);
    add(
        &mut db,
        &[
            link("test:nova", "foundation:hasStatus", ACTIVE),
            link(O, "rdf:type", "foundation:SoftwareAgent"),
            link(O, "foundation:hasStatus", ACTIVE),
            lit("test:user", "foundation:sentAt", "2026-01-01T03:00:00Z"),
            link("test:routes", "rdf:type", "foundation:SoftwareSetting"),
            link("test:routes", "foundation:hasStatus", DONE),
            lit(
                "test:routes",
                "foundation:settingKey",
                "specialistDelegationRoutes:test:nova",
            ),
            lit(
                "test:routes",
                "foundation:settingValue",
                r#"[{"agent_iri":"test:ontologist","capability":"Modelagem","request_starts":[],"required_terms":[]}]"#,
            ),
        ],
    );
    if status != DONE {
        owl::replace_all_property_iris(&mut db, &id, "foundation:hasStatus", &[status], "test")
            .unwrap();
    }
    enqueue_observed(&mut db, C, &id, run, status, effects, None).unwrap();
    let job = next(&db, C).unwrap().unwrap();
    (db, job)
}

fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        input: args,
    }
}
fn reply(content: &str, calls: Vec<ToolCall>, stop: &str) -> GenerateResponse {
    GenerateResponse {
        content: content.into(),
        tool_calls: calls,
        thinking_blocks: vec![],
        stop_reason: Some(stop.into()),
        usage: Some(UsageInfo {
            input_tokens: 120,
            output_tokens: 10,
            cache_read_input_tokens: 70,
            cache_creation_input_tokens: 0,
        }),
        model_used: None,
    }
}

struct Model {
    replies: Mutex<VecDeque<GenerateResponse>>,
    history: Mutex<Vec<GenerateRequest>>,
}
impl Model {
    fn new(replies: Vec<GenerateResponse>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            history: Mutex::new(vec![]),
        }
    }
}
impl GenerateOnce for Model {
    async fn generate_once(&self, req: GenerateRequest) -> Result<GenerateResponse, String> {
        self.history.lock().unwrap().push(req);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or("No more simulated responses.".into())
    }
}
fn input(agent: &str) -> Value {
    json!({"agent_iri":agent,"objective_iri":null,"instruction":"Conferir a referência ausente da horta.",
        "expected_result":"Referência verificada","authorization_quote":"Relate a produção da horta.","reason":"Conferir referência"})
}
fn tool(id: &str, agent: &str) -> GenerateResponse {
    reply(
        "",
        vec![call(id, "delegate_task", input(agent))],
        "tool_use",
    )
}
async fn run(ex: &DbExecutor, job: &Job, model: &Model) -> Result<String, String> {
    decision::coordinate(
        job,
        ex,
        None,
        model,
        job.request().ok_or("Not eligible.")?,
        |_| Ok(()),
        "test",
        &mut None,
    )
    .await
    .map_err(str::to_owned)
}
async fn load(ex: &DbExecutor) -> focus::FocusState {
    ex.read(|conn| focus::load(conn, C)).await.unwrap()
}
async fn reopen(ex: &DbExecutor) -> Job {
    ex.read(|db| next(db, C)).await.unwrap().unwrap()
}
async fn complete(ex: &DbExecutor, id: &str, report: &str, effects: evidence::Effects) {
    let task = id.to_string();
    let text = report.to_owned();
    ex.write(move |db| {
        let run = owl::current_snapshot_tx(db)?;
        add(db, &[lit(&task, "foundation:result", &text)]);
        owl::replace_all_property_iris(db, &task, "foundation:hasStatus", &[DONE], "test").unwrap();
        enqueue_observed(db, C, &task, run, DONE, Some(effects), None)?;
        Ok(String::new())
    })
    .await
    .unwrap();
}
async fn store(ex: &DbExecutor, job: &Job, text: &str) -> Option<String> {
    chat_storage::publish_task_return(ex, job.clone(), text, None, None, None)
        .await
        .unwrap()
}

#[tokio::test]
async fn rejection_corrects_then_verifies_before_one_resumption_no_replay_on_reopen() {
    let (db, job) = project(FAIL, Some(Default::default()));
    assert!(job.context.next_stage.is_some(), "{:?}", job.context);
    let original = focus::load(&db, C).unwrap();
    let (dir, ex) = executor(db);
    assert!(run(&ex, &job, &Model::new(vec![tool("replay", FIRST)]))
        .await
        .is_err());
    let correction_model = Model::new(vec![tool("correct", O)]);
    let first = run(&ex, &job, &correction_model).await.unwrap();
    {
        let requests = correction_model.history.lock().unwrap();
        let policy = requests[0].system.as_deref().unwrap();
        assert!(policy.contains("confronte o impedimento"));
        assert!(policy.contains("nem repita a abordagem"));
    }
    let state = load(&ex).await;
    assert_eq!(state.return_stages.len(), 1);
    assert_eq!(state.dispatch_attempts, original.dispatch_attempts);
    let correction = state.return_stages.keys().next().unwrap().clone();
    let corrective_task = correction.clone();
    ex.write(move |db| {
        add(db, &[link(O, "foundation:delegates", FIRST)]);
        let bypass = functions::delegation::TaskDelegation::load(db, &corrective_task, O)?;
        assert!(bypass.is_none());
        Ok(String::new())
    })
    .await
    .unwrap();
    assert!(first.contains(&correction));
    assert_eq!(
        state.delegation_origins[&job.task],
        state.delegation_origins[&correction]
    );
    assert_eq!(state.task_origins[&correction], Vec::<String>::new());
    // Stop after the scheduling transaction, before the assistant receipt.
    drop(ex);
    let path = dir.path().join("flow.db");
    let ex = DbExecutor::new(Connection::open(&path).unwrap(), path);
    let recovered = reopen(&ex).await;
    assert!(recovered.request().is_none());
    assert_eq!(
        recovered.context.previous.as_deref(),
        Some(correction.as_str())
    );
    let mut duplicate = input(O);
    duplicate["instruction"] = json!("Variação textual da primeira etapa.");
    assert!(run(
        &ex,
        &job,
        &Model::new(vec![reply(
            "",
            vec![call("new", "delegate_task", duplicate)],
            "tool_calls"
        )])
    )
    .await
    .is_err());
    assert!(store(&ex, &recovered, &first).await.is_some());
    assert!(store(&ex, &job, &first).await.is_none());
    complete(
        &ex,
        &correction,
        "Conferi a referência test:objective.",
        Default::default(),
    )
    .await;
    let middle = reopen(&ex).await;
    assert!(middle.context.resume);
    assert!(
        run(&ex, &middle, &Model::new(vec![tool("premature", FIRST)]))
            .await
            .is_err()
    );
    let unrelated = reply(
        "",
        vec![call(
            "other",
            "describe_individual",
            json!({"iris":["test:widget-designer"],"reason":"Conferir especialista"}),
        )],
        "tool_use",
    );
    assert!(run(
        &ex,
        &middle,
        &Model::new(vec![unrelated, tool("unrelated", FIRST)])
    )
    .await
    .is_err());
    let inspect = reply(
        "",
        vec![call(
            "read",
            "describe_individual",
            json!({"iris":["test:objective"],"reason":"Conferir referência"}),
        )],
        "tool_calls",
    );
    let model = Model::new(vec![inspect, tool("resume", FIRST)]);
    let resumed = run(&ex, &middle, &model).await.unwrap();
    let state = load(&ex).await;
    let child = state
        .return_stages
        .keys()
        .find(|id| **id != correction)
        .unwrap()
        .clone();
    assert!(resumed.contains(&child));
    assert!(store(&ex, &middle, &resumed).await.is_some());
    complete(
        &ex,
        &child,
        "Sete, sem a última semana.",
        Default::default(),
    )
    .await;
    let final_job = reopen(&ex).await;
    assert!(final_job.context.next_stage.is_none());
    assert!(run(&ex, &final_job, &Model::new(vec![tool("third", O)]))
        .await
        .is_err());
    let answer = run(
        &ex,
        &final_job,
        &Model::new(vec![reply(
            "Sete, ainda falta a última semana.",
            vec![],
            "end_turn",
        )]),
    )
    .await
    .unwrap();
    assert!(store(&ex, &final_job, &answer).await.is_some());
    assert!(store(&ex, &final_job, &answer).await.is_none());
    let final_state = load(&ex).await;
    assert_eq!(final_state.task_receipts.len(), 3);
    assert_eq!(
        final_state.receipt_effects.keys().collect::<Vec<_>>(),
        final_state.task_receipts.keys().collect::<Vec<_>>()
    );
    assert_eq!(final_state.delegation_origins.len(), 3);
    assert_eq!(final_state.return_stages.len(), 2);
    assert!(final_state.pending_returns.is_empty());
}

#[tokio::test]
async fn both_provider_budgets_deliver_the_utf8_excerpt_and_keep_the_tool_pair() {
    use crate::ai::{
        context_budget::{self, profile::Limits, Budget},
        providers::{ClaudeProvider, OpenRouterProvider},
        AiProvider,
    };
    for (provider, stop) in [
        (
            AiProvider::Claude(ClaudeProvider::with_model(
                String::new(),
                "synthetic-claude".into(),
                1,
            )),
            "tool_use",
        ),
        (
            AiProvider::OpenRouter(OpenRouterProvider::with_model(
                String::new(),
                "https://example.invalid".into(),
                "synthetic-chat".into(),
                vec![],
                1,
            )),
            "tool_calls",
        ),
    ] {
        let (mut db, previous) = project(DONE, None);
        let id = &previous.task;
        let run = owl::current_snapshot_tx(&db).unwrap();
        let large = format!(
            "{}Cobertura ainda sem abril.{}",
            "🟢 janeiro. ".repeat(1400),
            "produção ".repeat(1600)
        );
        add(&mut db, &[lit(id, "foundation:result", &large)]);
        enqueue_observed(&mut db, C, id, run, DONE, Some(Default::default()), None).unwrap();
        let job = next(&db, C).unwrap().unwrap();
        assert_eq!(job.report.len(), large.len());
        let mut req = job.request().unwrap();
        req.max_tokens = Some(512);
        let MessageContent::Text(user) = &req.messages[0].content else {
            panic!()
        };
        assert!(!user.contains("sem abril") && user.contains("trecho omitido"));
        let data: Value = serde_json::from_str(user).unwrap();
        let mut read = data["leitura_integral"].clone();
        read["paging"]["find"] = json!("sem abril");
        read["reason"] = json!("Conferir cobertura");
        let model = Model::new(vec![
            reply("", vec![call("scan", "read_property_page", read)], stop),
            reply("Ainda falta abril.", vec![], "stop"),
        ]);
        let (_dir, ex) = executor(db);
        let budget = Budget {
            limits: Limits {
                input: Some(24000),
                shared: Some(24512),
                output: Some(512),
            },
            preference: None,
        };
        let mut metrics = None;
        let result = decision::coordinate(
            &job,
            &ex,
            None,
            &model,
            req,
            |wire| context_budget::admit(&provider, wire, budget, false).map(|_| ()),
            "fixture",
            &mut metrics,
        )
        .await
        .unwrap();
        assert!(result.contains("falta abril") && result.contains(id));
        let u = metrics.unwrap().1.unwrap();
        assert_eq!(
            (u.input_tokens, u.output_tokens, u.cache_read_input_tokens),
            (240, 20, 140)
        );
        let history = model.history.lock().unwrap();
        assert_eq!(history.len(), 2);
        let msgs = &history[1].messages;
        assert_eq!(msgs.len(), 3);
        let MessageContent::ContentBlocks(tools) = &msgs[1].content else {
            panic!()
        };
        let MessageContent::ContentBlocks(results) = &msgs[2].content else {
            panic!()
        };
        assert!(matches!(&tools[0],ContentBlock::ToolUse{id,..} if id=="scan"));
        let ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } = &results[0]
        else {
            panic!()
        };
        assert_eq!(tool_use_id, "scan");
        assert_eq!(is_error, &Some(false), "{content}");
        assert!(content.to_string().contains("sem abril") && content.to_string().len() < 3000);
    }
}

// @ac foundation:AcceptanceCriterion_1798643381157
#[test]
fn report_review_never_holds_a_lone_status_or_another_tasks_report() {
    let o = evidence::Observer::new("test:t");
    let tool = "replace_property_values";
    let report = json!({"iri":"test:t","property_iri":"foundation:result","values":["Evidence"]});
    let status = json!({"iri":"test:t","property_iri":"foundation:hasStatus","values":[FAIL]});
    let other = json!({"iri":"test:other","property_iri":"foundation:result","values":["Other"]});
    let rejection = json!({"operations":[report,status]});
    assert!(o.needs_review(tool, &rejection));
    assert!(!o.defer_result(tool, &rejection));
    assert!(o.defer_result(tool, &json!({"operations":[report, other]})));
    for ops in [json!([status]), json!([other])] {
        let args = json!({"operations": ops});
        assert!(!o.needs_review(tool, &args));
        assert!(!o.defer_result(tool, &args));
    }
    let normal = json!({"operations":[report]});
    assert!(!o.needs_review(tool, &normal));
    assert!(o.defer_result(tool, &normal));
}

#[test]
fn typed_observation_distinguishes_the_task_report_from_other_writes_and_unknown_outcomes() {
    let (mut db, job) = project(FAIL, None);
    let t = &job.task;
    let exec = "test:exec";
    add(&mut db, &[link(exec, "foundation:generatedByTask", t)]);
    let o = evidence::Observer::new(t);
    let mut r = functions::ToolResult {
        success: true,
        result: Some(json!({"results":[{"iri":"test:objective"}]})),
        concept: None,
        error: None,
    };
    let mut args = json!({"operations":[{"iri":t,"property_iri":"foundation:result","values":["No effects."]},{"iri":t,"property_iri":"foundation:hasStatus","values":[FAIL]}]});
    for _ in 0..14 {
        o.start("search", &Value::Null);
        o.finish("search", &Value::Null, &r);
    }
    o.start("replace_property_values", &args);
    o.finish("replace_property_values", &args, &r);
    let e = o.finish_run(&db, exec);
    assert_eq!(e.reads, 14);
    assert!(e.no_effect());
    args["operations"][1]["iri"] = json!("test:objective");
    o.start("replace_property_values", &args);
    assert!(o.finish_run(&db, exec).uncertain());
    o.finish("replace_property_values", &args, &r);
    let e = o.finish_run(&db, exec);
    assert_eq!(e.writes, 1);
    assert!(!e.no_effect() && !e.uncertain());
    assert!(e.targets.contains("test:objective"));
    r.success = false;
    o.start("run_automation", &args);
    o.finish("run_automation", &args, &r);
    assert!(o.finish_run(&db, exec).uncertain());
    add(
        &mut db,
        &[link("test:other-exec", "foundation:generatedByTask", t)],
    );
    assert!(evidence::Observer::new(t).finish_run(&db, exec).uncertain());
}

// @ac foundation:AcceptanceCriterion_1798643381166
#[tokio::test]
async fn rejected_with_uncertain_effects_reports_a_specific_next_step_without_another_assignment() {
    let mut effects = evidence::Effects::default();
    effects.uncertain = true;
    let (db, job) = project(FAIL, Some(effects));
    let (_dir, ex) = executor(db);
    let model = Model::new(vec![reply(
        "A alteração não foi confirmada. Confira a referência da horta antes de tentar novamente.",
        vec![],
        "stop",
    )]);
    let answer = run(&ex, &job, &model).await.unwrap();
    assert!(answer.contains("não concluiu") && answer.contains("Confira a referência"));
    assert!(load(&ex).await.return_stages.is_empty());
    assert!(store(&ex, &job, &answer).await.is_some());
    assert!(store(&ex, &job, &answer).await.is_none());
}

#[tokio::test]
async fn incomplete_unauthorized_or_unverified_effects_never_allow_dispatch() {
    let mut unknown = evidence::Effects::default();
    unknown.uncertain = true;
    for effects in [None, Some(unknown)] {
        let (db, job) = project(FAIL, effects);
        let (_dir, ex) = executor(db);
        let req = job.request().unwrap();
        assert!(!req.tools.unwrap().iter().any(|t| t.name == "delegate_task"));
        assert!(run(&ex, &job, &Model::new(vec![tool("malicious", O)]))
            .await
            .is_err());
        assert_eq!(load(&ex).await.delegation_origins.len(), 1);
    }
    let (db, job) = project(DONE, Some(Default::default()));
    let (_dir, ex) = executor(db);
    for mut forged in [
        call("write", "assert_individual", json!({})),
        call("quote", "delegate_task", input(O)),
    ] {
        forged.input["authorization_quote"] = json!("Sete itens.");
        assert!(run(
            &ex,
            &job,
            &Model::new(vec![reply("", vec![forged], "tool_calls")])
        )
        .await
        .is_err());
    }
    let fragment = reply("", vec![call("cut", "delegate_task", input(O))], "length");
    assert!(run(&ex, &job, &Model::new(vec![fragment])).await.is_err());
    let model = Model::new(vec![tool("out-of-budget", O)]);
    assert!(decision::coordinate(
        &job,
        &ex,
        None,
        &model,
        job.request().unwrap(),
        |_| Err("no budget".into()),
        "test",
        &mut None
    )
    .await
    .is_err());
    assert!(model.history.lock().unwrap().is_empty());
    assert_eq!(load(&ex).await.delegation_origins.len(), 1);
}

#[test]
fn later_human_request_edit_revocation_and_cancel_invalidate_in_flight_authorization() {
    for action in ["topic", "edit", "role", "scope", "cancel"] {
        let (mut db, job) = project(FAIL, Some(Default::default()));
        assert!(job.context.next_stage.is_some());
        match action {
            "topic" => add(
                &mut db,
                &[
                    link("test:later", "foundation:partOfConversation", C),
                    lit("test:later", "foundation:sentAt", "2026-03-01T04:00:00Z"),
                    lit("test:later", "foundation:role", "user"),
                    link(
                        "test:later",
                        "foundation:hasContentBlock",
                        "test:later-block",
                    ),
                    link("test:later-block", "rdf:type", "anthropic:TextBlock"),
                    lit("test:later-block", "anthropic:text", "Outro assunto"),
                ],
            ),
            "edit" => add(&mut db, &[lit("test:source", "anthropic:text", "Desisti.")]),
            "role" => add(&mut db, &[lit("test:user", "foundation:role", "assistant")]),
            "scope" => add(
                &mut db,
                &[lit("test:nova", "foundation:restrictTools", "true")],
            ),
            _ => {
                owl::replace_all_property_iris(
                    &mut db,
                    &job.task,
                    "foundation:hasStatus",
                    &["foundation:Status_1772570972069"],
                    "test",
                )
                .unwrap();
            }
        }
        assert!(
            job.authorize_stage(&db, O, None, &BTreeMap::new()).is_err(),
            "{action}"
        );
        if action == "topic" {
            let later = next(&db, C).unwrap().unwrap();
            assert!(!later.context.current_topic);
            let r = later.request().unwrap();
            let MessageContent::Text(text) = &r.messages[0].content else {
                panic!()
            };
            assert!(!text.contains("Outro assunto"));
            assert!(later.context.next_stage.is_none());
        }
        assert!(focus::load(&db, C).unwrap().return_stages.is_empty());
    }
}

fn executor(db: Connection) -> (tempfile::TempDir, DbExecutor) {
    // new_in_memory intentionally gives every read an unrelated empty DB.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flow.db");
    db.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
        .unwrap();
    drop(db);
    let ex = DbExecutor::new(Connection::open(&path).unwrap(), path);
    (dir, ex)
}

#[tokio::test]
async fn stopping_in_flight_is_durable_and_preserves_only_the_linked_receipt() {
    let (db, mut job) = project(FAIL, Some(Default::default()));
    let (dir, ex) = executor(db);
    let before = job.clone();
    job.stop(&ex).await.unwrap();
    drop(ex);
    let path = dir.path().join("flow.db");
    let ex = DbExecutor::new(Connection::open(&path).unwrap(), path);
    let stopped = reopen(&ex).await;
    assert!(stopped.pending.stopped && stopped.request().is_none());
    assert!(run(&ex, &before, &Model::new(vec![tool("stale", O)]))
        .await
        .is_err());
    assert!(store(&ex, &before, "stale").await.is_none());
    assert!(store(&ex, &stopped, &stopped.fallback(true))
        .await
        .is_some());
    let s = load(&ex).await;
    assert!(s.pending_returns.is_empty() && s.return_stages.is_empty());
    assert_eq!(s.task_receipts.len(), 1);
}

#[test]
fn known_partial_writes_require_recent_checks_and_prevent_rerunning_original() {
    let mut e = evidence::Effects::default();
    e.writes = 1;
    e.targets.insert("test:objective".into());
    let (mut db, job) = project(DONE, Some(e));
    let mut checks = BTreeMap::new();
    assert!(job.authorize_stage(&db, O, None, &checks).is_err());
    checks.insert(
        "test:objective".into(),
        owl::current_snapshot_tx(&db).unwrap(),
    );
    assert!(job.authorize_stage(&db, FIRST, None, &checks).is_err());
    assert!(job.authorize_stage(&db, O, None, &checks).is_ok());
    add(
        &mut db,
        &[lit("test:objective", "rdfs:label", "Título alterado")],
    );
    assert!(job.authorize_stage(&db, O, None, &checks).is_err());
}

#[tokio::test]
async fn concurrent_completion_events_cannot_duplicate_a_single_stage_or_touch_other_work() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let left = Model::new(vec![tool("a", O)]);
    let right = Model::new(vec![tool("b", O)]);
    let (a, b) = tokio::join!(run(&ex, &job, &left), run(&ex, &job, &right));
    assert_ne!(a.is_ok(), b.is_ok());
    let state = load(&ex).await;
    assert_eq!(state.return_stages.len(), 1);
    assert_eq!(state.delegation_origins.len(), 2);
    assert_eq!(state.last_focus, vec!["test:b"]);
}

#[tokio::test]
async fn automator_rejection_then_ontologist_write_requires_real_class_read_before_resuming() {
    // This is a second independent human turn on the same synthetic board.
    let (mut db, _, _) = tests::setup(false);
    let human = "test:automation-user";
    let owner = "test:automator";
    let authority = "Crie a automação da horta e a classe de controle necessária.";
    let class = "foundation:SyntheticGardenControl";
    add(
        &mut db,
        &[
            link("test:nova", "foundation:hasStatus", ACTIVE),
            link(
                "foundation:AutomationExecutionControl",
                "rdf:type",
                "owl:Class",
            ),
            link(owner, "rdf:type", "foundation:SoftwareAgent"),
            link(owner, "foundation:hasStatus", ACTIVE),
            link(O, "rdf:type", "foundation:SoftwareAgent"),
            link(O, "foundation:hasStatus", ACTIVE),
            link("test:routes", "rdf:type", "foundation:SoftwareSetting"),
            link("test:routes", "foundation:hasStatus", DONE),
            lit(
                "test:routes",
                "foundation:settingKey",
                "specialistDelegationRoutes:test:nova",
            ),
            lit(
                "test:routes",
                "foundation:settingValue",
                r#"[{"agent_iri":"test:ontologist","capability":"Modelagem","request_starts":[],"required_terms":[]}]"#,
            ),
            link(human, "foundation:partOfConversation", C),
            lit(human, "foundation:sentAt", "2026-04-02T12:00:00Z"),
            lit(human, "foundation:role", "user"),
            link(human, "foundation:hasContentBlock", "test:automation-text"),
            link("test:automation-text", "rdf:type", "anthropic:TextBlock"),
            lit("test:automation-text", "anthropic:text", authority),
        ],
    );
    let r = functions::delegation::create(
        &mut db,
        C,
        "test:assistant",
        human,
        &json!({"agent_iri":owner,"instruction":authority,"expected_result":"Automação da horta","objective_iri":"test:objective"}),
        None,
    );
    assert!(r.success, "{:?}", r.error);
    let id = r.result.unwrap()["results"][0]["iri"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_id = owl::current_snapshot_tx(&db).unwrap();
    add(
        &mut db,
        &[lit(
            &id,
            "foundation:result",
            "Não criei a automação. Falta a classe de controle.",
        )],
    );
    owl::replace_all_property_iris(&mut db, &id, "foundation:hasStatus", &[FAIL], "test").unwrap();
    enqueue_observed(&mut db, C, &id, run_id, FAIL, Some(Default::default()), None).unwrap();
    let job = next(&db, C).unwrap().unwrap();
    let (_dir, ex) = executor(db);
    let stage = |recipient: &str, instruction: &str| {
        reply(
            "",
            vec![call(
                "stage",
                "delegate_task",
                json!({
                    "agent_iri":recipient,"instruction":instruction,"expected_result":"Etapa conferida",
                    "authorization_quote":authority,"reason":"Encaminhar etapa"
                }),
            )],
            "tool_use",
        )
    };
    let text = run(
        &ex,
        &job,
        &Model::new(vec![stage(
            O,
            "Definir somente a classe de controle e informar IRI.",
        )]),
    )
    .await
    .unwrap();
    let corrected = load(&ex).await.return_stages.keys().next().unwrap().clone();
    store(&ex, &job, &text).await.unwrap();
    let execution = corrected.clone();
    ex.write(move|db|{
        let run_id=owl::current_snapshot_tx(db)?;
        add(db,&[link("test:correction","foundation:generatedByTask",&execution)]);
        let observer=evidence::Observer::new(&execution);
        let call=functions::ToolCall{name:"define_class".into(),arguments:json!({"operations":[{"iri":class,"label":"Garden control","icon":"bolt","super_classes":["foundation:AutomationExecutionControl"]}]})};
        observer.start(&call.name,&call.arguments);
        let response=functions::execute_tool(db,&call,None,None);
        assert!(response.success,"{:?}",response.error);
        observer.finish(&call.name,&call.arguments,&response);
        let effects=observer.finish_run(db,"test:correction");
        assert_eq!(effects.writes,1);
        assert!(effects.targets.contains(class) && !effects.uncertain());
        add(db,&[lit(&execution,"foundation:result","Classe de controle criada.")]);
        owl::replace_all_property_iris(db,&execution,"foundation:hasStatus",&[DONE],"test").unwrap();
        enqueue_observed(db,C,&execution,run_id,DONE,Some(effects), None)?;
        Ok(String::new())
    }).await.unwrap();
    let job = reopen(&ex).await;
    assert!(job.context.resume);
    let verify = reply(
        "",
        vec![call(
            "class",
            "describe_class",
            json!({"iris":[class],"reason":"Conferir classe"}),
        )],
        "tool_calls",
    );
    let model = Model::new(vec![
        verify,
        stage(owner, "Não substituir o pedido original."),
    ]);
    let text = run(&ex, &job, &model).await.unwrap();
    store(&ex, &job, &text).await.unwrap();
    let state = load(&ex).await;
    assert_eq!(state.return_stages.len(), 2);
    for id in state.return_stages.keys() {
        assert_eq!(state.delegation_origins[id].user_message, human);
        assert_eq!(state.task_origins[id], ["test:objective"]);
    }
    let resumed = state
        .return_stages
        .keys()
        .find(|id| **id != corrected)
        .unwrap()
        .clone();
    assert_eq!(state.delegation_specialists[&resumed], owner);
    assert_eq!(state.receipt_effects.len(), 2);
    let observed = state
        .receipt_effects
        .values()
        .find(|e| e.writes == 1)
        .unwrap();
    assert!(observed.targets.contains(class));
    assert!(!serde_json::to_string(observed).unwrap().contains(authority));
    ex.read(move |db| {
        let work = owl::get_literal_property(db, &resumed, "rdfs:comment")
            .unwrap()
            .unwrap();
        assert!(work.contains(authority) && !work.contains("Não substituir"));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn combined_reads_and_stage_wait_for_a_decision_and_never_run_a_report_command() {
    let (db, job) = project(DONE, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let model = Model::new(vec![
        reply(
            "",
            vec![
                call(
                    "r",
                    "describe_individual",
                    json!({"iris":["test:objective"],"reason":"Conferir referência"}),
                ),
                call("d", "delegate_task", input(O)),
            ],
            "tool_calls",
        ),
        reply(
            "Faltou o período anterior. Quer incluir também esse período?",
            vec![],
            "stop",
        ),
    ]);
    let answer = run(&ex, &job, &model).await.unwrap();
    assert!(answer.contains("Faltou") && answer.contains(&job.task));
    assert!(load(&ex).await.return_stages.is_empty());
    let history = model.history.lock().unwrap();
    let MessageContent::ContentBlocks(blocks) = &history[1].messages[2].content else {
        panic!()
    };
    assert_eq!(blocks.len(), 2);
    assert!(
        matches!(&blocks[1],ContentBlock::ToolResult{tool_use_id,is_error:Some(true),..} if tool_use_id=="d")
    );
}

// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381166
#[tokio::test]
async fn only_exact_typed_property_reads_verify_a_stage_after_partial_writes() {
    let mut effects = evidence::Effects::default();
    effects.writes = 1;
    effects.targets.insert("test:yield".into());
    let (mut db, job) = project(FAIL, Some(effects));
    add(
        &mut db,
        &[
            link("test:yield", "rdf:type", "owl:DatatypeProperty"),
            link("test:yield", "rdfs:range", "xsd:integer"),
            lit("test:yield", "rdfs:label", "Garden yield"),
        ],
    );
    let (_dir, ex) = executor(db);
    let inspect = |ops: Value| {
        reply(
            "",
            vec![call(
                "verify",
                "describe_property",
                json!({"operations":ops,"reason":"Conferir propriedade"}),
            )],
            "tool_use",
        )
    };
    for ops in [
        json!([{"query":"Garden yield"}]),
        json!([{"iri":"test:yield"},{"iri":"test:missing"}]),
    ] {
        let model = Model::new(vec![inspect(ops), tool("no", O)]);
        assert!(run(&ex, &job, &model).await.is_err());
        assert!(load(&ex).await.return_stages.is_empty());
    }
    let exact = inspect(json!([{"iri":"test:yield","query":null,"offset":null,"limit":null}]));
    let model = Model::new(vec![exact, tool("continue", O)]);
    let result = run(&ex, &job, &model).await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(load(&ex).await.return_stages.len(), 1);
}

#[tokio::test]
async fn failed_verification_cannot_authorize_a_stage_without_known_writes() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let model = Model::new(vec![
        reply(
            "",
            vec![call(
                "bad",
                "describe_property",
                json!({"operations":[{"iri":"test:missing"}],"reason":"Conferir propriedade"}),
            )],
            "tool_use",
        ),
        reply(
            "",
            vec![call(
                "unrelated",
                "describe_individual",
                json!({"iris":["test:objective"],"reason":"Conferir objetivo"}),
            )],
            "tool_use",
        ),
        tool("no", O),
    ]);
    assert!(run(&ex, &job, &model).await.is_err());
    assert!(load(&ex).await.return_stages.is_empty());
}

#[tokio::test]
async fn invalid_final_gets_one_tool_free_rewrite_with_evidence_and_billed_usage() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let mut invalid = reply(
        "Faltou conferir foundation:Hidden_101.",
        vec![],
        "completed",
    );
    invalid
        .thinking_blocks
        .push(crate::ai::ThinkingBlock::RedactedThinking {
            data: "private-marker".into(),
        });
    let model = Model::new(vec![
        reply(
            "",
            vec![call(
                "check",
                "describe_individual",
                json!({"iris":["test:objective"],"reason":"Conferir referência"}),
            )],
            "tool_use",
        ),
        invalid,
        reply(
            "Falta o período anterior. Verifique o registro da colheita.",
            vec![],
            "end_turn",
        ),
    ]);
    let mut metrics = None;
    let mut req = job.request().unwrap();
    req.max_tokens = Some(512);
    let text = decision::coordinate(
        &job,
        &ex,
        None,
        &model,
        req,
        |_| Ok(()),
        "test",
        &mut metrics,
    )
    .await
    .unwrap();
    assert!(text.contains("Falta o período anterior") && text.contains("não concluiu"));
    assert!(!text.contains("Hidden_101"));
    let usage = metrics.unwrap().1.unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_read_input_tokens
        ),
        (360, 30, 210)
    );
    assert!(load(&ex).await.return_stages.is_empty());
    let history = model.history.lock().unwrap();
    assert_eq!(history.len(), 3);
    let final_req = &history[2];
    assert!(
        final_req.tools.is_none()
            && final_req.tool_choice.is_none()
            && !final_req.supports_web_tools
    );
    assert!(final_req.max_tokens.is_some_and(|limit| limit <= 512));
    let context = format!("{:?}", final_req.messages);
    assert!(context.contains("período anterior") && context.contains("test:objective"));
    assert!(!context.contains("Hidden_101") && !context.contains("private-marker"));
}

#[tokio::test]
async fn rewrite_never_runs_a_tool_or_exceeds_one_attempt_and_skips_incomplete_stops() {
    for (stop, repair, count) in [
        ("stop", tool("forbidden", O), 2),
        (
            "end_turn",
            reply("foundation:Hidden_102", vec![], "stop"),
            2,
        ),
        ("length", reply("Não deve ser usado", vec![], "stop"), 1),
    ] {
        let (db, job) = project(DONE, Some(Default::default()));
        let (_dir, ex) = executor(db);
        let model = Model::new(vec![reply(&"x".repeat(901), vec![], stop), repair]);
        let result = run(&ex, &job, &model).await;
        let text = result.unwrap_or_else(|_| job.fallback(false));
        assert!(
            text.contains(&job.task)
                && !text.contains("Hidden_102")
                && !text.contains("Não deve ser usado")
        );
        assert!(!text.contains("entregou o resultado"));
        assert_eq!(model.history.lock().unwrap().len(), count);
        assert!(load(&ex).await.return_stages.is_empty());
    }
}

#[test]
fn property_proof_needs_the_matching_typed_row_and_a_current_snapshot() {
    let property = "test:yield";
    let args = json!({"operations":[{"iri":property}]});
    let response = |data: Value| functions::ToolResult {
        success: true,
        result: Some(data),
        concept: None,
        error: None,
    };
    let row = json!({"iri":property,"property_type":"datatype"});
    for data in [
        json!({"results":[{"properties":[row]}]}),
        json!({"results":[{"iri":"test:other","property_type":"datatype"}]}),
        json!({"results":[{"iri":property}]}),
        json!({"results":[row,row]}),
        json!({"results":[{"iri":property,"property_type":"object","error":"missing"}]}),
    ] {
        assert!(exact_iris("describe_property", &args, &response(data)).is_empty());
    }
    let read = response(json!({"results":[row]}));
    assert!(exact_iris("search", &args, &read).is_empty());
    let mut effects = evidence::Effects::default();
    effects.writes = 1;
    effects.targets.insert(property.into());
    let (mut db, job) = project(FAIL, Some(effects));
    add(
        &mut db,
        &[link(property, "rdf:type", "owl:DatatypeProperty")],
    );
    let snapshot = owl::current_snapshot_tx(&db).unwrap();
    let verified = exact_iris("describe_property", &args, &read)
        .into_iter()
        .map(|id| (id, snapshot))
        .collect();
    assert!(job.authorize_stage(&db, O, None, &verified).is_ok());
    add(&mut db, &[link(property, "rdfs:range", "xsd:integer")]);
    assert!(job.authorize_stage(&db, O, None, &verified).is_err());
}

#[tokio::test]
async fn rewrite_obeys_budget_and_logs_only_a_static_failure_category() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let model = Model::new(vec![reply(
        "Contato: synthetic@example.invalid",
        vec![],
        "stop",
    )]);
    let result = decision::coordinate(
        &job,
        &ex,
        None,
        &model,
        job.request().unwrap(),
        |wire| {
            if wire.tools.is_none() {
                Err("sensitive-marker".into())
            } else {
                Ok(())
            }
        },
        "test",
        &mut None,
    )
    .await;
    assert_eq!(result.unwrap_err(), "context_budget");
    assert_eq!(model.history.lock().unwrap().len(), 1);
    let text = job.fallback(false);
    assert!(
        text.contains("não concluiu")
            && !text.contains("synthetic@")
            && !text.contains("sensitive-marker")
    );
    assert!(load(&ex).await.return_stages.is_empty());
}

// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381166
#[tokio::test]
async fn rejected_dispatch_returns_paired_denial_then_accepts_one_corrected_stage() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let model = Model::new(vec![tool("wrong", FIRST), tool("correct", O)]);
    let text = run(&ex, &job, &model).await.unwrap();
    let state = load(&ex).await;
    assert_eq!(state.return_stages.len(), 1);
    let child = state.return_stages.keys().next().unwrap();
    assert_eq!(state.delegation_specialists[child], O);
    assert!(text.contains(child));
    let history = model.history.lock().unwrap();
    assert_eq!(history.len(), 2);
    let messages = &history[1].messages;
    let MessageContent::ContentBlocks(calls) = &messages[1].content else {
        panic!()
    };
    let MessageContent::ContentBlocks(results) = &messages[2].content else {
        panic!()
    };
    assert!(matches!(&calls[..], [ContentBlock::ToolUse {id, ..}] if id == "wrong"));
    assert!(
        matches!(&results[..], [ContentBlock::ToolResult {tool_use_id, content, is_error:Some(true)}]
        if tool_use_id == "wrong" && content.to_string().contains("destinatários"))
    );
}

#[tokio::test]
async fn repeated_stage_denial_preserves_the_actual_reason_without_claiming_a_dispatch() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let model = Model::new(vec![
        tool("first", FIRST),
        tool("second", FIRST),
        reply(
            "Encaminhei a continuação, já está em execução.",
            vec![],
            "stop",
        ),
    ]);
    let text = run(&ex, &job, &model).await.unwrap();
    assert!(text.contains("especialista não pode") && text.contains("não concluiu"));
    assert!(!text.contains("Encaminhei") && !text.contains("em execução"));
    assert!(load(&ex).await.return_stages.is_empty());
    let history = model.history.lock().unwrap();
    assert_eq!(history.len(), 2);
}

// @ac foundation:AcceptanceCriterion_1798643381166
#[tokio::test]
async fn denial_for_missing_evidence_can_read_the_exact_target_before_correcting() {
    let mut effects = evidence::Effects::default();
    effects.writes = 1;
    effects.targets.insert("test:objective".into());
    let (db, job) = project(FAIL, Some(effects));
    let (_dir, ex) = executor(db);
    let model = Model::new(vec![
        tool("too-early", O),
        read_target("verify", "test:objective"),
        tool("verified", O),
    ]);
    let answer = run(&ex, &job, &model).await.unwrap();
    assert!(answer.contains("Encaminhei"));
    assert_eq!(load(&ex).await.return_stages.len(), 1);
    let history = model.history.lock().unwrap();
    let MessageContent::ContentBlocks(results) = &history[1].messages[2].content else {
        panic!()
    };
    assert!(
        matches!(&results[..], [ContentBlock::ToolResult {tool_use_id, content, is_error:Some(true)}]
        if tool_use_id == "too-early" && content.to_string().contains("leitura"))
    );
}

fn read_target(id: &str, iri: &str) -> GenerateResponse {
    reply(
        "",
        vec![call(
            id,
            "describe_individual",
            json!({"iris":[iri],"reason":"Conferir referência"}),
        )],
        "tool_calls",
    )
}

fn own_route(status: &str, effects: evidence::Effects) -> (Connection, Job) {
    let (mut db, id, run) = tests::setup(false);
    add(
        &mut db,
        &[
            link("test:nova", "foundation:hasStatus", ACTIVE),
            lit("test:user", "foundation:sentAt", "2026-01-01T03:00:00Z"),
            link("test:routes", "rdf:type", "foundation:SoftwareSetting"),
            link("test:routes", "foundation:hasStatus", DONE),
            lit(
                "test:routes",
                "foundation:settingKey",
                "specialistDelegationRoutes:test:nova",
            ),
            lit(
                "test:routes",
                "foundation:settingValue",
                r#"[{"agent_iri":"test:widget-designer","capability":"Cobertura","request_starts":[],"required_terms":[]}]"#,
            ),
        ],
    );
    owl::replace_all_property_literals(
        &mut db,
        &id,
        "foundation:result",
        &["Sete itens. Falta o período anterior de test:objective."],
        "test",
    )
    .unwrap();
    if status != DONE {
        owl::replace_all_property_iris(&mut db, &id, "foundation:hasStatus", &[status], "test")
            .unwrap();
    }
    enqueue_observed(&mut db, C, &id, run, status, Some(effects), None).unwrap();
    let job = next(&db, C).unwrap().unwrap();
    (db, job)
}

fn only_reads() -> evidence::Effects {
    let mut e = evidence::Effects::default();
    e.reads = 2;
    e
}

#[tokio::test]
async fn own_specialist_can_only_fill_one_verified_distinct_gap_after_a_read_only_rejection() {
    let (db, job) = own_route(FAIL, only_reads());
    let (_dir, ex) = executor(db);
    let continuation = |instruction: &str| {
        let mut data = input(FIRST);
        data["instruction"] = json!(instruction);
        data["expected_result"] = json!("Cobertura exclusiva do período anterior");
        reply(
            "",
            vec![call("continue", "delegate_task", data)],
            "tool_calls",
        )
    };
    let narrow = "Confira somente o período anterior de test:objective.";
    for bad in [
        vec![continuation(narrow)],
        vec![read_target("other", FIRST), continuation(narrow)],
        vec![
            read_target("check", "test:objective"),
            continuation("Revisar totais da horta. test:objective"),
        ],
        vec![
            read_target("check", "test:objective"),
            continuation("Confira outro período."),
        ],
    ] {
        let bad_model = Model::new(bad);
        assert!(run(&ex, &job, &bad_model).await.is_err());
        assert!(load(&ex).await.return_stages.is_empty());
    }
    let model = Model::new(vec![
        read_target("check", "test:objective"),
        continuation(narrow),
    ]);
    let text = run(&ex, &job, &model).await.unwrap();
    let state = load(&ex).await;
    assert_eq!(state.return_stages.len(), 1);
    let id = state.return_stages.keys().next().unwrap();
    assert_eq!(state.delegation_specialists[id], FIRST);
    assert!(text.contains(id));
    let recovered = reopen(&ex).await;
    assert!(recovered.request().is_none());
    assert!(store(&ex, &recovered, &text).await.is_some());
    complete(
        &ex,
        id,
        "Cobertura conferida em test:objective.",
        only_reads(),
    )
    .await;
    assert!(reopen(&ex).await.context.next_stage.is_none());
}

#[test]
fn original_recipient_stays_closed_without_positive_read_only_proof() {
    let mut writes = only_reads();
    writes.writes = 1;
    writes.targets.insert("test:objective".into());
    let mut unknown = only_reads();
    unknown.uncertain = true;
    let mut attempted = only_reads();
    attempted.operations.insert("define_property".into());
    for (status, evidence) in [
        (DONE, only_reads()),
        (FAIL, Default::default()),
        (FAIL, writes),
        (FAIL, unknown),
        (FAIL, attempted),
    ] {
        let (_, job) = own_route(status, evidence);
        assert!(!job.context.recipients.contains(FIRST));
    }
}

// @bug foundation:Bug_1798643381066
#[tokio::test]
async fn mixed_calls_cannot_bypass_the_single_correction_or_act_during_final_diagnosis() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let mixed = |id: &str| {
        reply(
            "",
            vec![
                call(id, "delegate_task", input(O)),
                call(
                    &format!("{id}-read"),
                    "describe_individual",
                    json!({"iris":["test:objective"],"reason":"Conferir referência"}),
                ),
            ],
            "tool_calls",
        )
    };
    let model = Model::new(vec![mixed("one"), mixed("two"), tool("forbidden", O)]);
    let message = run(&ex, &job, &model).await.unwrap();
    assert!(message.contains("separadamente"));
    let state = load(&ex).await;
    assert!(state.return_stages.is_empty());
    assert_eq!(state.delegation_origins.len(), 1);
    assert_eq!(model.history.lock().unwrap().len(), 2);
}

// @ac foundation:AcceptanceCriterion_1798643381166
#[tokio::test]
async fn own_gap_cannot_swap_original_assignment_and_acceptance() {
    let (db, job) = own_route(FAIL, only_reads());
    let (_dir, ex) = executor(db);
    let mut proposal = input(FIRST);
    proposal["instruction"] = json!("Total e cobertura test:objective");
    proposal["expected_result"] = json!("Relate a produção da horta.");
    let model = Model::new(vec![
        read_target("check", "test:objective"),
        reply(
            "",
            vec![call("repeat", "delegate_task", proposal)],
            "tool_calls",
        ),
    ]);
    assert!(run(&ex, &job, &model).await.is_err());
    assert!(load(&ex).await.return_stages.is_empty());
}

#[tokio::test]
async fn unconfirmed_writer_cannot_claim_a_dispatch_without_a_receipt() {
    let (db, job) = project(FAIL, Some(Default::default()));
    let (_dir, ex) = executor(db);
    let mut args = input(O);
    args["synthetic_marker"] = json!("private");
    let model = Model::new(vec![
        reply(
            "",
            vec![call("unconfirmed", "delegate_task", args)],
            "tool_calls",
        ),
        reply(
            "Encaminhei a continuação, já está em execução.",
            vec![],
            "stop",
        ),
    ]);
    let text = run(&ex, &job, &model).await.unwrap();
    assert!(load(&ex).await.return_stages.is_empty());
    assert!(!text.contains("Encaminhei") && !text.contains("em execução"));
    assert!(
        text.contains("antes de repetir")
            && !text.contains("private")
            && !text.contains("synthetic_marker")
    );
    assert_eq!(model.history.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn mixed_read_needs_a_receipt_even_when_the_model_claims_a_dispatch() {
    let (db, job) = project(DONE, Some(Default::default()));
    let (_dir, ex) = executor(db);
    for (text, ask) in [
        ("Encaminhei a continuação, já está em execução.", false),
        (
            "Encaminhei a continuação, quer incluir o período anterior?",
            false,
        ),
        (
            "Encaminhei a continuação — quer incluir o período anterior?",
            false,
        ),
        (
            "Encaminhei a continuação. Quer incluir o período anterior?",
            true,
        ),
    ] {
        let model = Model::new(vec![
            reply(
                "",
                vec![
                    call(
                        "r",
                        "describe_individual",
                        json!({"iris":["test:objective"],"reason":"Conferir referência"}),
                    ),
                    call("d", "delegate_task", input(O)),
                ],
                "tool_calls",
            ),
            reply(text, vec![], "stop"),
        ]);
        let answer = run(&ex, &job, &model).await.unwrap();
        assert!(!answer.contains("Encaminhei") && !answer.contains("em execução"));
        assert!(answer.contains("Não criei outra tarefa"));
        assert_eq!(answer.contains("Quer incluir o período anterior?"), ask);
        assert!(load(&ex).await.return_stages.is_empty());
        assert_eq!(model.history.lock().unwrap().len(), 2);
    }
}

// @bug foundation:Bug_1798672816580
// @ac foundation:AcceptanceCriterion_1798672831032
// @ac foundation:AcceptanceCriterion_1798672831086
#[tokio::test]
async fn receipt_reopens_all_targets_with_bounded_preview_and_scoped_pages() {
    let mut e = evidence::Effects::default();
    e.writes = 5;
    e.targets = (0..50)
        .map(|i| format!("test:item_{i:02}_{}", "w".repeat(40)))
        .collect();
    let (db, _) = project(DONE, Some(e.clone()));
    let (dir, ex) = executor(db);
    drop(ex);
    let path = dir.path().join("flow.db");
    let ex = DbExecutor::new(Connection::open(&path).unwrap(), path);
    let job = reopen(&ex).await;
    assert_eq!(job.pending.effects.as_ref(), Some(&e));
    let request_data = |job: &Job| {
        let req = job.request().unwrap();
        let MessageContent::Text(user) = &req.messages[0].content else {
            panic!()
        };
        serde_json::from_str::<Value>(user).unwrap()
    };
    let data = request_data(&job);
    let view = &data["efeitos_observados"];
    assert_eq!(view["target_count"], 50);
    assert_eq!(view["targets"].as_array().unwrap().len(), 16);
    assert_eq!(view["has_more"], true);
    assert_eq!(data["incerteza"], false);
    assert_eq!(data["cobertura"]["entrega_integral_verificada"], false);
    let mut read = view["leitura_de_todos_os_alvos"].clone();
    read["reason"] = json!("Conferir registros");
    let mut second = read.clone();
    second["paging"]["page"] = json!(2);
    let mut prior = job.clone();
    prior.pending.run -= 1;
    let mut stale = request_data(&prior)["efeitos_observados"]["leitura_de_todos_os_alvos"].clone();
    stale["reason"] = json!("Conferir tentativa anterior");
    assert_ne!(stale["paging"]["text_ref"], read["paging"]["text_ref"]);
    for grant in ["read_property_page", "describe_individual"] {
        let mut limited = job.clone();
        limited.context.scope =
            crate::ai::tool_scope::Scope::from_names(true, vec![grant.to_owned()]);
        assert!(
            request_data(&limited)["efeitos_observados"]["leitura_de_todos_os_alvos"].is_null()
        );
    }
    let mut other = read.clone();
    other["individual_iri"] = json!("test:unrelated");
    let model = Model::new(vec![
        reply(
            "",
            vec![
                call("one", "read_property_page", read),
                call("two", "read_property_page", second),
                call("stale", "read_property_page", stale),
                call("other", "read_property_page", other),
            ],
            "tool_use",
        ),
        reply("Ainda faltam verificações.", vec![], "stop"),
    ]);
    let text = run(&ex, &job, &model).await.unwrap();
    assert!(!text.contains("ainda precisa de confirmação"));
    {
        let history = model.history.lock().unwrap();
        let MessageContent::ContentBlocks(blocks) = &history[1].messages[2].content else {
            panic!()
        };
        let mut joined = String::new();
        for (i, b) in blocks.iter().enumerate() {
            let ContentBlock::ToolResult {
                content, is_error, ..
            } = b
            else {
                panic!()
            };
            assert_eq!(*is_error, Some(i >= 2), "{content}");
            if i < 2 {
                let result: Value = serde_json::from_str(content.as_str().unwrap()).unwrap();
                assert!(result["result"]["snapshot_tx"].as_i64().unwrap() > job.pending.run);
                assert_eq!(result["result"]["source"], "receipt_targets");
                joined.push_str(result["result"]["value"].as_str().unwrap());
            }
        }
        assert_eq!(
            joined.lines().collect::<Vec<_>>(),
            e.targets.iter().collect::<Vec<_>>()
        );
    }
    store(&ex, &job, &text).await.unwrap();
    let stored = load(&ex).await;
    assert_eq!(
        stored.receipt_effects.values().collect::<Vec<_>>(),
        vec![&e]
    );
    assert!(stored.pending_returns.is_empty());
}

#[test]
fn receipt_preview_cannot_authorize_the_unseen_seventeenth_target() {
    let mut e = evidence::Effects::default();
    e.writes = 1;
    e.targets = (0..17).map(|i| format!("test:target{i:02}")).collect();
    let (mut db, job) = project(DONE, Some(e.clone()));
    for id in &e.targets {
        add(&mut db, &[link(id, "rdf:type", "test:Thing")]);
    }
    let tx = owl::current_snapshot_tx(&db).unwrap();
    let mut checked = e.targets.iter().take(16).map(|s| (s.clone(), tx)).collect();
    assert!(job.authorize_stage(&db, O, None, &checked).is_err());
    checked.insert(e.targets.last().unwrap().clone(), tx);
    assert!(job.authorize_stage(&db, O, None, &checked).is_ok());
}

// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381166
#[test]
fn prerequisite_evidence_matches_a_whole_reference_only() {
    let present = |text: &str| mentioned_iris(text).any(|id| id == "test:doc");
    for suffix in ["/part", "#section", ".part", "_2", "1", "?field", ":nested"] {
        assert!(!present(&format!("Verificar test:doc{suffix}.")));
    }
    assert!(present("Verificar (`test:doc`)."));
    assert!(present("Ler test:doc, confirmar resultado."));
    assert!(!present("Verificar <test:doc!>."));
    assert!(!present("Verificar `test:doc?`"));
    assert!(mentioned_iris("Leia <https://example.org/id#item>.")
        .any(|id| id == "https://example.org/id#item"));
}

// @ac foundation:AcceptanceCriterion_1798546504894
#[test]
fn return_after_archive_inspection_distinguishes_a_read_from_an_uncertain_write() {
    use std::io::Write;
    let (mut db, job) = project(FAIL, None);
    // The small delegation fixture lacks the indexes required by file protection.
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_cur_pos ON triples(predicate, object, object_value) WHERE is_current = 1 AND retracted = 0;
         CREATE INDEX IF NOT EXISTS idx_pos ON triples(predicate, object, object_value, subject, tx, origin_id)",
    )
    .unwrap();
    let mut archive = tempfile::NamedTempFile::new().unwrap();
    {
        let mut zip = zip::ZipWriter::new(archive.as_file_mut());
        zip.start_file("sample.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"synthetic-only").unwrap();
        zip.finish().unwrap();
    }
    add(
        &mut db,
        &[
            link("test:exec", "foundation:generatedByTask", &job.task),
            link("test:archive", "rdf:type", "foundation:File"),
            lit(
                "test:archive",
                "foundation:filePath",
                &format!("file://{}", archive.path().display()),
            ),
        ],
    );
    let obs = evidence::Observer::new(&job.task);
    for path in [Value::Null, json!("sample.txt")] {
        let call = functions::ToolCall {
            name: "unzip_file".into(),
            arguments: json!({"file_iri":"test:archive","extract_path":path}),
        };
        obs.start(&call.name, &call.arguments);
        let r = functions::execute_read_only_tool(&db, &call);
        assert!(r.success, "{:?}", r.error);
        obs.finish(&call.name, &call.arguments, &r);
    }
    let effects = obs.finish_run(&db, "test:exec");
    assert!(effects.no_effect(), "{effects:?}");
    assert_eq!(effects.reads, 2);
    assert!(effects.operations.is_empty());
    obs.start("run_automation", &json!({}));
    assert!(obs.finish_run(&db, "test:exec").uncertain());
}

#[tokio::test]
async fn return_after_reportless_rejection_can_verify_a_scoped_read_and_continue_once() {
    let (mut db, prior) = own_route(FAIL, only_reads());
    let task = prior.task;
    let instruction =
        "Conferir a produção de test:objective e test:b em test:outside/parte\n\nExpected result\nResumo para test:outside";
    add(
        &mut db,
        &[
            link("test:exec", "foundation:generatedByTask", &task),
            lit(&task, "rdfs:comment", instruction),
            link("test:outside", "rdf:type", "foundation:Objective"),
        ],
    );
    let attempt = owl::current_snapshot_tx(&db).unwrap();
    let obs = evidence::Observer::new(&task);
    let read_call = functions::ToolCall {
        name: "describe_individual".into(),
        arguments: json!({"iris":["test:objective","test:outside"]}),
    };
    obs.start(&read_call.name, &read_call.arguments);
    let r = functions::execute_agent_read(&db, &read_call, true);
    assert_eq!(
        exact_iris(&read_call.name, &read_call.arguments, &r).len(),
        2
    );
    obs.finish(&read_call.name, &read_call.arguments, &r);
    add(
        &mut db,
        &[lit(
            &task,
            "foundation:result",
            "Task ended without a new nonblank result. No final explanation was provided.",
        )],
    );
    for _ in 0..2 {
        let effects = obs.finish_run(&db, "test:exec");
        enqueue_observed(
            &mut db,
            C,
            &task,
            attempt,
            FAIL,
            Some(effects),
            Some(instruction),
        )
        .unwrap();
    }
    let (dir, ex) = executor(db);
    let job = reopen(&ex).await;
    assert_eq!(job.pending.run, attempt);
    assert!(!job.report.contains("test:objective"));
    assert!(job.context.recipients.contains(FIRST));
    let req = job.request().unwrap();
    let MessageContent::Text(content) = &req.messages[0].content else {
        panic!("missing return context");
    };
    let payload: Value = serde_json::from_str(content).unwrap();
    assert_eq!(payload["leituras_no_escopo"], json!(["test:objective"]));
    assert_eq!(payload["efeitos_observados"]["writes"], 0);
    assert!(req.tools.unwrap().iter().any(|t| t.name == "delegate_task"));
    let narrow = |reference: &str| {
        let mut data = input(FIRST);
        data["instruction"] = json!(format!("Verifique apenas o mês faltante de {reference}."));
        data["expected_result"] = json!("Dados verificados do mês ausente");
        reply("", vec![call("next", "delegate_task", data)], "tool_calls")
    };
    for rejected in [
        vec![narrow("test:objective")],
        vec![read_target("wrong", "test:b"), narrow("test:b")],
        vec![
            read_target("prefix", "test:objective"),
            narrow("test:objective/parte"),
        ],
        vec![
            read_target("outside", "test:outside"),
            narrow("test:outside"),
        ],
    ] {
        assert!(run(&ex, &job, &Model::new(rejected)).await.is_err());
        assert!(load(&ex).await.return_stages.is_empty());
    }
    let model = Model::new(vec![
        read_target("verify", "test:objective"),
        narrow("test:objective"),
    ]);
    let result = run(&ex, &job, &model).await.unwrap();
    assert_eq!(model.history.lock().unwrap().len(), 2);
    assert_eq!(load(&ex).await.return_stages.len(), 1);
    drop(ex);
    let path = dir.path().join("flow.db");
    let ex = DbExecutor::new(Connection::open(&path).unwrap(), path);
    let restored = reopen(&ex).await;
    assert!(restored.request().is_none());
    assert!(store(&ex, &restored, &result).await.is_some());
    assert!(store(&ex, &restored, &result).await.is_none());
    let state = load(&ex).await;
    assert_eq!(state.return_stages.len(), 1);
    assert_eq!(state.task_receipts.len(), 1);
    assert!(state.pending_returns.is_empty());
    assert!(state
        .receipt_effects
        .values()
        .all(|e| e.direct_reads.is_empty()));
}

// @ac foundation:AcceptanceCriterion_1798643381166
#[test]
fn diagnostic_text_cannot_enable_a_gap_without_a_verified_assignment_read() {
    let description = "Verificar test:objective\n\nExpected result\nTotais";
    for (assignment, direct_read) in [
        (Some(description), None),
        (Some("other assignment"), Some("test:objective")),
        (Some(description), Some("test:b")),
        (None, Some("test:objective")),
    ] {
        let (mut db, prior) = own_route(FAIL, only_reads());
        let task = prior.task;
        add(&mut db, &[lit(&task, "rdfs:comment", description)]);
        let attempt = owl::current_snapshot_tx(&db).unwrap();
        let mut evidence = only_reads();
        evidence.direct_reads.extend(direct_read.map(str::to_owned));
        add(
            &mut db,
            &[lit(
                &task,
                "foundation:result",
                "No final explanation was provided.",
            )],
        );
        enqueue_observed(&mut db, C, &task, attempt, FAIL, Some(evidence), assignment).unwrap();
        let job = next(&db, C).unwrap().unwrap();
        assert!(job.request().is_some());
        if assignment.is_some() {
            assert!(!job.context.recipients.contains(FIRST));
        } else {
            // A real report can contain the same words as a diagnostic.
            assert!(job.pending.unreported_reads.is_none());
        }
        let checked = BTreeMap::from([("test:objective".to_owned(), attempt)]);
        assert!(job.authorize_stage(&db, FIRST, None, &checked).is_err());
    }
}
