// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381142
// @ac foundation:AcceptanceCriterion_1798643381157
//! A delegated assignment is finalized by the executor. A plain Task.result
//! write cannot prove that the requested work was delivered.
use super::{ReportStatus, TaskReport, SUBMIT_TASK_REPORT};
use crate::ai::{functions::ToolResult, providers::ToolDefinition, ToolCall};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

mod reads;

pub(crate) const INSTRUCTIONS: &str = concat!(
    "Use submit_task_report alone to finish. Never write this task's result or status directly. ",
    "For large sets, request only needed fields in small batches. Follow relevant pages or narrow the projection. Verify each group before proceeding. ",
    "Finish every authorized part you can verify, even if one group is blocked. ",
    "For working fields, definitions alone are insufficient. Check actual values and coverage. ",
    "A sum can omit missing inputs. Compare the source references with the populated measures. ",
    "Trace missing measures to their inputs. Do not assume a missing value is zero. ",
    "Reuse verified work. Do not repeat writes or change sources outside the request. "
);

pub(crate) fn definition() -> ToolDefinition {
    ToolDefinition {
        name: SUBMIT_TASK_REPORT.into(),
        description: "Submit one outcome to the executor. Complete only after checking the requested scope. If a safe step remains, perform it instead. Reject only for an essential gap after exhausting authorized alternatives.".into(),
        input_schema: json!({
            "type":"object","additionalProperties":false,
            "required":["status","result","verification","remaining","next_action"],
            "properties":{
                "status":{"type":"string","enum":["completed","rejected"]},
                "result":{"type":"string","description":"Verified work and scope covered, including partial work. Use the request language."},
                "verification":{"type":"string","description":"Actual checks with verified references, attempted alternatives and observed failures. For a rule conflict, identify the exact requirements that cannot both be met. Never bypass a restriction."},
                "remaining":{"type":"string","description":"Specific unmet requirement and cause. Empty only if all requested deliverables are verified."},
                "next_action":{"type":"string","description":"Smallest necessary next action if blocked. Empty on completion."}
            }
        }),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    status: ReportStatus,
    result: String,
    verification: String,
    remaining: String,
    next_action: String,
}

pub(crate) struct Assignment {
    pub(crate) task: String,
    pub(crate) start_tx: i64,
    pub(crate) assignee: String,
    unverified: BTreeSet<String>,
    changed_fields: BTreeMap<String, BTreeSet<String>>,
    failed_without_check: bool,
    reviewed: bool,
    reads: reads::Reads,
}

impl Assignment {
    pub(crate) fn new(task: &str, start_tx: i64, assignee: &str) -> Self {
        Self {
            task: task.into(),
            assignee: assignee.into(),
            start_tx,
            unverified: Default::default(),
            changed_fields: Default::default(),
            failed_without_check: false,
            reviewed: false,
            reads: Default::default(),
        }
    }

    // Inspect the whole response before executing its first call. A report
    // cannot be based on a sibling write or read whose result is unseen.
    pub(crate) fn report_batch(&self, calls: &[ToolCall]) -> bool {
        calls.iter().any(|call| {
            call.name == SUBMIT_TASK_REPORT
                || (matches!(
                    call.name.as_str(),
                    "add_property_values"
                        | "replace_property_values"
                        | "remove_property_values"
                        | "clear_property"
                ) && call.input["operations"].as_array().is_some_and(|ops| {
                    ops.iter().any(|op| {
                        op["iri"] == self.task
                            && matches!(
                                op["property_iri"].as_str(),
                                Some("foundation:result" | "foundation:hasStatus")
                            )
                    })
                }))
        })
    }

    pub(crate) fn observe(&mut self, name: &str, args: &Value, result: &ToolResult) {
        if name == "read_property_page" {
            self.reads.observe(name, args, result);
        }
        if !result.success {
            self.failed_without_check = true;
            return;
        }
        if matches!(
            name,
            "define_class"
                | "define_property"
                | "assert_individual"
                | "add_property_values"
                | "replace_property_values"
                | "remove_property_values"
                | "clear_property"
        ) {
            let rows = result.result.as_ref().and_then(|v| v["results"].as_array());
            for (i, row) in rows.into_iter().flatten().enumerate() {
                let Some(id) = row["iri"].as_str() else {
                    continue;
                };
                self.failed_without_check = false;
                self.unverified.insert(id.to_owned());
                let op = &args["operations"][i];
                for field in
                    std::iter::once(op).chain(op["properties"].as_array().into_iter().flatten())
                {
                    if let Some(prop) = field["property_iri"].as_str() {
                        self.changed_fields
                            .entry(id.to_owned())
                            .or_default()
                            .insert(prop.to_owned());
                    }
                }
            }
        }
        let ids = crate::commands::chat::task_return::exact_iris(name, args, result);
        if !ids.is_empty() || (name == "search" && self.unverified.is_empty()) {
            self.failed_without_check = false;
        }
        for id in ids {
            if let Some(fields) = self.changed_fields.get_mut(&id) {
                // A projected title does not verify a different field. An explicit
                // read of an absent field can confirm an authorized removal.
                if name != "describe_individual" {
                    continue;
                }
                fields.retain(|p| {
                    !matches!(
                        p.as_str(),
                        "rdfs:label"
                            | "rdf:type"
                            | "foundation:hasStatus"
                            | "foundation:aiBehaviorRules"
                    ) && !args["property_iris"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == p))
                });
                if !fields.is_empty() {
                    continue;
                }
            }
            self.unverified.remove(&id);
        }
    }

    pub(crate) fn submit(
        &mut self,
        calls: &[ToolCall],
        tools: &[ToolDefinition],
        control_only: bool,
        can_continue: bool,
    ) -> Result<TaskReport, String> {
        if calls.len() != 1 || calls[0].name != SUBMIT_TASK_REPORT {
            return Err("No operation in this batch ran. Use submit_task_report alone. Perform only the missing authorized steps first. Do not repeat prior effects.".into());
        }
        let mut input = calls[0].input.clone();
        if let Some(map) = input.as_object_mut() {
            map.remove("reason");
        }
        let Submission {
            status,
            result,
            verification,
            remaining,
            next_action,
        } = serde_json::from_value(input).map_err(|_| "Use all fields in the report schema.")?;
        let (result, verification, remaining, next) = (
            result.trim(),
            verification.trim(),
            remaining.trim(),
            next_action.trim(),
        );
        if result.is_empty() || verification.is_empty() {
            return Err(
                "Provide the observed work and verification or specific failed checks.".into(),
            );
        }
        let mut text = format!("{result}\n\n{verification}");
        match status {
            ReportStatus::Completed => {
                if !remaining.is_empty() || !next.is_empty() {
                    return Err("Unmet requirements cannot complete the task. Finish only missing authorized work. If blocked, report the gap and next action as rejected.".into());
                }
                if self.failed_without_check {
                    return Err("The last failed operation still needs verification. Check its outcome by reading the relevant data. Never retry an uncertain effect.".into());
                }
                if !self.unverified.is_empty() {
                    let missing = self.unverified.iter().take(12).collect::<Vec<_>>();
                    let fields = missing
                        .iter()
                        .filter_map(|id| self.changed_fields.get(*id))
                        .flatten()
                        .take(24)
                        .collect::<BTreeSet<_>>();
                    return Err(format!("Read back the created or changed entities by exact IRI before completion: {missing:?}. For individuals request property_iris {fields:?}. Verify actual outputs when requested. Do not recreate them."));
                }
                self.reads.review(tools, &status, can_continue)?;
            }
            ReportStatus::Rejected => {
                if remaining.is_empty() || next.is_empty() {
                    return Err("State the precise unmet requirement and the smallest necessary next action.".into());
                }
                let review = self.reads.review(tools, &status, can_continue);
                if review.is_err() {
                    self.reviewed = true;
                }
                let gap = review?;
                if !self.reviewed && can_continue && gap.is_none() {
                    self.reviewed = true;
                    return Err(crate::ai::functions::specialist_review::review(
                        tools,
                        control_only,
                    ));
                }
                text.push_str(&format!("\n\n{remaining}\n{next}"));
                if let Some(note) = gap {
                    text.push_str(&format!("\n\n{note}"));
                }
            }
        }
        Ok(TaskReport {
            status,
            result: text,
        })
    }
}

