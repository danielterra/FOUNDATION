// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381157
// @ac foundation:AcceptanceCriterion_1798643381166
use super::*;
use crate::{
    ai::{
        openai_responses::OpenAIResponsesProvider, tool_scope::Scope, AiProvider, ChatMessage,
        GenerateOnce, GenerateRequest, GenerateResponse,
    },
    commands::chat::task_return::evidence::Observer,
    eavto::{Object, Triple},
    owl,
    process_automation::{
        task_manager::{commit_outcome, execution_instructions},
        tool_loop,
    },
};
use std::{collections::VecDeque, sync::Mutex};

const TASK: &str = "test:assignment";
const SPEC: &str = "test:Field";
fn call(id: &str, name: &str, mut input: Value) -> ToolCall {
    input["reason"] = json!("Conferir entrega");
    ToolCall {
        id: id.into(),
        name: name.into(),
        input,
    }
}
fn submit(id: &str, status: &str, gap: &str, next: &str) -> ToolCall {
    call(
        id,
        SUBMIT_TASK_REPORT,
        json!({"status":status,"result":"Definition recorded",
       "verification":"Checked the field and its range.","remaining":gap,"next_action":next}),
    )
}
fn property(iri: &str) -> Value {
    json!({"iri":iri,"label":"Measure","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS","domains":["test:Item"]})
}

struct Script {
    turns: Mutex<VecDeque<Vec<ToolCall>>>,
    requests: Mutex<Vec<GenerateRequest>>,
}
fn wire() -> OpenAIResponsesProvider {
    OpenAIResponsesProvider::new("fixture".into(), "gpt-6-luna".into(), 5)
        .with_effort(Some("high".into()))
}
impl GenerateOnce for Script {
    async fn generate_once(&self, req: GenerateRequest) -> Result<GenerateResponse, String> {
        self.requests.lock().unwrap().push(req);
        let calls = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected replay");
        Ok(GenerateResponse {
            content: String::new(),
            stop_reason: Some("tool_calls".into()),
            tool_calls: calls,
            thinking_blocks: vec![],
            usage: None,
            model_used: None,
        })
    }
}

