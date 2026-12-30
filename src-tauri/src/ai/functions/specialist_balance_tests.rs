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
        "test:Currency",
        "test:Status",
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
    let open = |debtor: &str, creditor: &str| {
        json!({
            "targetClass": "test:Obligation",
            "filters": [
                {"propertyIri":"test:debtor","operator":"eq","value":debtor},
                {"propertyIri":"test:creditor","operator":"eq","value":creditor},
                {"propertyIri":"test:currency","operator":"eq","value":"{{self.test:currency}}"},
                {"propertyIri":"test:status","operator":"eq","value":"test:open"}
            ]
        })
        .to_string()
    };
    let party = "{{self.test:party}}";
    let peer = "{{self.test:peer}}";
    let payable_sum = "SOMA({{test:payables}}.test:outstanding)";
    // Apply the exact review template with the confirmed synthetic names.
    // This catches incompatible query_config encoding, filters or order of definitions.
    let mut recipe = super::specialist_review::grouped_measure_example().to_string();
    for (from, to) in [
        ("ex:owner", "test:party"),
        ("ex:peer", "test:peer"),
        ("ex:unit", "test:currency"),
        ("ex:from", "test:debtor"),
        ("ex:total", "test:toPay"),
        ("ex:to", "test:creditor"),
        ("ex:state", "test:status"),
        ("ex:active", "test:open"),
        ("ex:Item", "test:Obligation"),
        ("ex:Group", "test:Balance"),
        ("ex:items", "test:payables"),
        ("ex:measure", "test:outstanding"),
    ] {
        recipe = recipe.replace(from, to);
    }
    let adapted: Value = serde_json::from_str(&recipe).unwrap();
    let adapted = &adapted["operations"];
    assert_eq!(adapted[0]["query_config"], open(party, peer));
    assert_eq!(adapted[1]["aggregation"], payable_sum);
    let result = define(
        &mut conn,
        json!([
            {"iri":"test:party","label":"Party","property_type":"object","domains":["test:Balance"],"range":"test:Party"},
            {"iri":"test:peer","label":"Peer","property_type":"object","domains":["test:Balance"],"range":"test:Party"},
            {"iri":"test:debtor","label":"Debtor","property_type":"object","domains":["test:Obligation"],"range":"test:Party"},
            {"iri":"test:creditor","label":"Creditor","property_type":"object","domains":["test:Obligation"],"range":"test:Party"},
            {"iri":"test:status","label":"Status","property_type":"object","domains":["test:Obligation"],"range":"test:Status"},
            {"iri":"test:currency","label":"Currency","property_type":"object","range":"test:Currency",
             "domains":["test:Balance","test:Obligation"]},
            {"iri":"test:amount","label":"Amount","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Obligation","test:Payment"]},
            {"iri":"test:settles","label":"Settles","property_type":"object","range":"test:Obligation",
             "domains":["test:Payment"]},
            {"iri":"test:paid","label":"Paid","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Obligation"],"aggregation":"SOMA({{test:settles}}.test:amount)"},
            {"iri":"test:outstanding","label":"Outstanding","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Obligation"],"formula":"{{test:amount}} - {{test:paid}}"},
            adapted[0],
            {"iri":"test:receivables","label":"Receivables","property_type":"object","range":"test:Obligation",
             "domains":["test:Balance"],"query_config":open(peer, party)},
            adapted[1],
            {"iri":"test:toReceive","label":"To receive","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Balance"],"aggregation":"SOMA({{test:receivables}}.test:outstanding)"},
            {"iri":"test:net","label":"Net","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
             "domains":["test:Balance"],"formula":"{{test:toReceive}} - {{test:toPay}}"}
        ]),
    );
    assert!(result.success, "{:?}", result.error);
    let invalid = define(
        &mut conn,
        json!([{
            "iri":"test:mixed","label":"Mixed","property_type":"datatype","range":"xsd:decimal","unit":"unit:UNITLESS",
            "domains":["test:Balance"],"query_config":open(party, peer),"aggregation":payable_sum
        }]),
    );
    assert!(!invalid.success);
    assert!(invalid.error.unwrap().contains("same property"));
    assert!(Property::get(&conn, "test:mixed").unwrap().is_none());

    let directions = [
        ("test:payables", "test:toPay"),
        ("test:receivables", "test:toReceive"),
    ]
    .map(|(refs, total)| {
        let stored = Property::get(&conn, refs).unwrap().unwrap();
        let config = query_property::parse_query_config(&stored.query_config.unwrap()).unwrap();
        (refs, total, config)
    });
    let obligations = [
        (
            "test:o1",
            "test:a",
            "test:b",
            "test:USD",
            "100",
            "test:open",
        ),
        ("test:o2", "test:a", "test:b", "test:USD", "20", "test:open"),
        ("test:o3", "test:b", "test:a", "test:USD", "31", "test:open"),
        ("test:o4", "test:a", "test:b", "test:EUR", "41", "test:open"),
        ("test:o5", "test:b", "test:a", "test:EUR", "51", "test:open"),
        (
            "test:o6",
            "test:a",
            "test:c",
            "test:USD",
            "900",
            "test:open",
        ),
        ("test:o7", "test:c", "test:a", "test:USD", "11", "test:open"),
        (
            "test:o8",
            "test:a",
            "test:b",
            "test:USD",
            "88",
            "test:closed",
        ),
        (
            "test:o9",
            "test:b",
            "test:a",
            "test:EUR",
            "99",
            "test:closed",
        ),
    ];
    let mut facts = ["test:a", "test:b", "test:c"]
        .map(|party| link(party, "rdf:type", "test:Party"))
        .to_vec();
    facts.extend(["test:USD", "test:EUR"].map(|id| link(id, "rdf:type", "test:Currency")));
    facts.extend(["test:open", "test:closed"].map(|id| link(id, "rdf:type", "test:Status")));
    for (id, debtor, creditor, currency, amount, status) in obligations {
        facts.extend([
            link(id, "rdf:type", "test:Obligation"),
            link(id, "test:debtor", debtor),
            link(id, "test:creditor", creditor),
            link(id, "test:currency", currency),
            link(id, "test:status", status),
            literal(id, "test:amount", amount, "xsd:decimal"),
        ]);
    }
    for (id, party, peer, currency) in [
        ("test:abUsd", "test:a", "test:b", "test:USD"),
        ("test:abEur", "test:a", "test:b", "test:EUR"),
        ("test:caUsd", "test:c", "test:a", "test:USD"),
    ] {
        facts.extend([
            link(id, "rdf:type", "test:Balance"),
            link(id, "test:party", party),
            link(id, "test:peer", peer),
            link(id, "test:currency", currency),
        ]);
    }
    owl::assert_raw_triples_with_tx(&mut conn, &facts, "test").unwrap();

    // Run the worker evaluators synchronously. Reapply the same payment IRI on pass three.
    for (pass, usd) in [
        ["120", "31", "-89"],
        ["95", "31", "-64"],
        ["95", "31", "-64"],
    ]
    .into_iter()
    .enumerate()
    {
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
        for (id, members, expected) in [
            (
                "test:abUsd",
                [vec!["test:o1", "test:o2"], vec!["test:o3"]],
                usd,
            ),
            (
                "test:abEur",
                [vec!["test:o4"], vec!["test:o5"]],
                ["41", "51", "10"],
            ),
            (
                "test:caUsd",
                [vec!["test:o7"], vec!["test:o6"]],
                ["11", "900", "889"],
            ),
        ] {
            for (&(refs, total, ref config), expected_refs) in directions.iter().zip(members) {
                let matches = query_property::evaluate_query(&conn, id, config).unwrap();
                let links: Vec<_> = matches.iter().map(|m| link(id, refs, m)).collect();
                owl::assert_raw_triples_with_tx(&mut conn, &links, "test").unwrap();
                let mut actual = owl::get_all_iri_properties(&conn, id, refs).unwrap();
                actual.sort();
                assert_eq!(actual, expected_refs, "{id} {refs}, pass {pass}");
                let value =
                    aggregation::evaluate_aggregation_for_instance(&conn, id, total).unwrap();
                save_number(&mut conn, id, total, &value);
            }
            let net = formula::evaluate_formula_for_instance_raw(&conn, id, "test:net").unwrap();
            save_number(&mut conn, id, "test:net", &net);
            for (property, amount) in ["test:toPay", "test:toReceive", "test:net"]
                .into_iter()
                .zip(expected)
            {
                assert_eq!(
                    owl::get_all_property_values(&conn, id, property).unwrap(),
                    [amount],
                    "{id} {property}, pass {pass}"
                );
            }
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
    let provider = || {
        OpenAIResponsesProvider::new("fixture".into(), "gpt-6-luna".into(), 5)
            .with_effort(Some("high".into()))
    };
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
        let prompt = execution_instructions(role, TASK, &scope, false);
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
        assert!(requests
            .iter()
            .all(|r| r["model"] == "gpt-6-luna" && r["reasoning"]["effort"] == "high"));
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
        assert_eq!(result("early").contains("{{self.ex:peer}}"), writable);
        assert!(
            !super::specialist_review::review(&super::get_tool_definitions(), true)
                .contains("ex:Group")
        );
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

// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381142
#[tokio::test]
async fn grouped_sum_needs_coverage_when_one_balance_awaits_an_optional_input() {
    use crate::core_ontology::materialization::{
        append_formula_result_if_fresh, append_formula_waiting_if_fresh,
        formula_materialization_iri,
    };

    const OLD: &str = "test:legacy";
    const NEW: &str = "test:recent";
    const DUE: &str = "test:outstanding";
    const STATE: &str = "foundation:materializationState";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("coverage.db");
    let mut db =
        crate::eavto::connection::initialize_db_with_emit_deferred(&path, None::<fn(&str, Value)>)
            .unwrap();
    let mut facts = vec![
        link("test:group", "rdf:type", "test:Balance"),
        link("test:members", "rdfs:domain", "test:Balance"),
        link("test:group", "test:members", OLD),
        link("test:group", "test:members", NEW),
        link(OLD, "rdf:type", "test:Obligation"),
        link(NEW, "rdf:type", "test:Obligation"),
        literal(OLD, "test:amount", "60", "xsd:decimal"),
        literal(NEW, "test:amount", "45", "xsd:decimal"),
        // An old stored balance has no materialization marker.
        literal(OLD, DUE, "60", "xsd:decimal"),
        link("test:settles", "rdfs:domain", "test:Payment"),
        link("test:p1", "rdf:type", "test:Payment"),
        link("test:p1", "test:settles", NEW),
        literal("test:p1", "test:amount", "15", "xsd:decimal"),
        literal(
            "test:paid",
            "foundation:aggregation",
            "SOMA({{test:settles}}.test:amount)",
            "xsd:string",
        ),
        literal(
            DUE,
            "foundation:formula",
            "{{test:amount}} + {{test:interest}} - {{test:paid}}",
            "xsd:string",
        ),
        literal(
            "test:sum",
            "foundation:aggregation",
            "SOMA({{test:members}}.test:outstanding)",
            "xsd:string",
        ),
    ];
    let inputs = ["test:amount", "test:interest", "test:paid"];
    facts.extend(inputs.map(|p| link(p, "rdfs:range", "xsd:decimal")));
    owl::assert_raw_triples_with_tx(&mut db, &facts, "fixture").unwrap();
    for (item, expected) in [(OLD, "0"), (NEW, "15")] {
        let paid = aggregation::evaluate_aggregation_for_instance(&db, item, "test:paid").unwrap();
        assert_eq!(paid, expected);
        save_number(&mut db, item, "test:paid", &paid);
        let error = formula::evaluate_formula_for_instance_raw(&db, item, DUE).unwrap_err();
        assert!(
            error.contains("Missing value for {{test:interest}}"),
            "{error}"
        );
    }
    let deps = inputs.map(|p| (Some(NEW.to_string()), p.to_string()));
    let executor = owl::DbExecutor::new(db, path);
    append_formula_waiting_if_fresh(
        &executor,
        NEW.into(),
        DUE.into(),
        executor.current_snapshot_tx().await.unwrap(),
        deps.to_vec(),
    )
    .await
    .unwrap();
    let check_group = |conn: &Connection, state: &str, due: Option<&str>, total: &str| {
        let get = |id: &str, p: &str| owl::get_literal_property(conn, id, p).unwrap();
        let mut members = owl::get_all_iri_properties(conn, "test:group", "test:members").unwrap();
        members.sort();
        assert_eq!(members, [OLD, NEW]);
        assert_eq!(get(&formula_materialization_iri(OLD, DUE), STATE), None);
        assert_eq!(get(OLD, "test:interest"), None);
        assert_eq!(get(OLD, DUE).as_deref(), Some("60"));
        assert_eq!(get(NEW, "test:paid").as_deref(), Some("15"));
        assert_eq!(
            get(&formula_materialization_iri(NEW, DUE), STATE).as_deref(),
            Some(state)
        );
        assert_eq!(get(NEW, DUE).as_deref(), due);
        let sum = aggregation::evaluate_aggregation_for_instance(conn, "test:group", "test:sum");
        assert_eq!(sum.unwrap(), total);
    };
    executor
        .read(move |conn| {
            check_group(conn, "awaiting_input", None, "60");
            Ok(())
        })
        .await
        .unwrap();

    // The fixture supplies a known zero only for the recent member.
    let due = executor
        .write(|conn| {
            save_number(conn, NEW, "test:interest", "0");
            formula::evaluate_formula_for_instance_raw(conn, NEW, DUE)
        })
        .await
        .unwrap();
    append_formula_result_if_fresh(
        &executor,
        NEW.into(),
        DUE.into(),
        due,
        "xsd:decimal".into(),
        executor.current_snapshot_tx().await.unwrap(),
        deps.to_vec(),
    )
    .await
    .unwrap();
    executor
        .read(move |conn| {
            // The member balance already includes the single payment.
            check_group(conn, "current", Some("30"), "90");
            Ok(())
        })
        .await
        .unwrap();
}