pub(super) fn superseded(
    conn: &crate::owl::Connection,
    task: &str,
    start: i64,
) -> Result<bool, String> {
    let snapshot = crate::owl::current_snapshot_tx(conn)?;
    for predicate in [
        "foundation:startedAt",
        "foundation:result",
        "foundation:assignee",
        "foundation:delegatedFromConversation",
    ] {
        if crate::eavto::query::first_by_entity_predicate_as_of(conn, task, predicate, snapshot)
            .map_err(|e| e.to_string())?
            .is_some_and(|t| t.tx > start)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn active(conn: &crate::owl::Connection, task: &str, start: i64) -> Result<(), String> {
    if super::get_iri_property(conn, task, "foundation:hasStatus")
        .map_err(|e| e.to_string())?
        .as_deref()
        != Some("foundation:InProgress")
        || superseded(conn, task, start)?
    {
        return Err("Assignment was stopped or superseded.".into());
    }
    Ok(())
}

// The task catalog is a ceiling. Recheck the live assignment and grant
// before using it. A newly granted tool was not in the original catalog.
pub(crate) fn authorized(
    conn: &crate::owl::Connection,
    task: &str,
    start: i64,
    agent: &str,
    name: &str,
    controls: bool,
) -> Result<(), String> {
    active(conn, task, start)?;
    let scope = crate::ai::tool_scope::load_scope(conn, agent)?;
    if crate::owl::get_all_iri_properties(conn, task, "foundation:assignee")
        .map_err(|e| e.to_string())?
        != [agent]
        || !scope.task_allows(name)
        || (matches!(name, "define_property" | "define_class") && scope.control_only() && !controls)
    {
        return Err("The current assignment no longer permits this action.".into());
    }
    Ok(())
}

impl Assignment {
    pub(crate) async fn ensure_active(
        &self,
        executor: &crate::owl::DbExecutor,
    ) -> Result<(), String> {
        let (task, run) = (self.task.clone(), self.start_tx);
        executor.read(move |db| active(db, &task, run)).await
    }
}

#[cfg(test)]
mod tests;

// @ac foundation:AcceptanceCriterion_1798643381166
// At startup only. The task loop persists call intent before dispatch. If
// execution stops between a possible effect and the terminal transaction,
// restart must not run the original instructions again. Read metadata only.
pub(crate) fn preserve_interrupted(
    conn: &mut crate::owl::Connection,
    task: &str,
) -> Result<bool, String> {
    use crate::owl;
    let Some(origin) = owl::get_iri_property(conn, task, "foundation:delegatedFromConversation")
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    let snapshot = owl::current_snapshot_tx(conn)?;
    let Some(start) = crate::eavto::query::first_by_entity_predicate_as_of(
        conn,
        task,
        "foundation:startedAt",
        snapshot,
    )
    .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    if active(conn, task, start.tx).is_err() {
        return Ok(true);
    }
    let subjects = |prop: &str, id: &str| {
        crate::eavto::query::get_by_predicate_object(conn, prop, id)
            .map(|r| r.triples)
            .map_err(|e| e.to_string())
    };
    let mut possible_effect = false;
    'history: for execution in subjects("foundation:generatedByTask", task)? {
        for msg in subjects("foundation:partOfConversation", &execution.subject)? {
            if msg.tx <= start.tx {
                continue;
            }
            for block in
                owl::get_all_iri_properties(conn, &msg.subject, "foundation:hasContentBlock")
                    .map_err(|e| e.to_string())?
            {
                let Some(name) = owl::get_literal_property(conn, &block, "anthropic:toolName")
                    .map_err(|e| e.to_string())?
                else {
                    continue;
                };
                if name != SUBMIT_TASK_REPORT
                    && (!crate::ai::functions::is_read_only_tool(&name) || name == "unzip_file")
                {
                    possible_effect = true;
                    break 'history;
                }
            }
        }
    }
    if !possible_effect {
        return Ok(false);
    }
    owl::with_transaction(conn, |db| {
        super::set_result(db,task,"A execução foi interrompida após solicitar uma alteração. O efeito não foi confirmado. Confira o histórico da execução e o estado atual antes de prosseguir. Não repita a alteração.")?;
        super::set_status(db, task, "foundation:Rejected")?;
        // No proof of the outcome. A receipt permits verification, not redispatch.
        crate::commands::chat::task_return::enqueue(
            db,
            &origin,
            task,
            start.tx,
            "foundation:Rejected",
        )
    })?;
    Ok(true)
}
