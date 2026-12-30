//! Narrow the existing schema tools for automation control authoring.
//! Authority comes from the assigned task, never from model-supplied arguments.
use super::{batch, class, property, ToolCall, ToolResult};
use crate::ai::{
    providers::ToolDefinition,
    tool_scope::{load_scope, Scope},
};
use crate::owl::{self, Class, Connection};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

#[cfg(test)]
#[path = "control_modeling_tests.rs"]
mod tests;

const ROOT: &str = "foundation:AutomationExecutionControl";
const CLASS_FIELDS: &[&str] = &["iri", "label", "icon", "super_classes"];
const PROPERTY_FIELDS: &[&str] = &["iri", "label", "property_type", "domains", "range"];

pub(crate) fn configured(conn: &Connection, agent: &str) -> Result<bool, String> {
    let key = format!("automationControlModeling:{agent}");
    // Resolve the typed binding, including history. Revoking a binding must
    // never turn outstanding restricted grants into general modeling access.
    let settings =
        owl::historical_literal_subjects(conn, "foundation:settingKey", &key, "xsd:string")
            .map_err(|e| e.to_string())?;
    let setting = match settings.as_slice() {
        [] => return Ok(false),
        [one] => one,
        _ => return Err("Ambiguous automation control scope".into()),
    };
    if owl::get_all_literal_properties(conn, setting, "foundation:settingKey")
        .map_err(|e| e.to_string())?
        != [key]
        || !owl::is_instance_of(conn, setting, "foundation:SoftwareSetting")
        || !only_iri(
            conn,
            setting,
            "foundation:hasStatus",
            "foundation:Completed",
        )
        || owl::get_all_literal_properties(conn, setting, "foundation:settingValue")
            .map_err(|e| e.to_string())?
            != [ROOT]
    {
        return Err("Invalid automation control scope".into());
    }
    Ok(true)
}

fn only_iri(conn: &Connection, iri: &str, field: &str, value: &str) -> bool {
    owl::get_all_iri_properties(conn, iri, field).is_ok_and(|values| values == [value])
}

#[derive(Clone)]
pub(crate) struct TaskControls {
    task: String,
    agent: String,
    // One execution only. No authority from references supplied by another
    // task, uncommitted operations, or a prior conversation.
    created: Arc<Mutex<BTreeSet<String>>>,
}

fn fields(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "define_class" => Some(CLASS_FIELDS),
        "define_property" => Some(PROPERTY_FIELDS),
        _ => None,
    }
}

// @story foundation:UserStory_1780781318336
// @ac foundation:AcceptanceCriterion_1780781724667
// @ac foundation:AcceptanceCriterion_1780781724858
pub(crate) fn task_catalog(
    scope: &Scope,
    task: &str,
    agent: &str,
) -> (Vec<ToolDefinition>, Option<TaskControls>) {
    let mut tools = super::get_tool_definitions();
    tools.retain(|tool| scope.task_allows(&tool.name));
    if !scope.control_only() {
        return (tools, None);
    }
    for tool in &mut tools {
        let Some(keys) = fields(&tool.name) else {
            continue;
        };
        let item = &mut tool.input_schema["properties"]["operations"]["items"];
        item["required"] = json!(keys);
        item["additionalProperties"] = json!(false);
        if let Some(properties) = item["properties"].as_object_mut() {
            properties.retain(|name, _| name == "comment" || keys.contains(&name.as_str()));
        }
        if tool.name == "define_class" {
            item["properties"]["icon"]["description"] = json!("Material Symbols name, e.g. bolt.");
            item["properties"]["super_classes"]["items"]["enum"] = json!([ROOT]);
            item["properties"]["super_classes"]["description"] =
                json!("Sole parent: foundation:AutomationExecutionControl.");
            tool.description =
                "Create a new control class only when no reusable control fits this automation."
                    .into();
        } else {
            item["properties"]["domains"]["description"] =
                json!("Only the new control class created in this task.");
            tool.description = "Create one typed fact per property. Use an xsd scalar or an existing class as range. No updates or formulas.".into();
        }
    }
    (
        tools,
        Some(TaskControls {
            task: task.into(),
            agent: agent.into(),
            created: Default::default(),
        }),
    )
}

impl TaskControls {
    pub(crate) fn handles(&self, name: &str) -> bool {
        fields(name).is_some()
    }