#[tokio::test]
async fn delegated_report_finishes_missing_step_once_after_rollback_without_publishing_a_partial() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let mut db =
        crate::eavto::connection::initialize_db_with_emit_deferred(&path, None::<fn(&str, Value)>)
            .unwrap();
    let link = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Iri(v.into()));
    owl::assert_raw_triples_with_tx(
        &mut db,
        &[
            link("test:Item", "rdf:type", "owl:Class"),
            link(TASK, "rdf:type", "foundation:Task"),
            link(TASK, "foundation:assignee", "test:specialist"),
            link(TASK, "foundation:hasStatus", "foundation:InProgress"),
            link(TASK, "foundation:delegatedFromConversation", "test:origin"),
            link("test:run", "foundation:generatedByTask", TASK),
        ],
        "fixture",
    )
    .unwrap();
    let start = owl::current_snapshot_tx(&db).unwrap();
    let db = owl::DbExecutor::new(db, path);
    let script = Script {
        turns: Mutex::new(VecDeque::from([
            vec![call(
                "rollback",
                "define_property",
                json!({"operations":[property("test:rolledBack"),{}]}),
            )],
            vec![call(
                "create",
                "define_property",
                json!({"operations":[property(SPEC)]}),
            )],
            vec![call(
                "partial",
                "replace_property_values",
                json!({"operations":[{"iri":TASK,"property_iri":"foundation:result","values":["Still missing verification."]}]}),
            )],
            vec![
                submit("mixed", "completed", "", ""),
                call(
                    "unwanted",
                    "define_property",
                    json!({"operations":[property("test:unwanted")]}),
                ),
            ],
            vec![submit("gap", "completed", "Need actual checks", "")],
            vec![submit("premature", "completed", "", "")],
            vec![call(
                "check",
                "describe_property",
                json!({"operations":[{"iri":SPEC}]}),
            )],
            vec![submit("verified", "completed", "", "")],
        ])),
        requests: Default::default(),
    };
    let scope = Scope::from_names(
        true,
        vec![
            "define_property".into(),
            "replace_property_values".into(),
            "describe_property".into(),
        ],
    );
    let (mut tools, controls) =
        crate::ai::functions::control_modeling::task_catalog(&scope, TASK, "test:specialist");
    tools.push(definition());
    for tool in &mut tools {
        crate::commands::chat::loop_tools::inject_reason_into_schema(&mut tool.input_schema);
    }
    let observed = Observer::new(TASK);
    let cfg = tool_loop::ToolLoopConfig {
        assignment: Some(Assignment::new(TASK, start, "test:specialist")),
        task_effects: Some(observed.clone()),
        tools,
        control_modeling: controls,
        max_iterations: 12,
        compaction_threshold: 0.0,
        ..Default::default()
    };
    let prompt = execution_instructions("Ontologist", TASK, &scope, true);
    assert!(!prompt.contains("via replace_property_values"));
    let output = tool_loop::run_with_generator(
        &db,
        None,
        &AiProvider::OpenAIResponses(wire()),
        &script,
        vec![ChatMessage::text(
            "user",
            format!("Define one field and verify its schema. {prompt}"),
        )],
        cfg,
    )
    .await
    .unwrap();
    assert!(script.turns.lock().unwrap().is_empty());
    assert!(matches!(
        output.report.as_ref().map(|r| &r.status),
        Some(ReportStatus::Completed)
    ));
    {
        let requests = script.requests.lock().unwrap();
        let req = requests.last().unwrap();
        let tool = req
            .tools
            .iter()
            .flatten()
            .find(|t| t.name == SUBMIT_TASK_REPORT)
            .unwrap();
        assert_eq!(tool.input_schema["additionalProperties"], false);
        let outputs: Vec<_> = req
            .messages
            .iter()
            .flat_map(|m| {
                let v = serde_json::to_value(&m.content).unwrap();
                v.as_array().cloned().unwrap_or_default()
            })
            .collect();
        for (id, expected) in [
            ("partial", "No operation"),
            ("mixed", "No operation"),
            ("unwanted", "No operation"),
            ("gap", "Unmet requirements"),
            ("premature", "Read back"),
            ("check", SPEC),
        ] {
            let row = outputs
                .iter()
                .find(|v| v["type"] == "tool_result" && v["tool_use_id"] == id)
                .unwrap();
            assert!(row["content"].to_string().contains(expected), "{id} {row}");
        }
    }
    db.write(move |conn| {
        assert!(owl::Property::get(conn, "test:unwanted").unwrap().is_none());
        assert!(owl::Property::get(conn, "test:rolledBack")
            .unwrap()
            .is_none());
        let effects = serde_json::to_value(observed.finish_run(conn, "test:run")).unwrap();
        assert_eq!(effects["writes"], 1);
        assert_eq!(effects["uncertain"], false);
        assert!(owl::get_literal_property(conn, TASK, "foundation:result")
            .unwrap()
            .is_none());
        active(conn, TASK, start)?;
        let close = |conn: &mut owl::Connection| {
            commit_outcome(conn, TASK, start, true, output.report.as_ref(), "", None)
        };
        let (result, status) = owl::with_transaction(conn, close)?.unwrap();
        assert_eq!(status, "foundation:Completed");
        assert!(result.contains("range"));
        assert!(owl::with_transaction(conn, close)?.is_none());
        Ok(String::new())
    })
    .await
    .unwrap();
}

