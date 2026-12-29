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
    assert!(focus::load(&conn, CONV)
        .unwrap()
        .delegation_requests
        .is_empty());
    assert_eq!(task_count(&conn), baseline + 1);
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
    let fresh = Triple::new(
        "test:fresh",
        "foundation:partOfConversation",
        Object::Iri(CONV.into()),
    );
    crate::owl::assert_raw_triples_with_tx(&mut conn, &[fresh], "test").unwrap();
    let first = send(&mut conn, "test:fresh");
    assert!(first.success, "{first:?}");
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
    let reused = send(&mut conn, "test:fresh").result.unwrap();
    assert_eq!(reused["results"][0]["iri"], task);
    assert_eq!(reused["results"][0]["reused"], true);
    assert_eq!(task_count(&conn), baseline + 2);
    let state = focus::load(&conn, CONV).unwrap();
    assert_eq!(state.delegation_requests.len(), 1);
    assert_eq!(state.delegation_origins[task].user_message, "test:fresh");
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
