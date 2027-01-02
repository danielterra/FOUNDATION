//! Add the same calculated-field evidence to visible widget values as to the Inspector.
// @story foundation:UserStory_1798720457230
// @ac foundation:AcceptanceCriterion_1798720439209
use crate::commands::formula_worker::{self, FormulaWorker};
use crate::commands::query_worker::QueryWorker;
use crate::core_ontology::semantic_widget_data::{EntityRecordRow, EntityRecordsSource, SnapshotPropertyPage};
use crate::owl::Connection;
use std::collections::HashMap;

pub(super) struct Projection<'a> {
    conn: &'a Connection,
    worker: Option<&'a FormulaWorker>,
    query_worker: Option<&'a QueryWorker>,
    snapshot: i64,
    calculated: HashMap<String, bool>,
    states: HashMap<(String, String), String>,
}

impl<'a> Projection<'a> {
    pub(super) fn new(conn: &'a Connection, worker: Option<&'a FormulaWorker>, snapshot: i64) -> Self {
        Self { conn, worker, query_worker: None, snapshot, calculated: HashMap::new(), states: HashMap::new() }
    }

    pub(super) fn with_query_worker(mut self, worker: Option<&'a QueryWorker>) -> Self {
        self.query_worker = worker;
        self
    }

    pub(super) fn state(&mut self, owner: &str, property: &str) -> Option<String> {
        let conn = self.conn;
        if !*self.calculated.entry(property.into()).or_insert_with(|| {
            ["foundation:formula", "foundation:aggregation", "foundation:queryConfig"].iter()
                .any(|p| crate::owl::get_literal_property(conn, property, p).ok().flatten().is_some())
        }) {
            return None;
        }
        let key = (owner.to_owned(), property.to_owned());
        Some(self.states.entry(key).or_insert_with(|| {
            if let Some(phase) = self.query_worker.and_then(|w| w.confirmation_phase(owner, property)) {
                if matches!(phase, "pending" | "running") {
                    if let Some(worker) = self.query_worker {
                        if crate::owl::current_snapshot_tx(conn).ok() == Some(self.snapshot) {
                            worker.note_confirmation_revision(owner, property, self.snapshot);
                        }
                    }
                }
                if self.worker.and_then(|w| w.field_phase(owner, property)) == Some("running") {
                    return "running".into();
                }
                return phase.into();
            }
            if let Some(phase) = self.worker.and_then(|w| w.field_phase(owner, property)) {
                return phase.into();
            }
            let state = formula_worker::display::at_snapshot(conn, owner, property, self.snapshot)
                .unwrap_or_else(|_| "unknown".into());
            if state == "unknown" {
                if let Some(worker) = self.query_worker {
                    let mut pending = vec![property.to_owned()];
                    let mut seen = std::collections::HashSet::new();
                    while let Some(input) = pending.pop() {
                        if !seen.insert(input.clone()) { continue; }
                        if worker.confirmation_phase(owner, &input).is_some() && crate::owl::current_snapshot_tx(conn).ok() == Some(self.snapshot) {
                            worker.note_confirmation_revision(owner, &input, self.snapshot);
                        }
                        let accepted = worker.confirm_visible_query(conn, owner, &input, self.snapshot);
                        if input == property && accepted {
                            return worker.confirmation_phase(owner, property).unwrap_or("unknown").into();
                        }
                        if let Ok(Some(expression)) = crate::owl::get_literal_property(conn, &input, "foundation:formula") {
                            pending.extend(foundation_core::owl::formula::extract_references(&expression));
                        }
                        if let Ok(Some(expression)) = crate::owl::get_literal_property(conn, &input, "foundation:aggregation") {
                            if let Ok(call) = crate::owl::aggregation::parse_aggregation_call(&expression) {
                                pending.push(call.source_prop);
                            }
                        }
                    }
                }
                if let Some(worker) = self.worker {
                    if worker.request_visible_count(conn, owner, property, self.snapshot) {
                        return worker.field_phase(owner, property).unwrap_or("unknown").into();
                    }
                }
            }
            state
        }).clone())
    }

    pub(super) fn page(&mut self, page: &mut SnapshotPropertyPage) {
        page.calculation_state = self.state(&page.entity_iri, &page.property_iri);
        for item in &mut page.items {
            for child in item.projected_properties.iter_mut().flatten() {
                self.page(child);
            }
        }
    }

