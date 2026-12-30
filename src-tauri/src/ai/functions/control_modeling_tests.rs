use super::*;
use crate::owl::{Object, Property, Triple};
const AGENT: &str = "test:automation-designer";
const TASK: &str = "test:author";
const CONTROL: &str = "foundation:ExampleRunControl";

fn iri(s: &str) -> Object {
    Object::Iri(s.into())
}
fn lit(s: &str) -> Object {
    Object::Literal {
        value: s.into(),
        datatype: Some("xsd:string".into()),
        language: None,
    }
}
fn add(db: &mut Connection, data: &[Triple]) {
    owl::assert_raw_triples_with_tx(db, data, "test").unwrap();
}
fn fixture() -> (tempfile::TempDir, Connection, TaskControls) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control.db");
    let mut db =
        crate::eavto::connection::initialize_db_with_emit_deferred(&path, None::<fn(&str, Value)>)
            .unwrap();
    assert!(
        Class::exists(&db, ROOT),
        "Control root is required in the distributed ontology"
    );
    add(
        &mut db,
        &[
            Triple::new(AGENT, "rdf:type", iri("foundation:SoftwareAgent")),
            Triple::new(
                AGENT,
                "foundation:hasStatus",
                iri(super::super::delegation::ACTIVE_AGENT),
            ),
            Triple::new(AGENT, "foundation:restrictTools", Object::Boolean(true)),
            Triple::new(TASK, "rdf:type", iri("foundation:Task")),
            Triple::new(TASK, "foundation:assignee", iri(AGENT)),
            Triple::new(TASK, "foundation:hasStatus", iri("foundation:InProgress")),
            Triple::new("foundation:ExistingControl", "rdf:type", iri("owl:Class")),
            Triple::new("foundation:ExistingControl", "rdfs:subClassOf", iri(ROOT)),
            Triple::new(
                "test:setting",
                "rdf:type",
                iri("foundation:SoftwareSetting"),
            ),
            Triple::new(
                "test:setting",
                "foundation:settingKey",
                lit(&format!("automationControlModeling:{AGENT}")),
            ),
            Triple::new("test:setting", "foundation:settingValue", lit(ROOT)),
            Triple::new(
                "test:setting",
                "foundation:hasStatus",
                iri("foundation:Completed"),
            ),
        ],
    );
    assert!(!load_scope(&db, AGENT).unwrap().task_allows("define_class"));
    let mut grants = Vec::new();
    for name in ["define_class", "define_property", "describe_class"] {
        let tool = format!("test:{name}");
        grants.extend([
            Triple::new(AGENT, "foundation:allowedTools", iri(&tool)),
            Triple::new(&tool, "rdf:type", iri("foundation:MCPTool")),
            Triple::new(&tool, "foundation:functionName", lit(name)),
        ]);
    }
    add(&mut db, &grants);
    let scope = load_scope(&db, AGENT).unwrap();
    let (_, controls) = task_catalog(&scope, TASK, AGENT);
    (dir, db, controls.unwrap())
}

fn class(iri: &str) -> Value {
    json!({"iri":iri,"label":"Test run","icon":"bolt","super_classes":[ROOT]})
}
fn fact(domain: &str) -> Value {
    json!({"iri":"foundation:exampleRunOk","label":"Run succeeded","property_type":"datatype","range":"xsd:boolean","domains":[domain]})
}
fn run(scope: &TaskControls, db: &mut Connection, name: &str, operations: Value) -> ToolResult {
    let call = ToolCall {
        name: name.into(),
        arguments: json!({"operations":operations,"reason":"Control for test workflow"}),
    };
    assert!(scope.handles(name));
    scope.execute(db, &call, None)
}
fn create(scope: &TaskControls, db: &mut Connection) {
    let r = run(scope, db, "define_class", json!([class(CONTROL)]));
    assert!(r.success, "{r:?}");
    assert!(only_iri(db, CONTROL, "rdfs:subClassOf", ROOT));
}

#[test]
fn narrower_catalog_only_for_assigned_tasks() {
    let (_dir, mut db, _) = fixture();
    let scope = load_scope(&db, AGENT).unwrap();
    assert!(scope.allows("describe_class"));
    assert!(!scope.chat_allows("define_class"));
    assert!(!scope.intersect(&Scope::legacy()).allows("define_property"));
    let (mut tools, _) = task_catalog(&scope, TASK, AGENT);
    assert_eq!(tools.len(), 3);
    for t in &mut tools {
        crate::commands::chat::loop_tools::inject_reason_into_schema(&mut t.input_schema);
    }
    for name in ["define_class", "define_property"] {
        let def = tools.iter().find(|t| t.name == name).unwrap();
        let item = &def.input_schema["properties"]["operations"]["items"];
        assert!(fields(name)
            .unwrap()
            .iter()
            .all(|k| item["required"].as_array().unwrap().contains(&json!(k))));
        assert_eq!(item["additionalProperties"], false);
        assert!(item["properties"].get("new_iri").is_none());
        assert!(item["properties"].get("default_value").is_none());
        assert!(item["properties"].get("clear_default").is_none());
        assert!(fields(name)
            .unwrap()
            .iter()
            .all(|k| item["properties"].get(*k).is_some()));
    }
    add(
        &mut db,
        &[Triple::new(
            "test:other",
            "foundation:allowedTools",
            iri("test:define_class"),
        )],
    );
    let other = load_scope(&db, "test:other").unwrap();
    assert!(other.allows("define_class"));
    assert!(task_catalog(&other, TASK, "test:other").1.is_none());
}

