// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798559110928
use super::*;
use crate::ai::functions::{execute_agent_read, execute_read_only_tool};
use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
fn link(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(s, p, Object::Iri(o.into()))
}
fn text(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(
        s,
        p,
        Object::Literal {
            value: o.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        },
    )
}
fn fixture(n: usize) -> (Connection, Vec<String>) {
    let mut db = setup_test_db();
    let class = "foundation:SyntheticCase";
    let mut v = vec![
        link(class, "rdf:type", "owl:Class"),
        text(class, "rdfs:label", "Synthetic Case"),
        text(
            class,
            "foundation:aiBehaviorRules",
            "Verify current state before changing a case.",
        ),
        link("foundation:syntheticReference", "rdf:type", "owl:DatatypeProperty"),
        link("foundation:syntheticReference", "rdfs:domain", class),
    ];
    for (i, name) in [
        "Submitted",
        "Review",
        "Interview",
        "Approved",
        "Declined",
        "Withdrawn",
    ]
    .iter()
    .enumerate()
    {
        let id = format!("foundation:Status_10000000000{i}");
        v.extend([
            link(class, "foundation:allowedStatus", &id),
            link(&id, "rdf:type", "foundation:Status"),
            text(&id, "rdfs:label", name),
        ]);
    }
    let mut ids = Vec::new();
    for i in 0..n {
        let id = format!("test:Case_{i:03}");
        v.extend([
            link(&id, "rdf:type", class),
            text(&id, "rdfs:label", &format!("Record {i}")),
            text(
                &id,
                "rdfs:comment",
                &format!(
                    "Item {i} with individual notes for the review period. {}",
                    "details ".repeat(21)
                ),
            ),
            link(
                &id,
                "foundation:hasStatus",
                &format!("foundation:Status_10000000000{}", i % 6),
            ),
            text(&id, "foundation:syntheticReference", &format!("REF{i}")),
            text(&id, "test:stage", &format!("phase {}", i % 4)),
            text(&id, "test:source", &format!("origin {i}")),
            text(&id, "test:date", "2026-01-01"),
            link(&format!("test:related{i}"), "test:contains", &id),
        ]);
        ids.push(id);
    }
    store::assert_triples(&mut db, &v, "fixture").unwrap();
    crate::owl::cardinality::add_class_min_cardinality(
        &mut db,
        class,
        "foundation:syntheticReference",
        1,
        "fixture",
    )
    .unwrap();
    (db, ids)
}
fn tool(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        name: name.into(),
        arguments,
    }
}
#[test]
fn share_repeated_fields_only_for_agent_batches() {
    let (db, ids) = fixture(3);
    let call = tool("describe_individual", json!({"iris":ids}));
    let external = execute_read_only_tool(&db, &call).result.unwrap();
    assert!(external.get("shared_metadata").is_none());
    let agent = execute_agent_read(&db, &call, true).result.unwrap();
    assert!(agent["shared_metadata"].is_array());
    assert!(agent["individuals"][0]["metadata_refs"].is_array());
    assert_eq!(
        agent["shared_metadata"][0]["allowedStatuses"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        agent["shared_metadata"][0]["requiredFields"],
        json!(["foundation:syntheticReference"])
    );
    assert_eq!(
        agent["shared_metadata"][0]["classAiBehaviorRules"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn expand(mut value: Value) -> Value {
    let shared = value
        .as_object_mut()
        .unwrap()
        .remove("shared_metadata")
        .unwrap_or(json!([]));
    for row in value["individuals"].as_array_mut().unwrap() {
        let obj = row.as_object_mut().unwrap();
        let Some(refs) = obj.remove("metadata_refs") else {
            continue;
        };
        for n in refs.as_array().unwrap() {
            for (k, v) in shared[n.as_u64().unwrap() as usize].as_object().unwrap() {
                assert!(matches!(
                    k.as_str(),
                    "allowedStatuses" | "requiredFields" | "classAiBehaviorRules"
                ));
                assert!(obj.insert(k.clone(), v.clone()).is_none());
            }
        }
    }
    value
}
fn before(db: &Connection, args: &Value) -> Value {
    let view = Projection::parse(args).unwrap();
    let mut result = individual::describe_selected(db, args, Some(&view))
        .result
        .unwrap();
    for row in result["individuals"].as_array_mut().unwrap() {
        view.project(row);
        super::super::text_page::bound_item(row, crate::owl::current_snapshot_tx(db).unwrap());
    }
    result
}
#[test]
fn overlapping_groups_preserve_order_types_status_and_missing_fields() {
    let rules = "Do not alter the original source. ".repeat(4);
    let rows=(0..7).map(|i|json!({
        "iri":format!("test:{i}"),"types":[{"iri":format!("test:Type{}",i%2)}],
        "properties":[{"property":"foundation:hasStatus","values":[i]}, {"property":"foundation:aiBehaviorRules","values":[format!("local{i}")]}],
        "allowedStatuses": if i<4 {json!([{"iri":"test:a","comment":rules},{"iri":"test:b"}])} else {json!([{"iri":"test:b"},{"iri":"test:a","comment":rules}])},
        "classAiBehaviorRules":[format!("{rules}{}",i%2)],
        "requiredFields":[format!("test:Field_{}",i%3),"test:AnotherRequiredField","test:Reference"],
        "comment":format!("item {i}")
    })).collect::<Vec<_>>();
    let mut batch = json!({"individuals":rows});
    batch["individuals"][6]
        .as_object_mut()
        .unwrap()
        .remove("requiredFields");
    batch["individuals"][5]["classAiBehaviorRules"] = Value::Null;
    let original = batch.clone();
    share_metadata(&mut batch);
    assert!(batch["shared_metadata"].as_array().unwrap().len() >= 4);
    assert_eq!(expand(batch), original);
}

// @ac foundation:AcceptanceCriterion_1798559110986
#[test]
fn exported_mcp_and_cursors_keep_their_own_snapshot() {
    let (mut c, ids) = fixture(2);
    let full = "A🦀ção\n".repeat(530);
    let mut v = vec![text(&ids[0], "rdfs:comment", &full)];
    for id in &ids {
        for i in 0..8 {
            v.push(text(id, "test:tags", &format!("{i}-item")));
        }
    }
    store::assert_triples(&mut c, &v, "fixture").unwrap();
    let args = json!({"iris":ids,"property_iris":["test:tags","rdfs:comment"]});
    let read = |name: &str, a: Value| {
        let result = execute_agent_read(&c, &tool(name, a), true);
        assert!(result.success, "{:?}", result.error);
        result.result.unwrap()
    };
    let doc = read("describe_individual", args.clone());
    assert_eq!(expand(doc.clone()), before(&c, &args));
    let row = &doc["individuals"][0];
    assert_eq!(row["has_more"], true);
    let reference = row["comment_page"]["text_ref"].as_str().unwrap();
    let mut assembled = String::new();
    for page in 1..10 {
        let out = read(
            "read_property_page",
            json!({"individual_iri":ids[0],"property_iri":"rdfs:comment","text_ref":reference,"start_line":1,"page":page}),
        );
        assembled.push_str(out["value"].as_str().unwrap());
        if out["has_more"] == false {
            break;
        }
    }
    assert_eq!(assembled, full);
    let prop = row["properties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["property"] == "test:tags")
        .unwrap();
    let page = read(
        "read_property_page",
        json!({"individual_iri":ids[0],"property_iri":"test:tags","cursor":prop["pagination"]["cursor"]}),
    );
    assert_eq!(page["pagination"]["has_more"], false);
    let mut combined = prop["values"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page["values"].as_array().unwrap())
        .map(|v| v["value"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    combined.sort();
    assert_eq!(
        combined,
        (0..8).map(|i| format!("{i}-item")).collect::<Vec<_>>()
    );
    let one = json!({"iris":[ids[0]]});
    assert_eq!(read("describe_individual", one.clone()), before(&c, &one));
    let class = read("describe_class", json!({"iris":["foundation:SyntheticCase"]}));
    assert!(class.get("shared_metadata").is_none());
    let mcp = execute_read_only_tool(&c, &tool("describe_individual", json!({"iris":ids})))
        .result
        .unwrap();
    assert!(mcp["individuals"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["allowedStatuses"].is_array() && i.get("metadata_refs").is_none()));
}

// @ac foundation:AcceptanceCriterion_1798559111009
#[test]
fn batch_cost_includes_all_descriptions() {
    let (db, ids) = fixture(45);
    let description = crate::ai::functions::get_tool_definitions()
        .into_iter()
        .find(|t| t.name == "describe_individual")
        .unwrap()
        .description;
    let old="Read identity, status and rules. Select other values by full property IRIs. Continue lists with read_property_page and pagination.cursor.";
    assert!(description.contains("shared_metadata"));
    let mut sums = [0; 4];
    for group in ids.chunks(20) {
        let args = json!({"iris":group,"property_iris":["foundation:syntheticReference","rdfs:comment","test:stage","test:date","test:source"],"include_metadata":true});
        let raw = before(&db, &args);
        let result = execute_agent_read(&db, &tool("describe_individual", args), true)
            .result
            .unwrap();
        assert_eq!(expand(result.clone()), raw);
        let a = format!("{old}\n{raw}");
        let b = format!("{description}\n{result}");
        let count = crate::commands::chat_storage::tokenize_text;
        let costs = [a.chars().count(), b.chars().count(), count(&a), count(&b)];
        for i in 0..4 {
            sums[i] += costs[i];
        }
        println!(
            "rows={} before/after [chars, tokens] {costs:?}",
            group.len()
        );
    }
    println!("aggregate before/after [chars, tokens] {sums:?}");
    assert!(sums[2] > 0 && sums[3] > 0);
    assert!(sums[1] * 100 <= 80 * sums[0]);
    assert!(sums[3] * 100 <= 85 * sums[2]);
}