    pub(super) fn rows(&mut self, rows: &mut [EntityRecordRow], sources: &[EntityRecordsSource]) {
        for row in rows {
            let Some(source) = sources.iter().find(|s| s.alias == row.source_alias) else { continue };
            for (column, property) in &source.fields {
                if let Some(state) = self.state(&row.entity_iri, property) {
                    row.calculation_states.insert(column.clone(), state);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owl::{self, Object, Triple};
    use tauri::Manager;

    #[test]
    fn widget_snapshot_command_admits_and_confirms_visible_query() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("widget-invoke.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let (owner, property) = ("test:invoke-owner", "test:invoke-query");
        let total = "test:invoke-total";
        let waiting = "test:invoke-waiting";
        let unconfirmed = "test:invoke-never";
        owl::assert_raw_triples(&mut conn, &[
            iri("test:Owner", "rdf:type", "owl:Class"),
            iri(owner, "rdf:type", "test:Owner"),
            iri(property, "rdf:type", "owl:ObjectProperty"),
            iri(property, "rdfs:domain", "test:Owner"),
            iri(property, "rdfs:range", "test:Target"),
            iri(total, "rdfs:domain", "test:Owner"),
            iri(total, "rdfs:range", "xsd:integer"),
            iri(waiting, "rdfs:domain", "test:Owner"),
            iri(waiting, "rdfs:range", "xsd:integer"),
            iri(unconfirmed, "rdf:type", "owl:ObjectProperty"),
            iri(unconfirmed, "rdfs:domain", "test:Owner"),
            iri(unconfirmed, "rdfs:range", "test:Target"),
            Triple::new(unconfirmed, "foundation:queryConfig", Object::Literal {
                value: r#"{"targetClass":"test:Target","filters":[]}"#.into(), datatype: Some("xsd:string".into()), language: None,
            }),
            Triple::new(waiting, "foundation:formula", Object::Literal {
                value: "{{test:missing-input}} + 1".into(), datatype: Some("xsd:string".into()), language: None,
            }),
            Triple::new(total, "foundation:aggregation", Object::Literal {
                value: "SOMA({{test:invoke-query}}.test:amount)".into(), datatype: Some("xsd:string".into()), language: None,
            }),
            Triple::new(owner, total, Object::Integer(0)),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}],"limit":10}"#.into(),
                datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, property, tx, "query_empty").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, total, tx, "current").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, waiting, tx, "awaiting_input").unwrap();
        for n in 0..65 {
            owl::assert_raw_triples(&mut conn, &[iri(&format!("test:invoke-other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let app = tauri::test::mock_builder().manage(db.clone())
            .invoke_handler(tauri::generate_handler![super::super::widget_inspector__get_entity_property_snapshot])
            .build(tauri::test::mock_context(tauri::test::noop_assets())).unwrap();
        app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
        app.manage(QueryWorker::spawn(app.handle().clone(), db));
        let window = tauri::WebviewWindowBuilder::new(&app, "query-widget", Default::default()).build().unwrap();
        let read = || {
            let request = tauri::webview::InvokeRequest {
                cmd: "widget_inspector__get_entity_property_snapshot".into(),
                callback: tauri::ipc::CallbackFn(0), error: tauri::ipc::CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::Json(serde_json::json!({"entityIri":owner,"propertyIris":[property,total,waiting,unconfirmed]})),
                headers: Default::default(), invoke_key: tauri::test::INVOKE_KEY.into(),
            };
            let response = tauri::test::get_ipc_response(&window, request).unwrap().deserialize::<String>().unwrap();
            let value: serde_json::Value = serde_json::from_str(&response).unwrap();
            value
        };
        let initial = read();
        assert!(matches!(initial["properties"][0]["calculationState"].as_str(), Some("pending" | "running" | "empty")), "{initial:?}");
        assert_eq!(initial["properties"][2]["calculationState"], "awaiting_input");
        let started = std::time::Instant::now();
        let final_response = loop {
            let value = read();
            if value["properties"][0]["calculationState"] == "empty" && value["properties"][1]["calculationState"] == "current" { break value; }
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(final_response["properties"][0]["items"].as_array().unwrap().len(), 0);
        assert_eq!(final_response["properties"][2]["calculationState"], "awaiting_input");
        assert_eq!(final_response["properties"][3]["calculationState"], "unknown");
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut node = Command::new("node").current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["--input-type=module", "-e", "import { calculationLabel } from '../src/lib/calculationDisplay.js'; import { readFileSync } from 'node:fs'; const p=JSON.parse(readFileSync(0,'utf8')).properties; console.log(JSON.stringify([calculationLabel(p[0].calculationState,false),calculationLabel(p[1].calculationState,true),calculationLabel(p[2].calculationState,false),calculationLabel(p[3].calculationState,false)]));"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        node.stdin.take().unwrap().write_all(final_response.to_string().as_bytes()).unwrap();
        let labels = node.wait_with_output().unwrap();
        assert!(labels.status.success());
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&labels.stdout).unwrap(),
            serde_json::json!(["Nenhum resultado", "", "Desconhecido · aguardando dados", "Não confirmado"]));
    }

    #[tokio::test]
    async fn visible_query_requests_one_worker_confirmation_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let (owner, property) = ("test:owner", "test:query");
        let definition = r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}]}"#;
        owl::assert_raw_triples(&mut conn, &[
            iri(owner, "rdf:type", "test:Owner"),
            iri(property, "rdfs:domain", "test:Owner"),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
            iri("test:never-observed", "rdfs:domain", "test:Owner"),
            Triple::new("test:never-observed", "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let snapshot = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, property, snapshot, "query_empty").unwrap();
        for n in 0..65 {
            owl::assert_raw_triples(&mut conn, &[iri(&format!("test:other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let app = tauri::test::mock_app();
        app.manage(QueryWorker::spawn(app.handle().clone(), db));
        let mut conn = Connection::open(&path).unwrap();
        let worker = app.state::<QueryWorker>();
        let current = owl::current_snapshot_tx(&conn).unwrap();
        for _ in 0..10 {
            assert_eq!(Projection::new(&conn, None, current).with_query_worker(Some(&worker)).state(owner, "test:never-observed").as_deref(), Some("unknown"));
        }
        assert_eq!(worker.confirmation_phase(owner, "test:never-observed"), None);
        assert_eq!(owl::current_snapshot_tx(&conn).unwrap(), current);
        assert_eq!(Projection::new(&conn, None, snapshot).with_query_worker(Some(&worker)).state(owner, property).as_deref(), Some("unknown"));
        assert_eq!(worker.confirmation_phase(owner, property), None, "historical pages must not request confirmation");
        let snapshot = owl::current_snapshot_tx(&conn).unwrap();
        let first = Projection::new(&conn, None, snapshot).with_query_worker(Some(&worker)).state(owner, property).unwrap();
        assert!(matches!(first.as_str(), "pending" | "running" | "empty"), "{first}");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let tx = owl::current_snapshot_tx(&conn).unwrap();
                let state = Projection::new(&conn, None, tx).with_query_worker(Some(&worker)).state(owner, property).unwrap();
                if state == "empty" { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("confirmation must converge");
        let after = owl::current_snapshot_tx(&conn).unwrap();
        for _ in 0..10 {
            assert_eq!(Projection::new(&conn, None, after).with_query_worker(Some(&worker)).state(owner, property).as_deref(), Some("empty"));
        }
        assert_eq!(owl::current_snapshot_tx(&conn).unwrap(), after);
        owl::assert_raw_triples(&mut conn, &[
            iri("test:new-target", "rdf:type", "test:Target"),
            iri("test:new-target", "test:eligible", "test:yes"),
        ], "test").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        let state = Projection::new(&conn, None, tx).with_query_worker(Some(&worker)).state(owner, property).unwrap();
        assert!(matches!(state.as_str(), "pending" | "running" | "current"), "{state}");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let tx = owl::current_snapshot_tx(&conn).unwrap();
                if Projection::new(&conn, None, tx).with_query_worker(Some(&worker)).state(owner, property).as_deref() == Some("current") { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("relevant change must be confirmed");
    }

    #[tokio::test]
    async fn visible_aggregate_wakes_its_unconfirmed_query() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aggregate-visible.sqlite");
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let literal = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Literal {
            value: v.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let (owner, query, total) = ("test:agg-owner", "test:agg-query", "test:agg-total");
        owl::assert_raw_triples(&mut conn, &[
            iri(owner, "rdf:type", "test:Owner"),
            iri(query, "rdfs:domain", "test:Owner"),
            iri(query, "rdfs:range", "test:Target"),
            literal(query, "foundation:queryConfig", r#"{"targetClass":"test:Target","filters":[{"propertyIri":"test:eligible","operator":"exists"}],"limit":10}"#),
            iri(total, "rdfs:domain", "test:Owner"),
            iri(total, "rdfs:range", "xsd:integer"),
            literal(total, "foundation:aggregation", "SOMA({{test:agg-query}}.test:amount)"),
            iri("test:waiting", "rdfs:domain", "test:Owner"),
            literal("test:waiting", "foundation:formula", "{{test:missing}} + 1"),
            Triple::new(owner, total, Object::Integer(0)),
        ], "test").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, query, tx, "query_empty").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, total, tx, "current").unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, "test:waiting", tx, "awaiting_input").unwrap();
        for n in 0..65 {
            owl::assert_raw_triples(&mut conn, &[iri(&format!("test:agg-other{n}"), "test:eligible", "test:yes")], "test").unwrap();
        }
        conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()]).unwrap();
        drop(conn);
        let db = foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let app = tauri::test::mock_app();
        app.manage(FormulaWorker::spawn(app.handle().clone(), db.clone()));
        app.manage(QueryWorker::spawn(app.handle().clone(), db));
        let formula = app.state::<FormulaWorker>();
        let query_worker = app.state::<QueryWorker>();
        let conn = Connection::open(&path).unwrap();
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        assert_eq!(Projection::new(&conn, Some(&formula), tx).with_query_worker(Some(&query_worker)).state(owner, total).as_deref(), Some("unknown"));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let tx = owl::current_snapshot_tx(&conn).unwrap();
                let state = Projection::new(&conn, Some(&formula), tx).with_query_worker(Some(&query_worker)).state(owner, total).unwrap();
                if state == "current" { break; }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("aggregate must become current after query confirmation");
        assert_eq!(owl::get_literal_property(&conn, owner, total).unwrap().as_deref(), Some("0"));
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        for _ in 0..10 {
            assert_eq!(Projection::new(&conn, Some(&formula), tx).with_query_worker(Some(&query_worker)).state(owner, total).as_deref(), Some("current"));
        }
        assert_eq!(query_worker.confirmation_phase(owner, query), None);
        assert_eq!(owl::current_snapshot_tx(&conn).unwrap(), tx);
        assert_eq!(Projection::new(&conn, Some(&formula), tx).with_query_worker(Some(&query_worker)).state(owner, "test:waiting").as_deref(), Some("awaiting_input"));
    }

    // @bug foundation:Bug_1798651806892
    // @ac foundation:AcceptanceCriterion_1798651817669
    #[test]
    fn inspector_and_widget_read_one_receipt_without_evaluating_or_writing() {
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:item";
        let property = "test:links";
        let iri = |s: &str,p: &str,o: &str| Triple::new(s,p,Object::Iri(o.into()));
        let definition = r#"{"targetClass":"test:Other","filters":[]}"#;
        owl::assert_raw_triples(&mut conn, &[
            iri("test:Owner", "rdf:type", "owl:Class"),
            iri("test:Other", "rdf:type", "owl:Class"),
            iri(owner, "rdf:type", "test:Owner"),
            iri(property, "rdf:type", "owl:ObjectProperty"),
            iri(property, "rdfs:domain", "test:Owner"),
            iri(property, "rdfs:range", "test:Other"),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let check = |conn: &Connection, expected: &str, count: usize| {
            let before = owl::current_snapshot_tx(conn).unwrap();
            owl::with_read_snapshot(conn, |conn, tx| {
                let individual = owl::Individual::get(conn, owner).unwrap().unwrap();
                let data = super::super::individual::get_individual_data(conn, owner, (1,2,3), individual, tx)?;
                let props = data.properties.iter().filter(|p| p.property == property).collect::<Vec<_>>();
                assert_eq!(props.len(), count.max(1));
                assert!(props.iter().all(|p| p.is_query_property && p.is_empty == (count == 0)
                    && p.calculation_state.as_deref() == Some(expected)), "expected {expected}, received {:?}", props.iter().map(|p| (p.is_query_property, p.is_empty, &p.calculation_state)).collect::<Vec<_>>());
                let mut result = crate::core_ontology::semantic_widget_data::get_entity_property_snapshot(
                    conn, owner, &[property.into()], Some(tx), 20, None,
                )?;
                let page = &mut result.properties[0];
                Projection::new(conn, None, tx).page(page);
                assert_eq!(page.calculation_state.as_deref(), Some(expected));
                assert_eq!(page.items.len(), count);
                Ok(())
            }).unwrap();
            assert_eq!(owl::current_snapshot_tx(conn).unwrap(), before);
        };
        check(&conn, "unknown", 0);
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, property, tx, "query_empty").unwrap();
        check(&conn, "empty", 0);
        check(&conn, "empty", 0);
        owl::assert_raw_triples(&mut conn, &[
            iri("test:a", "rdf:type", "test:Other"),
            iri("test:b", "rdf:type", "test:Other"),
        ], "test").unwrap();
        check(&conn, "unknown", 0);
        owl::assert_raw_triples(&mut conn, &[
            iri(owner, property, "test:a"),
            iri(owner, property, "test:b"),
        ], "test").unwrap();
        check(&conn, "current", 2);
    }
}
