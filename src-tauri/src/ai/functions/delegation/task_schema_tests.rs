// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798459940940
use crate::ai::functions::{execute_read_only_tool, execute_tool, ToolCall};
use crate::commands::chat_storage::create_delegated_result_message;

fn required(conn: &Connection) -> Vec<String> {
    let call = ToolCall {
        name: "describe_class".into(),
        arguments: json!({"iris":["foundation:Task"]}),
    };
    let description = execute_read_only_tool(conn, &call);
    assert!(description.success, "{description:?}");
    let mut fields: Vec<_> = description.result.unwrap()["classes"][0]["requiredFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["property"].as_str().unwrap().to_owned())
        .collect();
    fields.sort();
    fields
}

fn write(conn: &mut Connection, name: &str, op: Value) -> ToolResult {
    let call = ToolCall {
        name: name.into(),
        arguments: json!({"operations":[op]}),
    };
    execute_tool(conn, &call, None, None)
}

fn task_count(conn: &Connection) -> usize {
    crate::eavto::query::get_by_predicate_object(conn, "rdf:type", "foundation:Task")
        .unwrap()
        .triples
        .len()
}

#[tokio::test]
async fn task_schema_change_preserves_required_fields_and_dispatch_identity() {
    // Import the pinned product seed first. Adding only synthetic individuals
    // keeps the class, ancestors, ranges and validation rules authoritative.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("task.db");
    let open = || {
        crate::eavto::connection::initialize_db_with_emit_deferred(&path, None::<fn(&str, Value)>)
            .unwrap()
    };
    let mut conn = open();
    crate::owl::seed_icon_library(&mut conn);
    assert_eq!(
        required(&conn),
        ["foundation:assignee", "foundation:hasStatus"]
    );
    let triples = [
        ("test:nova", "rdf:type", "foundation:SoftwareAgent"),
        (PO, "rdf:type", "foundation:SoftwareAgent"),
        (PO, "foundation:hasStatus", ACTIVE_AGENT),
        (PROJ, "rdf:type", "foundation:Objective"),
        (PROJ, "foundation:hasStatus", "foundation:Pending"),
        (CONV, "rdf:type", "foundation:AIConversation"),
        (CONV, "foundation:handledBy", "test:nova"),
        ("test:user", "foundation:partOfConversation", CONV),
        ("test:user", "foundation:hasContentBlock", "test:block"),
        ("test:assistant", "foundation:partOfConversation", CONV),
    ]
    .map(|(s, p, o)| Triple::new(s, p, Object::Iri(o.into())));
    crate::owl::assert_raw_triples_with_tx(&mut conn, &triples, "test").unwrap();
    let args = json!({"agent_iri":PO,"objective_iri":null,
        "instruction":"Review the synthetic release.",
        "expected_result":"Test release plan"});
    let send = |c: &mut Connection, user: &str| {
        retry::dispatch(c, CONV, "test:assistant", user, &args, true, true, None)
    };
    let baseline = task_count(&conn);
    // Reproduce the additional restriction on an upgraded installation.
    crate::owl::cardinality::add_class_min_cardinality(
        &mut conn,
        "foundation:Task",
        "foundation:taskObjective",
        1,
        "test",
    )
    .unwrap();
    assert_eq!(
        required(&conn),
        [
            "foundation:assignee",
            "foundation:hasStatus",
            "foundation:taskObjective"
        ]
    );
    let existing = write(
        &mut conn,
        "assert_individual",
        json!({
            "class_iri":"foundation:Task","label":"Existing task", "properties":[
                {"property_iri":"foundation:assignee","values":[PO]},
                {"property_iri":"foundation:hasStatus","values":["foundation:InProgress"]},
                {"property_iri":"foundation:taskObjective","values":[PROJ]}]
        }),
    );
    assert!(existing.success, "{existing:?}");
    let old = existing.result.unwrap();
    let linked = old["results"][0]["iri"].as_str().unwrap();
    let failure = send(&mut conn, "test:user");
    assert!(
        !failure.success
            && failure
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("Required property 'foundation:taskObjective'"),
        "{failure:?}"
    );
    assert_provider_pair("schema_denied", &args, &failure);
    assert!(focus::load(&conn, CONV)
        .unwrap()
        .delegation_requests
        .is_empty());
    assert_eq!(task_count(&conn), baseline + 1);
    drop(conn);
    let mut conn = open();
    let evidence = || {
        let state = focus::load(&conn, CONV).unwrap();
        assert!(state.delegation_origins.is_empty());
        serde_json::to_value(state.dispatch_attempts.values().next().unwrap()).unwrap()
    };
    assert_eq!(evidence()["outcome"]["kind"], "rolled_back");
    let click = |c: &Connection, id: &str| retry::manual_grant(c, CONV, "test:user", id).unwrap();
    let manual = |c: &mut Connection, grant: &retry::ManualGrant| {
        retry::dispatch_with_manual(
            c,
            CONV,
            "test:assistant",
            "test:user",
            &args,
            true,
            true,
            None,
            Some(grant),
        )
    };
    // An explicit retry before the schema is fixed still fails, once.
    let original = click(&conn, "first-click").unwrap();
    let concurrent = click(&conn, "second-click").unwrap();
    let invalid = manual(&mut conn, &original);
    assert!(!invalid.success && invalid.error.unwrap().contains("Required property"));
    assert_eq!(invalid.result.unwrap()["recovery"], "stop");
    assert_eq!(task_count(&conn), baseline + 1);
    assert!(click(&conn, "first-click").is_none());
    assert!(!manual(&mut conn, &concurrent).success);
    assert!(!send(&mut conn, "test:user").success);
    let schema = write(
        &mut conn,
        "define_class",
        json!({
            "iri":"foundation:Task","property_restrictions":[
                {"property_iri":"foundation:assignee","cardinality_min":1},
                {"property_iri":"foundation:hasStatus","cardinality_min":1}]
        }),
    );
    assert!(schema.success, "{schema:?}");
    drop(conn);
    let mut conn = open();
    assert_eq!(
        required(&conn),
        ["foundation:assignee", "foundation:hasStatus"]
    );
    assert_eq!(
        get_iri_property(&conn, linked, "foundation:taskObjective")
            .unwrap()
            .as_deref(),
        Some(PROJ)
    );
    for (provided, value, missing) in [
        ("foundation:assignee", PO, "foundation:hasStatus"),
        (
            "foundation:hasStatus",
            "foundation:InProgress",
            "foundation:assignee",
        ),
    ] {
        let invalid = write(
            &mut conn,
            "assert_individual",
            json!({
                "class_iri":"foundation:Task","label":"Incomplete task","properties":[{"property_iri":provided,"values":[value]}]
            }),
        );
        assert!(
            !invalid.success
                && invalid
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains(missing),
            "{invalid:?}"
        );
    }
    // A schema change alone cannot prove rollback to the durable dispatch guard.
    let same = send(&mut conn, "test:user");
    assert!(!same.success && same.result.unwrap()["recovery"] == "stop");
    assert_eq!(task_count(&conn), baseline + 1);
    assert!(click(&conn, "first-click").is_none());
    assert!(!manual(&mut conn, &original).success);
    let grant = click(&conn, "after-schema-change").unwrap();
    let first = manual(&mut conn, &grant);
    assert!(first.success, "{first:?}");
    assert_provider_pair("manual_retry", &args, &first);
    let result = first.result.unwrap();
    let task = result["results"][0]["iri"].as_str().unwrap();
    assert!(get_iri_property(&conn, task, "foundation:taskObjective")
        .unwrap()
        .is_none());
    assert_eq!(
        get_iri_property(&conn, task, "foundation:assignee")
            .unwrap()
            .as_deref(),
        Some(PO)
    );
    drop(conn);
    let mut conn = open();
    // Simulate a lost response. Both stale manual authority and recovery
    // must reconcile the very same task, with no second creation.
    let stored = focus::load(&conn, CONV).unwrap();
    let evidence = serde_json::to_value(stored.dispatch_attempts.values().next().unwrap()).unwrap();
    assert_eq!(evidence["outcome"], json!({"kind":"committed","task":task}));
    assert!(click(&conn, "new-id").is_none());
    assert_eq!(
        manual(&mut conn, &grant).result.unwrap()["results"][0]["iri"],
        task
    );
    let reused = send(&mut conn, "test:user").result.unwrap();
    assert_eq!(reused["results"][0]["iri"], task);
    assert_eq!(reused["results"][0]["reused"], true);
    assert_eq!(task_count(&conn), baseline + 2);
    let state = focus::load(&conn, CONV).unwrap();
    assert_eq!(state.delegation_requests.len(), 1);
    assert_eq!(state.delegation_origins[task].user_message, "test:user");
    let executor = DbExecutor::new_in_memory(conn);
    let receipt = || {
        create_delegated_result_message(
            &executor,
            CONV,
            task,
            7,
            "foundation:Completed",
            "Resultado",
        )
    };
    assert!(receipt().await.unwrap().is_some());
    assert!(receipt().await.unwrap().is_none());
}

// @solution foundation:Solution_1798563845143
// Check both sides of the actual dispatch above through each provider boundary.
fn assert_provider_pair(id: &str, args: &Value, result: &ToolResult) {
    use crate::ai::{local, openai_responses::OpenAIResponsesProvider, providers, GenerateRequest};
    use crate::commands::{
        chat::message_to_api_format,
        chat_storage::{AIConversationMessage, ContentBlock},
    };
    let message = |role: &str, block| {
        message_to_api_format(&AIConversationMessage {
            iri: format!("test:{role}"),
            role: role.into(),
            content: vec![block],
            timestamp: 0,
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
            tool_result_refs: vec![],
        })
    };
    let raw = serde_json::to_string(result).unwrap();
    let req = GenerateRequest {
        messages: vec![
            message(
                "assistant",
                ContentBlock::ToolUse {
                    id: id.into(),
                    name: "delegate_task".into(),
                    input: args.clone(),
                    reason: Some("Delegar plano".into()),
                },
            ),
            message(
                "user",
                ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content: raw.clone(),
                    is_error: Some(!result.success),
                    duration_ms: None,
                },
            ),
        ],
        max_tokens: Some(512),
        temperature: None,
        system: None,
        blackboard_context: None,
        tools: Some(vec![definition()]),
        supports_web_tools: false,
        thinking: None,
        tool_choice: None,
    };
    let local_reply = local::extract_text_content(&req.messages[1].content);
    assert!(local_reply.contains(&raw));
    assert_eq!(local_reply.starts_with("[error:"), !result.success);
    let openai = OpenAIResponsesProvider::new(String::new(), "fixture".into(), 1)
        .request_body(&req)
        .unwrap();
    assert_eq!(openai["stream"], true);
    assert_eq!(openai["input"][0]["call_id"], id);
    assert_eq!(openai["input"][1]["call_id"], id);
    assert_eq!(openai["input"][1]["output"], raw);
    let claude: Value =
        serde_json::from_str(&providers::procedural_fixture_request(req.clone(), true)).unwrap();
    let router: Value =
        serde_json::from_str(&providers::procedural_fixture_request(req, false)).unwrap();
    assert_eq!(claude["messages"][0]["content"][0]["id"], id);
    assert_eq!(claude["messages"][1]["content"][0]["tool_use_id"], id);
    assert_eq!(claude["messages"][1]["content"][0]["content"], raw);
    assert_eq!(router[0]["tool_calls"][0]["id"], id);
    assert_eq!(router[1]["tool_call_id"], id);
    assert_eq!(router[1]["content"], raw);
}
