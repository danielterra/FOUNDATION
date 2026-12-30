use super::{execute_tool, ToolCall, ToolResult};
use crate::eavto::{test_helpers::setup_test_db, Connection, Object, Triple};
use crate::owl::{self, aggregation, formula, query_property, Class, ClassType, Property};
use serde_json::{json, Value};

fn define(conn: &mut Connection, operations: Value) -> ToolResult {
    execute_tool(
        conn,
        &ToolCall {
            name: "define_property".into(),
            arguments: json!({ "operations": operations }),
        },
        None,
        None,
    )
}

fn link(subject: &str, property: &str, target: &str) -> Triple {
    Triple::new(subject, property, Object::Iri(target.into()))
}

fn literal(subject: &str, property: &str, value: &str, datatype: &str) -> Triple {
    Triple::new(
        subject,
        property,
        Object::Literal {
            value: value.into(),
            datatype: Some(datatype.into()),
            language: None,
        },
    )
}

fn save_number(conn: &mut Connection, subject: &str, property: &str, value: &str) {
    let fact = literal(subject, property, value, "xsd:decimal");
    owl::assert_raw_triples_with_tx(conn, &[fact], "test").unwrap();
}

// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381142
#[test]
fn separate_query_and_sum_isolate_counterparties_currencies_and_one_payment() {
    let mut conn = setup_test_db();
    for class in [
        "test:Party",
        "test:Balance",
        "test:Obligation",
        "test:Payment",
    ] {
        Class::new(class)
            .assert(
                &mut conn,
                ClassType::OwlClass,
                class,
                "https://example.invalid/icon.svg",
                None,
                "test",
            )
            .unwrap();
    }
    let query = json!({
        "targetClass": "test:Obligation",
        "filters": [
            {"propertyIri":"test:debtor","operator":"eq","value":"{{self.test:debtor}}"},
            {"propertyIri":"test:creditor","operator":"eq","value":"{{self.test:creditor}}"},
            {"propertyIri":"test:currency","operator":"eq","value":"{{self.test:currency}}"}
        ]
    })
    .to_string();
    let sum = "SOMA({{test:matches}}.test:outstanding)";
    let common = ["test:Balance", "test:Obligation"];
    let result = define(
        &mut conn,
        json!([
            {"iri":"test:debtor","label":"Debtor","property_type":"object","domains":common,"range":"test:Party"},
            {"iri":"test:creditor","label":"Creditor","property_type":"object","domains":common,"range":"test:Party"},
            {"iri":"test:currency","label":"Currency","property_type":"datatype","domains":common,"range":"xsd:string"},
            {"iri":"test:amount","label":"Amount","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Obligation","test:Payment"]},
            {"iri":"test:settles","label":"Settles","property_type":"object","range":"test:Obligation",
             "domains":["test:Payment"]},
            {"iri":"test:paid","label":"Paid","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Obligation"],"aggregation":"SOMA({{test:settles}}.test:amount)"},
            {"iri":"test:outstanding","label":"Outstanding","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Obligation"],"formula":"{{test:amount}} - {{test:paid}}"},
            {"iri":"test:matches","label":"Matches","property_type":"object","range":"test:Obligation",
             "domains":["test:Balance"],"query_config":query},
            {"iri":"test:total","label":"Total","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Balance"],"aggregation":sum}
        ]),
    );
    assert!(result.success, "{:?}", result.error);
    let invalid = define(
        &mut conn,
        json!([{
            "iri":"test:mixed","label":"Mixed","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
            "domains":["test:Balance"],"query_config":query,"aggregation":sum
        }]),
    );
    assert!(!invalid.success);
    assert!(invalid.error.unwrap().contains("same property"));
    assert!(Property::get(&conn, "test:mixed").unwrap().is_none());

    let stored = Property::get(&conn, "test:matches").unwrap().unwrap();
    let config = query_property::parse_query_config(&stored.query_config.unwrap()).unwrap();
    let obligations = [
        ("test:o1", "test:a", "test:b", "USD", "100"),
        ("test:o2", "test:a", "test:b", "USD", "20"),
        ("test:o3", "test:b", "test:a", "USD", "31"),
        ("test:o4", "test:a", "test:b", "EUR", "41"),
        ("test:o5", "test:b", "test:a", "EUR", "51"),
        ("test:other", "test:a", "test:c", "USD", "900"),
    ];
    let mut facts = ["test:a", "test:b", "test:c"]
        .map(|party| link(party, "rdf:type", "test:Party"))
        .to_vec();
    for (id, debtor, creditor, currency, amount) in obligations {
        facts.extend([
            link(id, "rdf:type", "test:Obligation"),
            link(id, "test:debtor", debtor),
            link(id, "test:creditor", creditor),
            literal(id, "test:currency", currency, "xsd:string"),
            literal(id, "test:amount", amount, "xsd:decimal"),
        ]);
    }
    owl::assert_raw_triples_with_tx(&mut conn, &facts, "test").unwrap();

    // Run the worker evaluators synchronously. Reapply the same payment IRI on pass three.
    for (pass, usd_total) in ["120", "95", "95"].into_iter().enumerate() {
        if pass > 0 {
            let payment = [
                link("test:p1", "rdf:type", "test:Payment"),
                link("test:p1", "test:settles", "test:o1"),
                literal("test:p1", "test:amount", "25", "xsd:decimal"),
            ];
            owl::assert_raw_triples_with_tx(&mut conn, &payment, "test").unwrap();
        }
        for (id, ..) in obligations {
            let paid =
                aggregation::evaluate_aggregation_for_instance(&conn, id, "test:paid").unwrap();
            save_number(&mut conn, id, "test:paid", &paid);
            let due =
                formula::evaluate_formula_for_instance_raw(&conn, id, "test:outstanding").unwrap();
            save_number(&mut conn, id, "test:outstanding", &due);
        }
        for (id, debtor, creditor, currency, members, expected) in [
            (
                "test:abUsd",
                "test:a",
                "test:b",
                "USD",
                vec!["test:o1", "test:o2"],
                usd_total,
            ),
            (
                "test:baUsd",
                "test:b",
                "test:a",
                "USD",
                vec!["test:o3"],
                "31",
            ),
            (
                "test:abEur",
                "test:a",
                "test:b",
                "EUR",
                vec!["test:o4"],
                "41",
            ),
            (
                "test:baEur",
                "test:b",
                "test:a",
                "EUR",
                vec!["test:o5"],
                "51",
            ),
        ] {
            if pass == 0 {
                let owner = [
                    link(id, "rdf:type", "test:Balance"),
                    link(id, "test:debtor", debtor),
                    link(id, "test:creditor", creditor),
                    literal(id, "test:currency", currency, "xsd:string"),
                ];
                owl::assert_raw_triples_with_tx(&mut conn, &owner, "test").unwrap();
            }
            let matches = query_property::evaluate_query(&conn, id, &config).unwrap();
            let links: Vec<_> = matches
                .iter()
                .map(|m| link(id, "test:matches", m))
                .collect();
            owl::assert_raw_triples_with_tx(&mut conn, &links, "test").unwrap();
            let mut refs = owl::get_all_iri_properties(&conn, id, "test:matches").unwrap();
            refs.sort();
            assert_eq!(refs, members, "{id}, pass {pass}");
            let total =
                aggregation::evaluate_aggregation_for_instance(&conn, id, "test:total").unwrap();
            save_number(&mut conn, id, "test:total", &total);
            assert_eq!(
                owl::get_all_property_values(&conn, id, "test:total").unwrap(),
                [expected],
                "{id}, pass {pass}"
            );
        }
    }
}

