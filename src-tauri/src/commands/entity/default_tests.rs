// @story foundation:UserStory_1798649316758
// @ac foundation:AcceptanceCriterion_1798649316517
// @ac foundation:AcceptanceCriterion_1798649316536
use super::*;
use crate::commands::formula_worker::collect_instance_recalc_job_intents;
use crate::core_ontology::materialization::append_formula_result_if_fresh;
use crate::owl::{aggregation, formula, Triple};

const CLASS: &str = "demo:Invoice";
const FIELD: &str = "demo:interest";
const DUE: &str = "demo:due";
const MISSING: &str = "demo:missing";
const ZERO: &str = "demo:zero";
const PRESENT: &str = "demo:present";
const OTHER: &str = "demo:outside";

fn link(s: &str, p: &str, v: &str) -> Triple {
    Triple::new(s, p, Object::Iri(v.into()))
}
fn number(s: &str, p: &str, n: f64) -> Triple {
    Triple::new(s, p, Object::Number(n))
}
fn expr(s: &str, p: &str, v: &str) -> Triple {
    Triple::new(
        s,
        p,
        Object::Literal {
            value: v.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        },
    )
}

#[tokio::test]
async fn inspector_typed_default_fills_only_missing_and_notifies_dependent_balance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("defaults.sqlite");
    let mut db = crate::eavto::connection::initialize_db_with_emit_deferred(
        &path,
        None::<fn(&str, serde_json::Value)>,
    )
    .unwrap();
    crate::core_ontology::property_defaults::sync_schema(&mut db).unwrap();
    let mut facts = vec![
        link(CLASS, "rdf:type", "owl:Class"),
        link("demo:Child", "rdf:type", "owl:Class"),
        link("demo:Child", "rdfs:subClassOf", CLASS),
        link(MISSING, "rdf:type", "demo:Child"),
        link(PRESENT, "rdf:type", CLASS),
        link(ZERO, "rdf:type", CLASS),
        link(OTHER, "rdf:type", "demo:Other"),
        number(PRESENT, FIELD, 5.),
        number(ZERO, FIELD, 0.),
        expr(
            DUE,
            "foundation:formula",
            "{{demo:amount}} + {{demo:interest}} - {{demo:paid}}",
        ),
        link("demo:group", "rdf:type", "demo:Summary"),
        link("demo:lines", "rdfs:domain", "demo:Summary"),
        link("demo:group", "demo:lines", MISSING),
        link("demo:group", "demo:lines", PRESENT),
        link("demo:group", "demo:lines", ZERO),
        link("demo:total", "rdfs:domain", "demo:Summary"),
        expr(
            "demo:total",
            "foundation:aggregation",
            "SOMA({{demo:lines}}.demo:due)",
        ),
    ];
    for p in [FIELD, "demo:amount", "demo:paid", DUE] {
        facts.extend([
            link(p, "rdf:type", "owl:DatatypeProperty"),
            link(p, "rdfs:domain", CLASS),
            link(p, "rdfs:range", "xsd:decimal"),
        ]);
    }
    for id in [ZERO, MISSING, PRESENT] {
        facts.extend([number(id, "demo:amount", 40.), number(id, "demo:paid", 10.)]);
    }
    facts.extend([number(ZERO, DUE, 30.), number(PRESENT, DUE, 35.)]);
    owl::assert_raw_triples(&mut db, &facts, "test").unwrap();
    let read = |db: &Connection, id: &str| formula::evaluate_formula_for_instance_raw(db, id, DUE);
    assert!(read(&db, MISSING).is_err());
    let before = owl::current_snapshot_tx(&db).unwrap();
    assert!(set_class_property_default(&mut db, "demo:Child", FIELD, Some("0")).is_err());
    assert!(set_class_property_default(&mut db, CLASS, FIELD, Some("not a number")).is_err());
    assert_eq!(before, owl::current_snapshot_tx(&db).unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let executor = DbExecutor::new_with_notify(db, path, Some(tx));
    let filled = executor
        .write(|db| set_class_property_default(db, CLASS, FIELD, Some("0")).map(|n| n.to_string()))
        .await
        .unwrap();
    assert_eq!(filled, "1");
    let (changed, _, writes) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(changed[MISSING].iter().any(|p| p == FIELD));
    assert_eq!(writes.iter().filter(|t| t.predicate == FIELD).count(), 1);
    let after = executor.current_snapshot_tx().await.unwrap();
    let due = executor
        .read(move |db| {
            let jobs =
                collect_instance_recalc_job_intents(db, MISSING, FIELD, Some((before, after)));
            assert!(jobs
                .iter()
                .any(|i| i.property_iri == DUE && i.instance_iri.as_deref() == Some(MISSING)));
            assert_eq!(read(db, ZERO)?, "30");
            assert_eq!(read(db, PRESENT)?, "35");
            assert!(owl::get_literal_property(db, OTHER, FIELD)
                .unwrap()
                .is_none());
            let class = Class::get(db, CLASS).unwrap().unwrap();
            let dto = get_class_data(db, CLASS, (1, 2, 3), class)?;
            let payload = serde_json::to_value(dto).unwrap();
            let prop = payload["properties"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["property"] == FIELD)
                .unwrap();
            assert_eq!(prop["defaultEligible"], true);
            assert_eq!(prop["defaultValue"], "0");
            read(db, MISSING)
        })
        .await
        .unwrap();
    assert_eq!(due, "30");
    append_formula_result_if_fresh(
        &executor,
        MISSING.into(),
        DUE.into(),
        due,
        "xsd:decimal".into(),
        after,
        ["demo:amount", FIELD, "demo:paid"]
            .map(|p| (Some(MISSING.into()), p.into()))
            .to_vec(),
    )
    .await
    .unwrap();
    executor
        .read(|db| {
            assert_eq!(
                aggregation::evaluate_aggregation_for_instance(db, "demo:group", "demo:total")
                    .unwrap(),
                "95"
            );
            Ok(())
        })
        .await
        .unwrap();
    let prior = executor.current_snapshot_tx().await.unwrap();
    executor
        .write(|db| {
            assert_eq!(set_class_property_default(db, CLASS, FIELD, Some("0"))?, 0);
            Ok(String::new())
        })
        .await
        .unwrap();
    assert_eq!(executor.current_snapshot_tx().await.unwrap(), prior);
}