#[test]
fn control_and_atomic_scalar_and_object_facts_use_standard_handlers() {
    let (_dir, mut db, scope) = fixture();
    create(&scope, &mut db);
    let r = run(
        &scope,
        &mut db,
        "define_property",
        json!([fact(CONTROL),{"iri":"foundation:exampleRunOutput","label":"Output","property_type":"object","range":"foundation:ExistingControl","domains":[CONTROL]}]),
    );
    assert!(r.success, "{r:?}");
    assert_eq!(
        Property::get(&db, "foundation:exampleRunOk")
            .unwrap()
            .unwrap()
            .ranges,
        ["xsd:boolean"]
    );
    assert!(only_iri(
        &db,
        "foundation:exampleRunOutput",
        "rdfs:domain",
        CONTROL
    ));
    assert!(!run(&scope, &mut db, "define_property", json!([fact(CONTROL)])).success);
}

#[test]
fn unrelated_schema_is_denied_and_the_whole_batch_rolls_back() {
    let (_dir, mut db, scope) = fixture();
    let mut unrelated = class("foundation:UnrelatedExample");
    unrelated["super_classes"] = json!(["owl:Thing"]);
    let r = run(
        &scope,
        &mut db,
        "define_class",
        json!([class(CONTROL), unrelated]),
    );
    assert!(!r.success);
    assert!(!Class::exists(&db, CONTROL));
    assert!(!Class::exists(&db, "foundation:UnrelatedExample"));
    assert!(scope.created.lock().unwrap().is_empty());
    for invalid in [
        class("foundation:ExistingControl"),
        class(ROOT),
        class("owl:Bad"),
    ] {
        assert!(!run(&scope, &mut db, "define_class", json!([invalid])).success);
    }
    let mut rename = class(CONTROL);
    rename["new_iri"] = json!("foundation:Unrelated");
    assert!(!run(&scope, &mut db, "define_class", json!([rename])).success);
    create(&scope, &mut db);
    assert!(!run(&scope, &mut db, "define_class", json!([class(CONTROL)])).success);
}

#[test]
fn domain_must_be_owned_by_this_execution_and_still_unlocked() {
    let (_dir, mut db, scope) = fixture();
    create(&scope, &mut db);
    for domain in [ROOT, "foundation:ExistingControl", "foundation:Person"] {
        assert!(!run(&scope, &mut db, "define_property", json!([fact(domain)])).success);
    }
    let mut payload = fact(CONTROL);
    for (key, value) in [
        ("domains", json!([CONTROL, ROOT])),
        ("range", json!("rdf:JSON")),
        ("formula", json!("x")),
        ("default_value", json!(false)),
        ("clear_default", json!(true)),
    ] {
        payload[key] = value;
        assert!(!run(&scope, &mut db, "define_property", json!([payload])).success);
        payload = fact(CONTROL);
    }
    let (_, next) = task_catalog(&load_scope(&db, AGENT).unwrap(), TASK, AGENT);
    assert!(
        !run(
            &next.unwrap(),
            &mut db,
            "define_property",
            json!([fact(CONTROL)])
        )
        .success
    );
    add(
        &mut db,
        &[Triple::new(
            CONTROL,
            "foundation:isSystemLocked",
            Object::Boolean(true),
        )],
    );
    assert!(!run(&scope, &mut db, "define_property", json!([fact(CONTROL)])).success);
    assert!(Property::get(&db, "foundation:exampleRunOk")
        .unwrap()
        .is_none());
}

#[test]
fn rechecks_assignment_status_and_policy_before_writing() {
    for (subject, field, value) in [
        (AGENT, "foundation:hasStatus", "foundation:Pending"),
        (AGENT, "foundation:allowedTools", "test:describe_class"),
        (TASK, "foundation:assignee", "test:other"),
        (TASK, "foundation:hasStatus", "foundation:Completed"),
        ("test:setting", "foundation:hasStatus", "foundation:Pending"),
    ] {
        let (_dir, mut db, scope) = fixture();
        add(&mut db, &[Triple::new(subject, field, iri(value))]);
        assert!(!run(&scope, &mut db, "define_class", json!([class(CONTROL)])).success);
        assert!(!Class::exists(&db, CONTROL));
    }
}

#[test]
fn removing_scope_does_not_turn_control_grants_into_general_modeling() {
    let (_dir, mut db, scope) = fixture();
    add(
        &mut db,
        &[Triple::new(
            "test:setting",
            "foundation:settingKey",
            lit("rotated"),
        )],
    );
    assert!(load_scope(&db, AGENT).is_err());
    assert!(!run(&scope, &mut db, "define_class", json!([class(CONTROL)])).success);
    assert!(!Class::exists(&db, CONTROL));
}
