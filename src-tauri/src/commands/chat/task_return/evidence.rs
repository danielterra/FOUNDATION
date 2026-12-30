// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798601004105
//! Observe dispatch, not assistant text. Only counters, operation names and
//! affected entity identifiers survive in the pending receipt.
use super::*;
use crate::ai::functions::{is_ontology_write_tool, is_read_only_tool, ToolResult};
use serde_json::Value;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub(crate) struct Effects {
    pub(super) reads: usize,
    pub(super) failed_reads: usize,
    pub(super) writes: usize,
    pub(super) operations: std::collections::BTreeSet<String>,
    pub(super) targets: std::collections::BTreeSet<String>,
    pub(super) uncertain: bool,
    outstanding: usize,
}

impl Effects {
    pub(super) fn uncertain(&self) -> bool {
        self.uncertain || self.outstanding != 0
    }
    pub(super) fn no_effect(&self) -> bool {
        !self.uncertain() && self.writes == 0
    }
    fn target(&mut self, value: Option<&str>) {
        if let Some(id) = value.filter(|id| {
            id.contains(':') && id.len() <= 200 && !id.chars().any(char::is_whitespace)
        }) {
            if self.targets.len() < 16 {
                self.targets.insert(id.to_owned());
            } else if !self.targets.contains(id) {
                self.uncertain = true;
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Observer {
    task: String,
    effects: Arc<Mutex<Effects>>,
}
impl Observer {
    pub(crate) fn new(task: &str) -> Self {
        Self {
            task: task.into(),
            effects: Default::default(),
        }
    }
    fn report_only(&self, name: &str, args: &Value) -> bool {
        name == "replace_property_values"
            && args["operations"].as_array().is_some_and(|ops| {
                !ops.is_empty()
                    && ops.iter().all(|op| {
                        op["iri"] == self.task
                            && matches!(
                                op["property_iri"].as_str(),
                                Some("foundation:result" | "foundation:hasStatus")
                            )
                    })
            })
    }
    // @ac foundation:AcceptanceCriterion_1798643381157
    fn rejection_batch(&self, name: &str, args: &Value) -> bool {
        self.report_only(name, args)
            && args["operations"].as_array().is_some_and(|ops| {
                ops.len() == 2
                    && ops.iter().any(|op| {
                        op["property_iri"] == "foundation:result"
                            && op["values"][0].as_str().is_some_and(|s| !s.trim().is_empty())
                    })
                    && ops.iter().any(|op| {
                        op["property_iri"] == "foundation:hasStatus"
                            && op["values"] == serde_json::json!(["foundation:Rejected"])
                    })
            })
    }

    pub(crate) fn defer_result(&self, name: &str, args: &Value) -> bool {
        name == "replace_property_values"
            && args["operations"].as_array().is_some_and(|ops| {
                ops.iter().any(|op| {
                    op["iri"] == self.task && op["property_iri"] == "foundation:result"
                })
            })
            && !self.rejection_batch(name, args)
    }

    pub(crate) fn needs_review(&self, name: &str, args: &Value) -> bool {
        // A separate report can precede a rejection. After a failed read
        // review it before the write. Never hold back a lone status change.
        self.rejection_batch(name, args)
            || (self.report_only(name, args)
                && args["operations"].as_array().is_some_and(|ops| {
                    ops.len() == 1 && ops[0]["property_iri"] == "foundation:result"
                })
                && self.effects.lock().is_ok_and(|e| e.failed_reads > 0))
    }

    pub(crate) fn start(&self, name: &str, args: &Value) {
        if (!is_read_only_tool(name) || name == "unzip_file") && !self.report_only(name, args) {
            if let Ok(mut e) = self.effects.lock() {
                e.outstanding += 1;
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn finish(&self, name: &str, args: &Value, result: &ToolResult) {
        self.finish_observed(name, args, result, false);
    }

    // @ac foundation:AcceptanceCriterion_1798643381166
    pub(crate) fn finish_observed(
        &self,
        name: &str,
        args: &Value,
        result: &ToolResult,
        rolled_back: bool,
    ) {
        let Ok(mut e) = self.effects.lock() else {
            return;
        };
        if is_read_only_tool(name) && name != "unzip_file" {
            if result.success {
                e.reads += 1
            } else {
                e.failed_reads += 1
            }
            return;
        }
        if self.report_only(name, args) {
            return;
        }
        e.outstanding = e.outstanding.saturating_sub(1);
        e.operations.insert(name.to_owned());
        // A complete rollback proves only that this definition had no effect.
        // Preserve any earlier writes, uncertainty and other in-flight calls.
        if rolled_back && !result.success && matches!(name, "define_class" | "define_property") {
            return;
        }
        // A queued process, delegated child, or transport failure is not a
        // verified mutation. It also cannot establish absence of effects.
        if !is_ontology_write_tool(name) || !result.success {
            e.uncertain = true;
            return;
        }
        e.writes += 1;
        if let Some(value) = result.result.as_ref() {
            e.target(value["iri"].as_str());
            for item in value["results"].as_array().into_iter().flatten() {
                e.target(item["iri"].as_str());
            }
        }
        for op in args["operations"].as_array().into_iter().flatten() {
            e.target(op["iri"].as_str());
        }
    }
    pub(crate) fn finish_run(&self, conn: &Connection, execution: &str) -> Effects {
        let mut e = self
            .effects
            .lock()
            .map(|v| v.clone())
            .unwrap_or_else(|_| Effects {
                uncertain: true,
                ..Effects::default()
            });
        // A crash before terminal commit leaves a separate execution. Never
        // use the last loop alone to certify that earlier attempts did nothing.
        e.uncertain |= execution.is_empty()
            || !crate::eavto::query::get_by_predicate_object(
                conn,
                "foundation:generatedByTask",
                &self.task,
            )
            .is_ok_and(|r| r.triples.len() == 1 && r.triples[0].subject == execution);
        e
    }
}

// @ac foundation:AcceptanceCriterion_1798643381166
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::functions::{execute_tool_observed, ToolCall};
    use crate::eavto::{test_helpers::setup_test_db, Object, Triple};
    use serde_json::json;

    fn fixture() -> (Connection, Observer) {
        let mut db = setup_test_db();
        owl::assert_raw_triples_with_tx(
            &mut db,
            &[Triple::new(
                "test:run",
                "foundation:generatedByTask",
                Object::Iri("test:task".into()),
            )],
            "test",
        )
        .unwrap();
        (db, Observer::new("test:task"))
    }

    fn observe(
        db: &mut Connection,
        observer: &Observer,
        name: &str,
        ops: Value,
    ) -> (ToolResult, bool) {
        let call = ToolCall {
            name: name.into(),
            arguments: json!({"operations": ops}),
        };
        // Every invocation must replace the previous proof, even on early failure.
        let mut proof = true;
        observer.start(name, &call.arguments);
        let result = execute_tool_observed(db, &call, None, None, &mut proof);
        observer.finish_observed(name, &call.arguments, &result, proof);
        (result, proof)
    }

    #[test]
    fn rolled_back_definitions_preserve_only_committed_targets() {
        let (mut db, observer) = fixture();
        let (error, proof) = observe(
            &mut db,
            &observer,
            "define_class",
            json!([
                {"iri":"test:Garden","label":"Garden","icon":"eco","super_classes":["owl:Thing"]},
                {"iri":"test:Plot","label":"Plot","icon":"eco","super_classes":["owl:Thing"],
                 "add_properties":["test:missing"]}
            ]),
        );
        assert!(!error.success && proof && db.is_autocommit(), "{error:?}");
        assert!(error.error.as_deref().unwrap().contains("test:missing"));
        assert!(!owl::Class::exists(&db, "test:Garden"));
        assert!(!owl::Class::exists(&db, "test:Plot"));
        assert!(observer.finish_run(&db, "test:run").no_effect());
        let wire = serde_json::to_value(&error).unwrap();
        assert!(wire
            .as_object()
            .unwrap()
            .keys()
            .all(|key| matches!(key.as_str(), "result" | "error" | "success" | "concept")));

        let (created, proof) = observe(
            &mut db,
            &observer,
            "define_property",
            json!([{"iri":"test:title","label":"Title","property_type":"datatype","range":"xsd:string"}]),
        );
        assert!(created.success && !proof, "{created:?}");
        let (failed, proof) = observe(
            &mut db,
            &observer,
            "define_property",
            json!([
                {"iri":"test:other","label":"Other","property_type":"datatype","range":"xsd:string"},
                {"iri":"test:invalid","label":"Invalid","property_type":"invalid"}
            ]),
        );
        assert!(!failed.success && proof && db.is_autocommit(), "{failed:?}");
        assert!(failed
            .error
            .as_deref()
            .unwrap()
            .contains("Operation 1 failed"));
        assert!(owl::Property::get(&db, "test:title").unwrap().is_some());
        assert!(owl::Property::get(&db, "test:other").unwrap().is_none());
        let effects = observer.finish_run(&db, "test:run");
        assert!(!effects.uncertain());
        assert_eq!(effects.writes, 1);
        assert_eq!(effects.targets.len(), 1);
        assert!(effects.targets.contains("test:title"));
    }

    #[test]
    fn a_later_rollback_cannot_clear_an_unverified_failure() {
        let (mut db, observer) = fixture();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (failed, proof) = observe(&mut db, &observer, "define_class", json!([{}]));
        assert!(!failed.success && !proof);
        db.execute_batch("ROLLBACK").unwrap();
        let (failed, proof) = observe(&mut db, &observer, "define_class", json!([{}]));
        assert!(!failed.success && proof);
        assert!(observer.finish_run(&db, "test:run").uncertain());
    }

    #[test]
    fn other_writes_cannot_inherit_or_supply_a_definition_rollback() {
        let (mut db, observer) = fixture();
        let (failed, proof) = observe(
            &mut db,
            &observer,
            "assert_individual",
            json!([{"rolled_back":true}]),
        );
        assert!(!failed.success && !proof);
        assert!(observer.finish_run(&db, "test:run").uncertain());
    }
}
