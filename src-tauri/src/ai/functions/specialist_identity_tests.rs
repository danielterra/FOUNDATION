use super::{execute_tool, ToolCall, ToolResult};
use crate::eavto::{test_helpers::setup_test_db, Connection};
use crate::owl::{self, Class, ClassType};
use serde_json::{json, Value};

fn call(conn: &mut Connection, name: &str, arguments: Value) -> ToolResult {
    execute_tool(
        conn,
        &ToolCall {
            name: name.into(),
            arguments,
        },
        None,
        None,
    )
}

#[test]
fn company_satisfies_agent_capacity_and_bad_currency_rolls_back_the_entire_batch() {
    let mut conn = setup_test_db();
    for (class, parent) in [
        ("test:AgentCapacity", None),
        ("test:Organization", Some("test:AgentCapacity")),
        ("test:Company", Some("test:Organization")),
        ("test:Currency", None),
        ("test:Obligation", None),
    ] {
        Class::new(class)
            .assert(
                &mut conn,
                ClassType::OwlClass,
                class,
                "https://example.invalid/icon.svg",
                parent,
                "test",
            )
            .unwrap();
    }
    let schema = call(
        &mut conn,
        "define_property",
        json!({"operations":[
            {"iri":"test:creditor","label":"Creditor","property_type":"object",
             "domains":["test:Obligation"],"range":"test:AgentCapacity"},
            {"iri":"test:currency","label":"Currency","property_type":"object",
             "domains":["test:Obligation"],"range":"test:Currency"}
        ]}),
    );
    assert!(schema.success, "{:?}", schema.error);
    let created = call(
        &mut conn,
        "assert_individual",
        json!({"operations":[
            {"class_iri":"test:Company","label":"Synthetic company"},
            {"class_iri":"test:Currency","label":"Synthetic currency"}
        ]}),
    );
    assert!(created.success, "{:?}", created.error);
    let ids = created.result.unwrap();
    let company = ids["results"][0]["iri"].as_str().unwrap();
    let currency = ids["results"][1]["iri"].as_str().unwrap();
    assert_eq!(
        owl::get_all_iri_properties(&conn, company, "rdf:type").unwrap(),
        ["test:Company"]
    );

    let row = |label: &str, creditor: &str, unit: &str| {
        json!({
            "class_iri":"test:Obligation", "label":label,
            "properties":[
                {"property_iri":"test:creditor","values":[creditor]},
                {"property_iri":"test:currency","values":[unit]}
            ]
        })
    };
    // A real IRI of an unrelated type must still fail the declared range.
    let before = owl::current_snapshot_tx(&conn).unwrap();
    let wrong = call(
        &mut conn,
        "assert_individual",
        json!({"operations":[row("Wrong", currency, currency)]}),
    );
    assert!(!wrong.success);
    let error = wrong.error.unwrap();
    assert!(
        error.contains("test:AgentCapacity") && error.contains("test:creditor"),
        "{error}"
    );
    assert_eq!(owl::current_snapshot_tx(&conn).unwrap(), before);

    // The first operation must accept the two-hop subtype before the second fails.
    let batch = |unit: &str| {
        json!({"operations":[
            row("First", company, currency), row("Second", company, unit)
        ]})
    };
    let failed = call(
        &mut conn,
        "assert_individual",
        batch("test:missingCurrency"),
    );
    assert!(!failed.success);
    let error = failed.error.unwrap();
    assert!(
        error.contains("Operation 1 failed")
            && error.contains("test:missingCurrency")
            && error.contains("does not exist"),
        "{error}"
    );
    assert_eq!(owl::current_snapshot_tx(&conn).unwrap(), before);
    let obligations = |db: &Connection| {
        owl::find_entities_with_property(db, "rdf:type", "test:Obligation").unwrap()
    };
    assert!(obligations(&conn).is_empty());

    let lookup = call(&mut conn, "describe_individual", json!({"iris":[currency]}));
    assert!(lookup.success, "{:?}", lookup.error);
    let result = lookup.result.unwrap();
    let verified = &result["individuals"][0];
    assert_eq!(verified["types"][0]["iri"], "test:Currency");
    let corrected = call(
        &mut conn,
        "assert_individual",
        batch(verified["iri"].as_str().unwrap()),
    );
    assert!(corrected.success, "{:?}", corrected.error);
    let committed = corrected.result.unwrap();
    let rows = committed["results"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0]["iri"], rows[1]["iri"]);
    let persisted = obligations(&conn);
    assert_eq!(persisted.len(), 2);
    for row in rows {
        let id = row["iri"].as_str().unwrap();
        assert!(persisted.iter().any(|iri| iri == id));
        assert_eq!(
            owl::get_all_iri_properties(&conn, id, "test:creditor").unwrap(),
            [company]
        );
        assert_eq!(
            owl::get_all_iri_properties(&conn, id, "test:currency").unwrap(),
            [currency]
        );
    }
}
