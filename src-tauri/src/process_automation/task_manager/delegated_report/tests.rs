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
    check_interrupted_assignment("define_property");
}

// @ac foundation:AcceptanceCriterion_1798546504894
#[test]
fn interrupted_archive_before_commit_does_not_restart_the_assignment() {
    check_interrupted_assignment("unzip_file");
}

fn check_interrupted_assignment(protected_call: &str) {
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
    for (name, protected) in [("describe_class", false), (protected_call, true)] {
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

// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381157
fn paged_read(job: &mut Assignment, block: &str, page: u64, success: bool) {
    job.observe(
        "read_property_page",
        &json!({"individual_iri":block, "property_iri":"anthropic:resultContent",
            "paging":{"mode":"legacy","page":page,"page_size":2000,"value_index":0}}),
        &ToolResult {
            success,
            result: success.then(|| {
                json!({
            "page":page,"total_chars":56619,"total_pages":29,
            "has_next_page":page<29,"value":"synthetic portion"})
            }),
            error: (!success).then(|| "Access denied".into()),
            concept: None,
        },
    );
}

#[test]
fn partial_page_review_does_not_accept_an_unrelated_pilot_as_progress() {
    let mut job = Assignment::new(TASK, 1, "test:specialist");
    let tools = crate::ai::functions::get_tool_definitions();
    let block = "anthropic:ToolResultBlock_fixture";
    job.remember_read(
        block,
        &json!({"iris":["test:pilot","test:x","test:y"],"property_iris":["test:key"]}),
        56619,
    );
    paged_read(&mut job, block, 1, true);
    let refused = [submit(
        "r",
        "rejected",
        "Missing remaining entries",
        "Check the other pages",
    )];
    let hint = job.submit(&refused, &tools, false, true).unwrap_err();
    job.delivered_projection(
        &json!({"iris":["test:pilot","test:other"],"property_iris":["test:key"]}),
        &ToolResult {
            success: true,
            result: Some(json!({"individuals":[{"iri":"test:pilot"},{"iri":"test:other"}]})),
            error: None,
            concept: None,
        },
    );
    let second = job
        .submit(&refused, &tools, false, true)
        .expect_err("an unrelated check cannot close an unread result");
    for message in [hint, second] {
        assert!(message.contains("read_property_page") && message.contains(block));
        assert!(message.contains("\"page\":2"));
        assert!(message.contains("test:pilot"));
    }
    paged_read(&mut job, block, 2, false);
    let rejected = job.submit(&refused, &tools, false, true).unwrap();
    assert!(matches!(rejected.status, ReportStatus::Rejected));
}

fn opened() -> (Assignment, Vec<ToolDefinition>, &'static str) {
    let mut a = Assignment::new(TASK, 1, "test:specialist");
    let block = "anthropic:ToolResultBlock_12345_0";
    a.remember_read(
        block,
        &json!({"iris":["test:a","test:b"],"property_iris":["test:key"]}),
        56619,
    );
    paged_read(&mut a, block, 1, true);
    (a, crate::ai::functions::get_tool_definitions(), block)
}

#[test]
fn partial_page_review_tracks_contiguous_coverage_and_respects_budget() {
    let (mut a, tools, block) = opened();
    let reject = [submit("r", "rejected", "Unknown entries", "Check pages")];
    let done = [submit("d", "completed", "", "")];
    assert!(a
        .submit(&reject, &tools, false, true)
        .unwrap_err()
        .contains("\"page\":2"));
    paged_read(&mut a, block, 29, true);
    paged_read(&mut a, "test:another", 2, true);
    paged_read(&mut a, block, 1, true);
    assert!(a
        .submit(&reject, &tools, false, true)
        .unwrap_err()
        .contains("\"page\":2"));
    paged_read(&mut a, block, 2, true);
    assert!(a
        .submit(&done, &tools, false, true)
        .unwrap_err()
        .contains("\"page\":3"));
    for page in 3..=29 {
        paged_read(&mut a, block, page, true);
    }
    assert!(matches!(
        a.submit(&done, &tools, false, true).unwrap().status,
        ReportStatus::Completed
    ));
    let (mut b, _, _) = opened();
    assert!(b
        .submit(&reject, &tools, false, false)
        .unwrap()
        .result
        .contains("1 de 29"));
}

#[test]
fn partial_page_review_preserves_honest_stop_without_endless_report_retries() {
    let (mut a, tools, _) = opened();
    let reject = [submit(
        "r",
        "rejected",
        "Unable to verify other entries",
        "Request missing authorization",
    )];
    for _ in 0..2 {
        assert!(a.submit(&reject, &tools, false, true).is_err());
    }
    assert!(a
        .submit(&[submit("d", "completed", "", "")], &tools, false, true)
        .is_err());
    let report = a.submit(&reject, &tools, false, true).unwrap();
    assert!(matches!(report.status, ReportStatus::Rejected));
    assert!(report.result.contains("1 de 29"));
}

#[test]
fn partial_page_review_accepts_small_verified_batches_instead_of_fragment_traversal() {
    let (mut a, tools, _) = opened();
    let reject = [submit(
        "r",
        "rejected",
        "Not checked",
        "Check other entries",
    )];
    assert!(a.submit(&reject, &tools, false, true).is_err());
    for (iri, field) in [
        ("test:a", "test:key"),
        ("test:a", "test:key"),
        ("test:b", "test:wrong"),
        ("test:b", "test:key"),
    ] {
        a.delivered_projection(&json!({"iris":[iri],"property_iris":[field],"include_metadata":false}),
        &ToolResult{success:true,result:Some(json!({"individuals":[{"iri":iri,"properties":[{"property":field,"values":[]}]}]})),error:None,concept:None});
        if iri == "test:a" || field == "test:wrong" {
            let tip = a
                .submit(&[submit("s", "completed", "", "")], &tools, false, true)
                .unwrap_err();
            assert!(!tip.contains("test:a"));
        }
    }
    assert!(a
        .submit(&[submit("d", "completed", "", "")], &tools, false, true)
        .is_ok());
}

// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381157
#[tokio::test]
async fn delegated_loop_follows_actual_stored_page_and_rejects_irrelevant_evidence() {
    use crate::ai::providers::ContentBlock;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("pages.db");
    let mut conn =
        crate::eavto::connection::initialize_db_with_emit_deferred(&path, None::<fn(&str, Value)>)
            .unwrap();
    let link = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Iri(v.into()));
    let mut facts = vec![
        link("test:Item", "rdf:type", "owl:Class"),
        link(TASK, "rdf:type", "foundation:Task"),
        link(TASK, "foundation:assignee", "test:specialist"),
        link(TASK, "foundation:hasStatus", "foundation:InProgress"),
        link(TASK, "foundation:delegatedFromConversation", "test:origin"),
        link("test:run", "rdf:type", "foundation:AIConversation"),
        link("test:run", "foundation:generatedByTask", TASK),
    ];
    let fields: Vec<_> = (0..6).map(|n| format!("test:measure{n}")).collect();
    let ids: Vec<_> = (0..27).map(|n| format!("test:item{n}")).collect();
    for key in &fields {
        facts.push(link(key, "rdf:type", "owl:DatatypeProperty"));
        facts.push(link(key, "rdfs:domain", "test:Item"));
    }
    for id in &ids {
        facts.push(link(id, "rdf:type", "test:Item"));
        for key in &fields {
            facts.push(Triple::new(
                id,
                key,
                Object::Literal {
                    value: format!("medição {key} — {id}"),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            ));
        }
    }
    owl::assert_raw_triples_with_tx(&mut conn, &facts, "fixture").unwrap();
    let start = owl::current_snapshot_tx(&conn).unwrap();
    let projection =
        |rows: &[String]| json!({"iris":rows,"property_iris":fields,"include_metadata":false});
    let args = projection(&ids[..26]);
    let raw = crate::ai::functions::execute_agent_read(
        &conn,
        &crate::ai::functions::ToolCall {
            name: "describe_individual".into(),
            arguments: args.clone(),
        },
        true,
    )
    .result
    .unwrap()
    .to_string();
    let pages = raw.chars().count().div_ceil(2000);
    assert!(pages > 2);
    let db = owl::DbExecutor::new(conn, path);
    let mut persisted = ChatMessage::with_blocks(
        "user",
        vec![ContentBlock::ToolResult {
            tool_use_id: "batch".into(),
            content: json!(raw),
            is_error: Some(false),
        }],
    );
    let blocks = crate::process_automation::agent_task::to_storage_blocks(&persisted.content);
    let (_, refs) = crate::commands::chat_storage::create_message_with_result_refs(
        &db, "test:run", "user", blocks,
    )
    .await
    .unwrap();
    let source = refs[0].1.clone();
    persisted.tool_result_refs = refs;
    let history = vec![
        ChatMessage::text("user", "Check all groups, preserving every source."),
        ChatMessage::with_blocks(
            "assistant",
            vec![ContentBlock::ToolUse {
                id: "batch".into(),
                name: "describe_individual".into(),
                input: args,
            }],
        ),
        persisted,
    ];
    let page = |n| {
        call(
            &format!("page{n}"),
            "read_property_page",
            json!({
                "individual_iri":source,"property_iri":"anthropic:resultContent",
                "paging":{"mode":"legacy","page":n,"page_size":2000,"value_index":0}
            }),
        )
    };
    let reject = |name| {
        submit(
            name,
            "rejected",
            "Remaining items unchecked",
            "Check other groups",
        )
    };
    let script = Script {
        turns: Mutex::new(VecDeque::from([
            vec![page(1)],
            vec![reject("early")],
            vec![call("pilot", "describe_individual", projection(&ids[25..]))],
            vec![reject("unrelated")],
            vec![page(2)],
            vec![
                call("part1", "describe_individual", projection(&ids[..13])),
                call("part2", "describe_individual", projection(&ids[13..26])),
            ],
            vec![submit("done", "completed", "", "")],
        ])),
        requests: Default::default(),
    };
    let mut tools: Vec<_> = crate::ai::functions::get_tool_definitions()
        .into_iter()
        .filter(|t| {
            matches!(
                t.name.as_str(),
                "describe_individual" | "read_property_page"
            )
        })
        .collect();
    tools.push(definition());
    let output = tool_loop::run_with_generator(
        &db,
        None,
        &AiProvider::OpenAIResponses(wire()),
        &script,
        history,
        tool_loop::ToolLoopConfig {
            assignment: Some(Assignment::new(TASK, start, "test:specialist")),
            tools,
            persist_to: Some(tool_loop::PersistConfig {
                conv_iri: "test:run".into(),
                model_identifier: "fixture".into(),
            }),
            max_iterations: 10,
            compaction_threshold: 0.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        output.report.unwrap().status,
        ReportStatus::Completed
    ));
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests.len(), 7);
    let contents: std::collections::BTreeMap<_, _> = requests
        .last()
        .unwrap()
        .messages
        .iter()
        .flat_map(|m| {
            serde_json::to_value(&m.content)
                .unwrap()
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|v| v["type"] == "tool_result")
        .map(|v| {
            (
                v["tool_use_id"].as_str().unwrap().to_owned(),
                v["content"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(contents["batch"].contains("\"columns\"") && contents["batch"].len() < raw.len());
    for id in ["early", "unrelated"] {
        assert!(
            contents[id].contains(&source) && contents[id].contains("\"page\":2"),
            "{id}: {}",
            contents[id]
        );
    }
    let result: Value = serde_json::from_str(&contents["page2"]).unwrap();
    assert_eq!(result["total_pages"], pages);
    assert_eq!(
        result["value"],
        raw.chars().skip(2000).take(2000).collect::<String>()
    );
    eprintln!(
        "stored projected read: {} -> {} bytes, {pages} pages",
        raw.len(),
        contents["batch"].len()
    );
}

#[test]
fn partial_page_review_preserves_challenged_source_after_failed_access_or_optional_read() {
    let (mut a, tools, block) = opened();
    let reject = [submit(
        "r",
        "rejected",
        "Scope incomplete",
        "Check missing data",
    )];
    let done = [submit("d", "completed", "", "")];
    assert!(a
        .submit(&reject, &tools, false, true)
        .unwrap_err()
        .contains(block));
    let other = "anthropic:ToolResultBlock_111_0";
    a.remember_read(
        other,
        &json!({"iris":["test:x"],"property_iris":["test:key"]}),
        56619,
    );
    paged_read(&mut a, other, 1, true);
    assert!(a
        .submit(&done, &tools, false, true)
        .unwrap_err()
        .contains(block));
    paged_read(&mut a, block, 2, false);
    a.observe(
        "search",
        &json!({}),
        &ToolResult {
            success: true,
            result: Some(json!({})),
            error: None,
            concept: None,
        },
    );
    assert!(a
        .submit(&done, &tools, false, true)
        .unwrap_err()
        .contains("1 de 29"));
}

#[test]
fn partial_page_review_does_not_count_identical_batch_as_a_smaller_projection() {
    let (mut a, tools, _) = opened();
    assert!(a
        .submit(
            &[submit("r", "rejected", "Missing data", "Read remainder")],
            &tools,
            false,
            true
        )
        .is_err());
    a.delivered_projection(
        &json!({"iris":["test:a","test:b"],"property_iris":["test:key"]}),
        &ToolResult {
            success: true,
            result: Some(json!({"individuals":[{"iri":"test:a"},{"iri":"test:b"}]})),
            error: None,
            concept: None,
        },
    );
    assert!(a
        .submit(&[submit("d", "completed", "", "")], &tools, false, true)
        .is_err());
}