    #[cfg(test)]
    pub(crate) fn execute(
        &self,
        conn: &mut Connection,
        call: &ToolCall,
        app: Option<&tauri::AppHandle>,
    ) -> ToolResult {
        self.execute_observed(conn, call, app, &mut false)
    }

    pub(crate) fn execute_observed(
        &self,
        conn: &mut Connection,
        call: &ToolCall,
        app: Option<&tauri::AppHandle>,
        rolled_back: &mut bool,
    ) -> ToolResult {
        *rolled_back = false;
        let Ok(mut created) = self.created.lock() else {
            return denied("Control ownership unavailable");
        };
        let operations = &call.arguments["operations"];
        let class_call = call.name == "define_class";
        let result = batch::run_atomic_observed(conn, operations, app, rolled_back, |conn, op| {
            if let Err(error) = self.validate(conn, &call.name, op, &created) {
                return denied(error);
            }
            if class_call {
                class::define_class_one(conn, op)
            } else {
                property::define_property_one(conn, op)
            }
        });
        if class_call && result.success {
            for op in operations.as_array().into_iter().flatten() {
                if let Some(iri) = op["iri"].as_str() {
                    created.insert(iri.to_owned());
                }
            }
        }
        result
    }

    // @story foundation:UserStory_1773785262708
    // @traceability-gap missing-ac Scoped creation of automation controls (foundation:Solution_1798584301470).
    // Validate under the same serialized transaction as the ordinary handler.
    fn validate(
        &self,
        conn: &Connection,
        name: &str,
        op: &Value,
        created: &BTreeSet<String>,
    ) -> Result<(), &'static str> {
        let keys = fields(name).ok_or("Not a control modeling operation")?;
        if !owl::is_instance_of(conn, &self.agent, "foundation:SoftwareAgent")
            || !only_iri(
                conn,
                &self.agent,
                "foundation:hasStatus",
                super::delegation::ACTIVE_AGENT,
            )
            || !owl::is_instance_of(conn, &self.task, "foundation:Task")
            || !only_iri(conn, &self.task, "foundation:assignee", &self.agent)
            || !only_iri(
                conn,
                &self.task,
                "foundation:hasStatus",
                "foundation:InProgress",
            )
            || !load_scope(conn, &self.agent).is_ok_and(|s| s.control_only() && s.task_allows(name))
        {
            return Err("An active assigned task and a valid control modeling grant are required");
        }
        let args = op.as_object().ok_or("Expected one control definition")?;
        if args
            .iter()
            .any(|(k, v)| !v.is_null() && k != "comment" && !keys.contains(&k.as_str()))
        {
            return Err("Control definitions cannot change existing schema or define calculations");
        }
        let iri = op["iri"].as_str().ok_or("Provide a new control IRI")?;
        if !iri.strip_prefix("foundation:").is_some_and(identifier)
            || owl::subject_has_any_historical_use(conn, iri).unwrap_or(true)
        {
            return Err("Only unused foundation IRIs may be created. Reuse existing schema without modifying it");
        }
        if name == "define_class" {
            if op["super_classes"] != json!([ROOT])
                || !Class::exists(conn, ROOT)
                || !op["icon"].as_str().is_some_and(identifier)
            {
                return Err("Use only foundation:AutomationExecutionControl as parent and a Material Symbols icon");
            }
            return Ok(());
        }
        let domain = op["domains"][0]
            .as_str()
            .ok_or("Provide the new control class as domain")?;
        if op["domains"] != json!([domain])
            || !created.contains(domain)
            || !only_iri(conn, domain, "rdfs:subClassOf", ROOT)
            || !Class::exists(conn, domain)
            || owl::check_system_locked(conn, domain, None).is_err()
        {
            return Err("Use only a control class created in this task as domain");
        }
        match (op["property_type"].as_str(), op["range"].as_str()) {
            (Some("object"), Some(range)) if Class::exists(conn, range) => Ok(()),
            (
                Some("datatype"),
                Some(
                    "xsd:string" | "xsd:boolean" | "xsd:integer" | "xsd:decimal" | "xsd:date"
                    | "xsd:dateTime" | "xsd:time" | "xsd:double" | "xsd:float",
                ),
            ) => Ok(()),
            _ => Err("Use a typed scalar fact or an object reference to an existing class"),
        }
    }
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
fn denied(error: &str) -> ToolResult {
    ToolResult {
        success: false,
        result: None,
        error: Some(error.into()),
        concept: None,
    }
}
