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
    pub(crate) fn start(&self, name: &str, args: &Value) {
        if (!is_read_only_tool(name) || name == "unzip_file") && !self.report_only(name, args) {
            if let Ok(mut e) = self.effects.lock() {
                e.outstanding += 1;
            }
        }
    }
    pub(crate) fn finish(&self, name: &str, args: &Value, result: &ToolResult) {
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