#[test]
fn delegated_report_rejection_keeps_diagnosis_and_allows_only_one_review() {
    let mut job = Assignment::new(TASK, 1, "test:specialist");
    let original = submit(
        "refuse",
        "rejected",
        "Missing authoritative input",
        "Confirm input",
    );
    let calls = [original];
    assert!(job
        .submit(&calls, &[], false, true)
        .unwrap_err()
        .contains("Review remaining gaps"));
    let refusal = job.submit(&calls, &[], false, true).unwrap();
    assert!(matches!(refusal.status, ReportStatus::Rejected));
    assert!(refusal.result.contains("Missing authoritative input"));
    assert!(refusal.result.contains("Confirm input"));
    assert!(job
        .submit(&[submit("invalid", "rejected", "", "")], &[], false, true)
        .is_err());
    for name in [
        "replace_property_values",
        "add_property_values",
        "remove_property_values",
        "clear_property",
    ] {
        for property in ["foundation:result", "foundation:hasStatus"] {
            let update = |id: &str| {
                call(
                    "r",
                    name,
                    json!({"operations":[{"iri":id,"property_iri":property}]}),
                )
            };
            assert!(job.report_batch(&[update(TASK)]));
            assert!(!job.report_batch(&[update("test:other")]));
        }
    }
}

#[test]
fn a_later_edit_invalidates_the_prior_check_and_requires_the_changed_field() {
    let mut job = Assignment::new(TASK, 1, "test:specialist");
    let complete = [submit("done", "completed", "", "")];
    let ok = |value| ToolResult {
        success: true,
        result: Some(value),
        error: None,
        concept: None,
    };
    let write = ok(json!({"results":[{"iri":"test:item"}]}));
    let read = ok(json!({"individuals":[{"iri":"test:item"}]}));
    let identity = json!({"iris":["test:item"]});
    let change = json!({"operations":[{"iri":"test:item","property_iri":"test:measure"}]});
    job.observe("assert_individual", &json!({}), &write);
    job.observe("describe_individual", &identity, &read);
    assert!(job.submit(&complete, &[], false, true).is_ok());
    job.observe("replace_property_values", &change, &write);
    job.observe("describe_individual", &identity, &read);
    assert!(job
        .submit(&complete, &[], false, true)
        .unwrap_err()
        .contains("test:measure"));
    job.observe(
        "describe_individual",
        &json!({"iris":["test:item"],"property_iris":["test:measure"]}),
        &read,
    );
    assert!(job.submit(&complete, &[], false, true).is_ok());
    let failed = ToolResult {
        success: false,
        result: None,
        error: Some("Missing field".into()),
        concept: None,
    };
    job.observe("define_property", &change, &failed);
    assert!(job.submit(&complete, &[], false, true).is_err());
}

#[test]
fn interrupted_delegated_write_is_reported_once_but_reads_can_resume() {
    use super::super::tests::result_fixture;
    use crate::eavto::store;
    let mut db = result_fixture();
    let task = "test:task";
    let link = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Iri(v.into()));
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
    store::assert_triples(
        &mut db,
        &[
            link("foundation:InProgress", "rdf:type", "foundation:Status"),
            link(task, "foundation:delegatedFromConversation", "test:origin"),
            link("test:run", "foundation:generatedByTask", task),
            lit(task, "foundation:startedAt", "2026-10-10T01:00:00Z"),
        ],
        "fixture",
    )
    .unwrap();
    super::super::set_status(&mut db, task, "foundation:InProgress").unwrap();
    for (name, protected) in [("describe_class", false), ("define_property", true)] {
        let msg = format!("test:msg-{name}");
        let call = format!("test:call-{name}");
        store::assert_triples(
            &mut db,
            &[
                link(&msg, "foundation:partOfConversation", "test:run"),
                link(&msg, "foundation:hasContentBlock", &call),
                lit(&call, "anthropic:toolName", name),
            ],
            "fixture",
        )
        .unwrap();
        assert_eq!(preserve_interrupted(&mut db, task).unwrap(), protected);
    }
    let snapshot = owl::current_snapshot_tx(&db).unwrap();
    assert!(preserve_interrupted(&mut db, task).unwrap());
    assert_eq!(owl::current_snapshot_tx(&db).unwrap(), snapshot);
    assert_eq!(
        owl::get_iri_property(&db, task, "foundation:hasStatus")
            .unwrap()
            .as_deref(),
        Some("foundation:Rejected")
    );
    assert!(owl::get_literal_property(&db, task, "foundation:startedAt")
        .unwrap()
        .is_some());
}