// @ac foundation:AcceptanceCriterion_1798643381157
#[tokio::test]
async fn task_loop_checks_one_rejection_then_executes_an_alternative_or_records_the_blocker() {
    use crate::ai::{
        openai_responses::OpenAIResponsesProvider, tool_scope::Scope, AiProvider, ChatMessage,
        GenerateOnce, GenerateRequest, GenerateResponse, ToolCall as Call,
    };
    use crate::commands::chat::task_return::evidence::Observer;
    use crate::process_automation::{task_manager::execution_instructions, tool_loop};
    use std::sync::Mutex;

    // Drive the same dispatcher as the task executor. Serialize every model
    // request through the Responses adapter, without contacting a provider.
    struct Script {
        wire: OpenAIResponsesProvider,
        calls: Mutex<std::collections::VecDeque<Call>>,
        requests: Mutex<Vec<Value>>,
    }
    impl GenerateOnce for Script {
        async fn generate_once(&self, req: GenerateRequest) -> Result<GenerateResponse, String> {
            self.requests
                .lock()
                .unwrap()
                .push(self.wire.request_body(&req)?);
            let call = self.calls.lock().unwrap().pop_front();
            Ok(GenerateResponse {
                content: String::new(),
                stop_reason: Some(if call.is_some() { "tool_calls" } else { "stop" }.into()),
                tool_calls: call.into_iter().collect(),
                thinking_blocks: vec![],
                usage: None,
                model_used: None,
            })
        }
    }
    const TASK: &str = "test:assignment";
    let call = |id: &str, name: &str, input: Value| Call {
        id: id.into(),
        name: name.into(),
        input,
    };
    let reject = |id: &str, reason: &str| {
        call(
            id,
            "replace_property_values",
            json!({"operations":[
                {"iri":TASK,"property_iri":"foundation:result","values":[reason]},
                {"iri":TASK,"property_iri":"foundation:hasStatus","values":["foundation:Rejected"]}
            ]}),
        )
    };
    let provider = || OpenAIResponsesProvider::new("fixture".into(), "gpt-4o".into(), 5);
    let diagnosis =
        "Class verified. No schema write permission. Request an authorized schema change.";
    for (writable, split) in [(true, false), (true, true), (false, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task.db");
        let mut db = crate::eavto::connection::initialize_db_with_emit_deferred(
            &path,
            None::<fn(&str, Value)>,
        )
        .unwrap();
        owl::assert_raw_triples_with_tx(
            &mut db,
            &[
                link(TASK, "rdf:type", "foundation:Task"),
                link(TASK, "foundation:hasStatus", "foundation:InProgress"),
                link("test:Order", "rdf:type", "owl:Class"),
                link("test:Line", "rdf:type", "owl:Class"),
            ],
            "fixture",
        )
        .unwrap();
        let ex = owl::DbExecutor::new(db, path);
        let mut allowed = vec![
            "describe_class".into(),
            "describe_property".into(),
            "replace_property_values".into(),
        ];
        let mut calls = std::collections::VecDeque::from([
            call("inspect", "describe_class", json!({"iris":["test:Order"]})),
            if split {
                call(
                    "early",
                    "replace_property_values",
                    json!({"operations":[
                        {"iri":TASK,"property_iri":"foundation:result","values":["Cannot group."]}
                    ]}),
                )
            } else {
                reject("early", "Ask this same specialist to try.")
            },
            call("check", "describe_class", json!({"iris":["test:Line"]})),
        ]);
        if split {
            calls.push_front(call("wrong", "describe_property", json!({"operations":[]})));
        }
        if writable {
            allowed.push("define_property".into());
            calls.push_back(call("implement","define_property",json!({"operations":[
                {"iri":"test:amount","label":"Value","property_type":"datatype","domains":["test:Line"],"range":"xsd:decimal","unit":"unit:UNITLESS"},
                {"iri":"test:items","label":"Items","property_type":"object","domains":["test:Order"],"range":"test:Line","query_config":json!({"targetClass":"test:Line","filters":[]}).to_string()},
                {"iri":"test:sum","label":"Sum","property_type":"datatype","domains":["test:Order"],"range":"xsd:decimal","unit":"unit:UNITLESS","aggregation":"SOMA({{test:items}}.test:amount)"}
            ]})));
            calls.push_back(call(
                "verify",
                "describe_property",
                json!({"operations":[{"iri":"test:items"},{"iri":"test:sum"}]}),
            ));
        } else if split {
            calls.push_back(call("bare", "replace_property_values",
                json!({"operations":[{"iri":TASK,"property_iri":"foundation:result","values":[diagnosis]}]})));
        } else {
            calls.push_back(reject("terminal", diagnosis));
        }
        let model = Script {
            wire: provider(),
            calls: Mutex::new(calls),
            requests: Mutex::new(vec![]),
        };
        let scope = Scope::from_names(true, allowed);
        let (mut tools, controls) =
            super::control_modeling::task_catalog(&scope, TASK, "test:specialist");
        for tool in &mut tools {
            crate::commands::chat::loop_tools::inject_reason_into_schema(&mut tool.input_schema);
        }
        let role = if writable { "Ontologist" } else { "Reader" };
        let prompt = execution_instructions(role, TASK, &scope);
        let config = tool_loop::ToolLoopConfig {
            tools,
            control_modeling: controls,
            task_effects: Some(Observer::new(TASK)),
            task_search_recovery_hint: true,
            compaction_threshold: 0.0,
            max_iterations: 8,
            ..Default::default()
        };
        let output = tool_loop::run_with_generator(
            &ex,
            None,
            &AiProvider::OpenAIResponses(provider()),
            &model,
            vec![ChatMessage::text("user", prompt)],
            config,
        )
        .await
        .unwrap();
        let requests = model.requests.lock().unwrap();
        let first = &requests[0];
        assert!(first["input"][0]["content"]
            .as_str()
            .unwrap()
            .contains(role));
        let definition = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "define_property");
        assert_eq!(definition.is_some(), writable);
        if let Some(d) = definition {
            assert!(d["parameters"]
                .to_string()
                .contains("SOMA({{ex:items}}.ex:amount)"));
        }
        let outputs = requests.last().unwrap()["input"].as_array().unwrap();
        let result = |id: &str| {
            outputs
                .iter()
                .find(|o| o["type"] == "function_call_output" && o["call_id"] == id)
                .unwrap()["output"]
                .to_string()
        };
        assert!(result("early").contains("No report or status was saved"));
        if writable {
            assert!(
                result("verify").contains("SOMA"),
                "{} {}",
                result("implement"),
                result("verify")
            );
        } else if split {
            let last = serde_json::to_value(&output.messages.last().unwrap().content).unwrap();
            assert!(last.to_string().contains("No report saved"));
        } else {
            assert!(!result("terminal").contains("Review remaining gaps"));
            assert!(
                result("terminal").contains("test:assignment"),
                "{}",
                result("terminal")
            );
        }
        drop(requests);
        ex.read(move |db| {
            let status = owl::get_iri_property(db, TASK, "foundation:hasStatus")
                .unwrap()
                .unwrap();
            let report = owl::get_literal_property(db, TASK, "foundation:result").unwrap();
            assert_eq!(Property::get(db, "test:sum").unwrap().is_some(), writable);
            if writable || split {
                assert_eq!(status, "foundation:InProgress");
                assert_eq!(report, None);
            } else {
                assert_eq!(status, "foundation:Rejected");
                assert_eq!(report.as_deref(), Some(diagnosis));
            }
            Ok(String::new())
        })
        .await
        .unwrap();
    }
}
