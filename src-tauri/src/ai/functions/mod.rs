use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub(crate) mod batch;
mod class;
mod class_graph;
pub(crate) mod control_modeling;
pub mod data_sync;
mod definitions;
pub(crate) mod delegation;
mod file;
pub(crate) mod individual;
mod projection;
mod text_page;
pub(crate) use text_page::{read_receipt_projection, text_ref};
mod property;
pub(crate) mod specialist_review;
#[cfg(test)]
mod specialist_balance_tests;
#[cfg(test)]
mod specialist_identity_tests;

pub use definitions::{get_available_tools, get_tool_definitions};
pub(crate) use definitions::ASSERT_STATUS_EXAMPLE;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolTemplate {
    pub name: String,
    pub description: String,
    pub parameters: Vec<Parameter>,
    #[serde(default)]
    pub array_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Parameter {
    pub name: String,
    pub param_type: String,
    pub description: String,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<serde_json::Value>,
}

impl ToolTemplate {
    pub fn to_tool_definition(&self) -> crate::ai::providers::ToolDefinition {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();

        for param in &self.parameters {
            let mut schema = if let Some(custom) = &param.schema {
                custom.clone()
            } else {
                json!({ "type": param.param_type })
            };
            if let Some(obj) = schema.as_object_mut() {
                obj.insert("description".to_string(), json!(param.description));
            }
            properties.insert(param.name.clone(), schema);
            if param.required {
                required.push(param.name.clone());
            }
        }

        let item_schema = json!({
            "type": "object",
            "properties": properties,
            "required": required,
        });

        let input_schema = if self.array_mode {
            json!({
                "type": "object",
                "properties": {
                    "operations": {
                        "type": "array",
                        "items": item_schema,
                        "minItems": 1,
                    }
                },
                "required": ["operations"],
            })
        } else {
            item_schema
        };

        crate::ai::providers::ToolDefinition {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub success: bool,
    pub result: Option<Value>,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concept: Option<Value>,
}

pub fn find_automations_for_types(
    conn: &Connection,
    type_iris: &[String],
) -> Vec<serde_json::Value> {
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for type_iri in type_iris {
        let mut stmt = match conn.prepare(
            "SELECT DISTINCT t.subject FROM triples_current t
             WHERE t.predicate = 'foundation:inputClass'
               AND t.object = ?1",
        ) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let iris: Vec<String> = stmt
            .query_map([type_iri], |row| row.get(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default();
        for iri in iris {
            if seen.contains(&iri) {
                continue;
            }
            let rdf_type = crate::owl::get_iri_property(conn, &iri, "rdf:type")
                .ok()
                .flatten();
            if rdf_type.as_deref() != Some("foundation:Automation") {
                continue;
            }
            let label = crate::owl::get_literal_property(conn, &iri, "rdfs:label")
                .ok()
                .flatten()
                .unwrap_or_else(|| iri.clone());
            seen.insert(iri.clone());
            results.push(serde_json::json!({"iri": iri, "label": label}));
        }
    }
    results
}

pub fn find_related_processes_for_class(
    conn: &Connection,
    class_iri: &str,
) -> Vec<serde_json::Value> {
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut stmt = match conn.prepare(
        "SELECT DISTINCT t.subject FROM triples_current t
         WHERE t.predicate = 'foundation:hasRelatedClass'
           AND t.object = ?1",
    ) {
        Ok(s) => s,
        Err(_) => return results,
    };
    let iris: Vec<String> = stmt
        .query_map([class_iri], |row| row.get(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    for iri in iris {
        if seen.contains(&iri) {
            continue;
        }
        let rdf_type = crate::owl::get_iri_property(conn, &iri, "rdf:type")
            .ok()
            .flatten();
        let is_process_or_automation = matches!(
            rdf_type.as_deref(),
            Some("foundation:Automation") | Some("foundation:Process")
        );
        if !is_process_or_automation {
            continue;
        }
        let label = crate::owl::get_literal_property(conn, &iri, "rdfs:label")
            .ok()
            .flatten()
            .unwrap_or_else(|| iri.clone());
        seen.insert(iri.clone());
        results.push(serde_json::json!({
            "iri": iri,
            "label": label,
            "type": rdf_type,
        }));
    }
    results
}

/// Returns true for tools that are async-native and self-contained (they carry their
/// own AppHandle and call executor.write/read internally). These tools MUST be
/// dispatched outside any executor.write() closure — dispatching them inside would
/// deadlock the write actor. Use `execute_async_tool` for these.
pub fn is_async_tool(name: &str) -> bool {
    matches!(
        name,
        "run_automation"
            | "datasync_create_source"
            | "datasync_run"
            | "datasync_finalize_run"
            | "datasync_retry_transform"
            | "datasync_upsert_item"
            | "datasync_materialize_attachment"
            | "datasync_set_transform"
    )
}

/// Execute an async-tier tool. These tools are self-contained: they receive the
/// AppHandle and manage their own executor.write/read calls internally. This
/// function must be called from an async context (or via Handle::block_on from a
/// non-async context), NEVER from inside an executor.write() closure.
pub async fn execute_async_tool(call: &ToolCall, app: Option<&tauri::AppHandle>) -> ToolResult {
    execute_async_tool_with_idempotency(call, app, None).await
}

pub(crate) async fn execute_async_tool_with_idempotency(
    call: &ToolCall,
    app: Option<&tauri::AppHandle>,
    idempotency_scope: Option<&str>,
) -> ToolResult {
    if call.name == "run_automation" {
        let action_key = idempotency_scope.map(|batch_iri| {
            batch::ingestion_action_context(batch_iri, &call.name, &call.arguments).action_iri
        });
        return run_automation_tool_async(&call.arguments, app, action_key, None).await;
    }

    let is_array_mode = get_available_tools()
        .iter()
        .any(|t| t.name == call.name && t.array_mode);
    let args = if is_array_mode {
        &call.arguments["operations"]
    } else {
        &call.arguments
    };

    match call.name.as_str() {
        "datasync_create_source" => data_sync::datasync_create_source_tool(args, app).await,
        "datasync_run" => data_sync::datasync_run_tool(args, app).await,
        "datasync_finalize_run" => data_sync::datasync_finalize_run_tool(args, app).await,
        "datasync_retry_transform" => data_sync::datasync_retry_transform_tool(args, app).await,
        "datasync_upsert_item" => data_sync::datasync_upsert_item_tool(args, app).await,
        "datasync_materialize_attachment" => {
            data_sync::datasync_materialize_attachment_tool(args, app).await
        }
        "datasync_set_transform" => data_sync::datasync_set_transform_tool(args, app).await,
        _ => ToolResult {
            success: false,
            result: None,
            error: Some(format!(
                "execute_async_tool called with unknown tool: {}",
                call.name
            )),
            concept: None,
        },
    }
}

/// Returns true if the tool name is read-only (no writes, ok to dispatch via the
/// read pool). MCP and other callers can route these to `executor.read()` so they
/// don't queue behind long-running writes — SQLite WAL allows concurrent reads.
pub fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "search"
            | "describe_class"
            | "describe_individual"
            | "describe_property"
            | "class_graph"
            | "read_binary_file"
            | "read_pdf_page"
            | "head_text_file"
            | "read_text_lines"
            | "unzip_file"
            | "read_property_page"
            | "get_automation"
            | "datasync_status"
            | "datasync_list_runs"
            | "datasync_list_raw"
            | "datasync_inspect_raw"
            | "datasync_lookup_sync_target"
    )
}

pub(crate) fn is_ontology_write_tool(name: &str) -> bool {
    matches!(
        name,
        "define_class"
            | "define_property"
            | "assert_individual"
            | "add_property_values"
            | "replace_property_values"
            | "remove_property_values"
            | "clear_property"
            | "retract_individual"
            | "retract_individuals_bulk"
            | "retract_class"
            | "retract_property"
            | "restore_individual"
            | "restore_class"
            | "restore_property"
    )
}

// @ac foundation:AcceptanceCriterion_1798508675475
// Keep external MCP and stored older calls compatible. The list continuation
// requires both grants; ordinary literal paging requires only its own grant.
pub(crate) fn execute_agent_read(
    conn: &Connection,
    call: &ToolCall,
    can_describe: bool,
) -> ToolResult {
    let a = &call.arguments;
    if matches!(call.name.as_str(), "describe_individual" | "describe_class") {
        return projection::describe(conn, call);
    }
    if call.name == "read_property_page" {
        return text_page::read(conn, a, can_describe);
    }
    execute_read_only_tool(conn, call)
}

/// Execute a read-only tool. Caller must guarantee `call.name` is in the
/// read-only set (use `is_read_only_tool`). Uses `&Connection` so it can run
/// on the read pool concurrently with writes.
///
pub fn execute_read_only_tool(conn: &Connection, call: &ToolCall) -> ToolResult {
    let is_array_mode = get_available_tools()
        .iter()
        .any(|t| t.name == call.name && t.array_mode);
    let args = if is_array_mode {
        &call.arguments["operations"]
    } else {
        &call.arguments
    };

    match call.name.as_str() {
        "search" => individual::search(conn, args),
        "describe_class" => class::describe_class(conn, args),
        "describe_individual" => individual::describe_individual(conn, args),
        "describe_property" => property::describe_property(conn, args),
        "class_graph" => class_graph::get_class_graph(conn, args),
        "read_binary_file" => file::read_binary_file(conn, args),
        "read_pdf_page" => file::read_pdf_page(conn, args),
        "head_text_file" => file::head_text_file(conn, args),
        "read_text_lines" => file::read_text_lines(conn, args),
        "unzip_file" => file::unzip_file(conn, args),
        "read_property_page" => individual::read_property_page(conn, args),
        "get_automation" => get_automation_tool(conn, args),
        "datasync_status" => data_sync::datasync_status(conn, args),
        "datasync_list_runs" => data_sync::datasync_list_runs(conn, args),
        "datasync_list_raw" => data_sync::datasync_list_raw(conn, args),
        "datasync_inspect_raw" => data_sync::datasync_inspect_raw(conn, args),
        "datasync_lookup_sync_target" => data_sync::datasync_lookup_sync_target(conn, args),
        _ => ToolResult {
            success: false,
            result: None,
            error: Some(format!(
                "execute_read_only_tool called with non-read tool: {} (use execute_tool instead)",
                call.name,
            )),
            concept: None,
        },
    }
}

pub fn execute_tool(
    conn: &mut Connection,
    call: &ToolCall,
    app: Option<&tauri::AppHandle>,
    conversation_id: Option<&str>,
) -> ToolResult {
    execute_tool_observed(conn, call, app, conversation_id, &mut false)
}

// @ac foundation:AcceptanceCriterion_1798643381166
// This evidence belongs to one local invocation. Never take it from tool
// arguments or include it in the result sent to MCP or a model.
pub(crate) fn execute_tool_observed(
    conn: &mut Connection,
    call: &ToolCall,
    app: Option<&tauri::AppHandle>,
    conversation_id: Option<&str>,
    rolled_back: &mut bool,
) -> ToolResult {
    *rolled_back = false;
    let is_array_mode = get_available_tools()
        .iter()
        .any(|t| t.name == call.name && t.array_mode);
    let args = if is_array_mode {
        &call.arguments["operations"]
    } else {
        &call.arguments
    };

    match call.name.as_str() {
        "define_class" => class::define_class(conn, args, app, rolled_back),
        "define_property" => property::define_property(conn, args, app, rolled_back),
        "assert_individual" => individual::assert_individual(conn, args, app, rolled_back),
        "add_property_values" => individual::add_property_values(conn, args, app),
        "replace_property_values" => individual::replace_property_values(conn, args, app),
        "remove_property_values" => individual::remove_property_values(conn, args, app),
        "clear_property" => individual::clear_property(conn, args, app),
        "retract_individual" => individual::retract_individual(conn, args, app),
        "retract_individuals_bulk" => individual::retract_individuals_bulk(conn, args, app),
        "retract_class" => class::retract_class(conn, args, app),
        "retract_property" => property::retract_property(conn, args, app),
        "restore_individual" => individual::restore_individual(conn, args, app),
        "restore_class" => individual::restore_class(conn, args, app),
        "restore_property" => individual::restore_property(conn, args, app),
        "search" => individual::search(conn, args),
        "describe_class" => class::describe_class(conn, args),
        "describe_individual" => individual::describe_individual(conn, args),
        "describe_property" => property::describe_property(conn, args),
        "class_graph" => class_graph::get_class_graph(conn, args),
        "read_binary_file" => file::read_binary_file(conn, args),
        "read_pdf_page" => file::read_pdf_page(conn, args),
        "head_text_file" => file::head_text_file(conn, args),
        "read_text_lines" => file::read_text_lines(conn, args),
        "unzip_file" => file::unzip_file(conn, args),
        "read_property_page" => individual::read_property_page(conn, args),
        "attach_file_to_individual" => file::attach_file_to_individual(conn, args),
        "get_automation" => get_automation_tool(conn, args),
        "run_automation" => run_automation_tool(conn, args, app),
        "list_blackboard_widgets" => list_blackboard_widgets_tool(conn, args, conversation_id),
        "add_widget_to_blackboard" => {
            add_widget_to_blackboard_tool(conn, args, app, conversation_id)
        }
        "remove_widget_from_blackboard" => remove_widget_from_blackboard_tool(conn, args, app),
        "datasync_status" => data_sync::datasync_status(conn, args),
        "datasync_list_runs" => data_sync::datasync_list_runs(conn, args),
        "datasync_list_raw" => data_sync::datasync_list_raw(conn, args),
        "datasync_inspect_raw" => data_sync::datasync_inspect_raw(conn, args),
        "datasync_lookup_sync_target" => data_sync::datasync_lookup_sync_target(conn, args),
        "datasync_mark_raw_error" => data_sync::datasync_mark_raw_error(conn, args),
        "datasync_requeue_deferred" => data_sync::datasync_requeue_deferred(conn, args),
        _ => ToolResult {
            success: false,
            result: None,
            error: Some(format!("Unknown tool: {}", call.name)),
            concept: None,
        },
    }
}

fn get_automation_tool(conn: &rusqlite::Connection, args: &Value) -> ToolResult {
    let automation_iri = match args["automation_iri"].as_str() {
        Some(iri) if !iri.is_empty() => iri,
        _ => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("automation_iri is required".to_string()),
                concept: None,
            }
        }
    };

    let graph = match crate::commands::automation::build_automation_graph(conn, automation_iri) {
        Ok(g) => g,
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(e),
                concept: None,
            }
        }
    };

    let mut lines = vec![
        format!("# Automation: {}", graph.process_label),
        format!("IRI: {}", automation_iri),
        String::new(),
        "## Flow Nodes".to_string(),
    ];

    for node in &graph.nodes {
        lines.push(format!(
            "- [{}] {} ({})",
            node.node_type, node.label, node.id
        ));
        if let Some(ref agent) = node.assigned_agent {
            lines.push(format!("  assigned_agent: {}", agent));
        }
        for role in &node.assigned_to_roles {
            lines.push(format!("  assigned_to_role: {}", role));
        }
        for user in &node.assigned_to_users {
            lines.push(format!("  assigned_to_user: {}", user));
        }
        if !node.uses_tools.is_empty() {
            lines.push(format!("  uses_tools: {}", node.uses_tools.join(", ")));
        }
        if let Some(ref lbl) = node.input_class_label {
            lines.push(format!("  input: {}", lbl));
        }
        if let Some(ref lbl) = node.output_class_label {
            lines.push(format!("  output: {}", lbl));
        }
        for c in &node.output_classes {
            lines.push(format!("  output: {}", c.label));
        }
        if let Some(ref proc_iri) = node.invokes_process {
            lines.push(format!("  calls: {}", proc_iri));
        }
    }

    lines.push(String::new());
    lines.push("## Sequence Flows".to_string());

    for edge in &graph.edges {
        lines.push(format_automation_edge(edge));
    }

    ToolResult {
        success: true,
        result: Some(Value::String(lines.join("\n"))),
        error: None,
        concept: None,
    }
}

fn format_automation_edge(edge: &crate::commands::automation::AutomationGraphEdge) -> String {
    let condition = edge
        .condition_expression
        .as_deref()
        .map(|c| format!(" [if: {}]", c))
        .unwrap_or_default();
    format!("- {} → {}{}", edge.source, edge.target, condition)
        + if edge.source_handle.as_deref() == Some("error") {
            " [on error]"
        } else {
            ""
        }
}

#[cfg(test)]
mod automation_edge_format_tests {
    use super::*;
    #[test]
    fn distinguishes_normal_and_error_routes() {
        let mut edge = crate::commands::automation::AutomationGraphEdge {
            id: "test".into(),
            source: "a".into(),
            target: "b".into(),
            label: None,
            condition_expression: Some("ready".into()),
            source_handle: None,
        };
        assert_eq!(format_automation_edge(&edge), "- a → b [if: ready]");
        edge.source_handle = Some("error".into());
        assert_eq!(
            format_automation_edge(&edge),
            "- a → b [if: ready] [on error]"
        );
    }
}

fn run_automation_tool(
    conn: &Connection,
    args: &Value,
    app: Option<&tauri::AppHandle>,
) -> ToolResult {
    let app = match app {
        Some(app) => app.clone(),
        None => return tool_error("run_automation requires a running Foundation app"),
    };
    let invocation = match validate_automation_invocation(conn, args) {
        Ok(invocation) => invocation,
        Err(error) => return tool_error(error),
    };
    let ingestion_action_key =
        batch::active_ingestion_idempotency().map(|context| context.action_iri);
    tauri::async_runtime::spawn(async move {
        let result = if let Some(idempotency_key) = ingestion_action_key {
            crate::process_automation::executor::run_process_with_idempotency_key(
                &app,
                &invocation.automation_iri,
                invocation.input_iri,
                invocation.dry_run,
                &idempotency_key,
            )
            .await
        } else {
            crate::process_automation::executor::run_process(
                &app,
                &invocation.automation_iri,
                invocation.input_iri,
                invocation.dry_run,
            )
            .await
        };
        if let Err(e) = result {
            crate::commands::log_backend(
                "error",
                &format!(
                    "[run_automation] Error running {}: {}",
                    invocation.automation_iri, e
                ),
            );
        }
    });

    ToolResult {
        success: true,
        result: None,
        error: None,
        concept: None,
    }
}

#[derive(Clone)]
struct AutomationInvocation {
    automation_iri: String,
    input_iri: Option<String>,
    dry_run: bool,
}

#[cfg(test)]
pub(crate) fn validate_automation_fixture(conn: &Connection, args: &Value) -> Result<(), String> {
    validate_automation_invocation(conn, args).map(|_| ())
}

fn validate_automation_invocation(
    conn: &Connection,
    args: &Value,
) -> Result<AutomationInvocation, String> {
    // @story foundation:UserStory_1775163742776
    // @ac foundation:AcceptanceCriterion_1780779963828
    use crate::owl::{
        find_entities_with_property, get_iri_property, get_literal_property, Individual,
    };

    let automation_iri = args["automation_iri"]
        .as_str()
        .filter(|iri| !iri.is_empty())
        .ok_or_else(|| "automation_iri is required".to_string())?
        .to_string();
    let input_iri = args["input_iri"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);

    let automation = Individual::get(conn, &automation_iri)
        .map_err(|error| format!("Failed to look up '{automation_iri}': {error}"))?
        .ok_or_else(|| format!("'{automation_iri}' not found in the ontology."))?;
    let types: Vec<String> = automation
        .types
        .iter()
        .map(|kind| kind.iri.clone())
        .collect();
    if !types.iter().any(|kind| kind == "foundation:Automation") {
        let type_list = if types.is_empty() {
            "none".to_string()
        } else {
            types.join(", ")
        };
        return Err(format!(
            "'{automation_iri}' cannot be executed: it is not an Automation (found types: {type_list}). Only instances of foundation:Automation can be run with this tool."
        ));
    }

    let input_class_iri: Option<String> = (|| -> Option<String> {
        let node_iris =
            find_entities_with_property(conn, "foundation:partOfProcess", &automation_iri).ok()?;
        for node_iri in &node_iris {
            let node_type = get_iri_property(conn, node_iri, "rdf:type").ok()??;
            if node_type.ends_with("automation_StartEvent") {
                if let Some(class_iri) =
                    get_iri_property(conn, node_iri, "foundation:inputClass").ok()?
                {
                    return Some(class_iri);
                }
            }
        }
        None
    })();

    if let Some(class_iri) = input_class_iri {
        let class_label = get_literal_property(conn, &class_iri, "rdfs:label")
            .ok()
            .flatten()
            .unwrap_or_else(|| class_iri.clone());
        let provided_iri = input_iri.as_deref().ok_or_else(|| {
            format!("This automation requires an input of type '{class_label}' but no input_iri was provided.")
        })?;
        let individual = Individual::get(conn, provided_iri)
            .map_err(|error| {
                format!("Failed to look up input individual '{provided_iri}': {error}")
            })?
            .ok_or_else(|| {
                format!("Input individual '{provided_iri}' not found in the ontology.")
            })?;
        if !individual.types.iter().any(|kind| kind.iri == class_iri) {
            let actual_label = if individual.types.is_empty() {
                "unknown".to_string()
            } else {
                individual
                    .types
                    .iter()
                    .map(|kind| kind.label.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            return Err(format!(
                "Type mismatch: automation expects input of type '{class_label}' but '{provided_iri}' is of type '{actual_label}'."
            ));
        }
    }

    Ok(AutomationInvocation {
        automation_iri,
        input_iri,
        dry_run,
    })
}

fn run_automation_tool_async<'a>(
    args: &'a Value,
    app: Option<&'a tauri::AppHandle>,
    idempotency_key: Option<String>,
    automatic_data_source: Option<String>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult> + Send + 'a>> {
    Box::pin(async move {
        use tauri::Manager;

        let Some(app) = app.cloned() else {
            return tool_error("run_automation requires a running Foundation app");
        };
        let executor = app.state::<crate::owl::DbExecutor>().inner().clone();
        let args = args.clone();
        let invocation = match executor
            .read(move |conn| validate_automation_invocation(conn, &args))
            .await
        {
            Ok(invocation) => invocation,
            Err(error) => return tool_error(error),
        };
        let task = tauri::async_runtime::spawn(async move {
            if let Some(source) = automatic_data_source {
                let raw = invocation.input_iri.ok_or("Automatic transform requires a RAW")?;
                crate::process_automation::executor::run_process_for_automatic_datasync(
                    &app, &invocation.automation_iri, raw, source,
                ).await
            } else if let Some(idempotency_key) = idempotency_key {
                crate::process_automation::executor::run_process_with_idempotency_key(
                    &app,
                    &invocation.automation_iri,
                    invocation.input_iri,
                    invocation.dry_run,
                    &idempotency_key,
                )
                .await
            } else {
                crate::process_automation::executor::run_process(
                    &app,
                    &invocation.automation_iri,
                    invocation.input_iri,
                    invocation.dry_run,
                )
                .await
            }
        });
        let result = match task.await {
            Ok(result) => result,
            Err(error) => Err(format!("Automation task ended unexpectedly: {error}")),
        };
        match result {
            Ok(()) => ToolResult {
                success: true,
                result: Some(json!({"completed": true})),
                error: None,
                concept: None,
            },
            Err(error) => tool_error(error),
        }
    })
}

fn tool_error(error: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        result: None,
        error: Some(error.into()),
        concept: None,
    }
}

fn resolve_blackboard_iri_for_tool(
    conn: &mut Connection,
    args: &Value,
    conversation_id: Option<&str>,
) -> Result<String, String> {
    if let Some(b) = args["blackboard_iri"].as_str().filter(|s| !s.is_empty()) {
        return Ok(b.to_string());
    }
    let conv = args["conversation_iri"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| conversation_id.map(String::from));
    crate::commands::widget::resolve_blackboard_iri(conn, conv.as_deref())
}

fn list_blackboard_widgets_tool(
    conn: &mut Connection,
    args: &Value,
    conversation_id: Option<&str>,
) -> ToolResult {
    // @story foundation:UserStory_1776965080707
    // @ac foundation:AcceptanceCriterion_1780780685971
    // @ac foundation:AcceptanceCriterion_1780780686044
    // @ac foundation:AcceptanceCriterion_1780780686154
    // @ac foundation:AcceptanceCriterion_1780780686223
    let bb_iri = match resolve_blackboard_iri_for_tool(conn, args, conversation_id) {
        Ok(b) => b,
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(e),
                concept: None,
            }
        }
    };

    let limit = args
        .get("limit")
        .and_then(|v| v.as_i64())
        .unwrap_or(500)
        .max(1)
        .min(2000);
    let offset = args
        .get("offset")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        .max(0);

    let widgets = match crate::commands::widget::owl_get_widgets_for_blackboard_bounded(
        conn, &bb_iri, limit, offset,
    ) {
        Ok(w) => w,
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(e),
                concept: None,
            }
        }
    };

    let list: Vec<Value> = widgets
        .iter()
        .map(|w| {
            serde_json::json!({
                "widget_iri": w.id,
                "widget_type": w.widget_type,
                "entity_iri": w.entity_id,
            })
        })
        .collect();

    ToolResult {
        success: true,
        result: Some(Value::Array(list)),
        error: None,
        concept: None,
    }
}

fn add_widget_to_blackboard_tool(
    conn: &mut Connection,
    args: &Value,
    app: Option<&tauri::AppHandle>,
    conversation_id: Option<&str>,
) -> ToolResult {
    if args["blackboard_iri"]
        .as_str()
        .filter(|id| !id.is_empty() && *id != crate::commands::widget::DEFAULT_BLACKBOARD_IRI)
        .is_some()
    {
        return tool_error("Only the default blackboard accepts new widgets.");
    }
    // @story foundation:UserStory_1776965080780
    // @ac foundation:AcceptanceCriterion_1780780686277
    // @ac foundation:AcceptanceCriterion_1780780686335
    // @ac foundation:AcceptanceCriterion_1780780686389
    // @ac foundation:AcceptanceCriterion_1780780686458
    // @ac foundation:AcceptanceCriterion_1780780686524
    use crate::commands::widget::{
        owl_get_widgets_for_blackboard, owl_insert_widget, resolve_widget_type, Position, Widget,
        WindowState,
    };
    use tauri::Emitter;

    let entity_iri = match args["entity_iri"].as_str().filter(|s| !s.is_empty()) {
        Some(e) => e.to_string(),
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("entity_iri is required".to_string()),
                concept: None,
            }
        }
    };

    let bb_iri = match resolve_blackboard_iri_for_tool(conn, args, conversation_id) {
        Ok(b) => b,
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(e),
                concept: None,
            }
        }
    };

    let requested_type = args["widget_type"].as_str().unwrap_or("").to_string();

    // Check for existing widget for same entity on this blackboard
    match owl_get_widgets_for_blackboard(conn, &bb_iri) {
        Ok(existing) => {
            if let Some(w) = existing.into_iter().find(|w| w.entity_id == entity_iri) {
                return ToolResult {
                    success: true,
                    result: Some(
                        serde_json::json!({ "widget_iri": w.id, "widget_type": w.widget_type, "entity_iri": w.entity_id, "reused": true }),
                    ),
                    error: None,
                    concept: None,
                };
            }
        }
        Err(e) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(e),
                concept: None,
            }
        }
    }

    let widget_type = resolve_widget_type(conn, &entity_iri, &requested_type);
    let spec_template_iri =
        crate::commands::widget::resolve_widget_spec_template(conn, &entity_iri, &widget_type);

    let valid_types = match crate::commands::widget::try_blackboard__list_widget_types(conn) {
        Ok(types) => types,
        Err(error) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(error),
                concept: None,
            };
        }
    };
    let (default_width, default_height, default_width_role) =
        match valid_types.into_iter().find(|t| t.id == widget_type) {
            Some(t) => (
                crate::commands::widget::width_for_role(&t.default_width_role)
                    .expect("blackboard__list_widget_types only returns valid width roles"),
                t.default_height,
                t.default_width_role,
            ),
            None => {
                return ToolResult {
                    success: false,
                    result: None,
                    error: Some(format!("Invalid widget type: {}", widget_type)),
                    concept: None,
                }
            }
        };

    let sanitized_entity = entity_iri.replace([':', '/', '#', ' '], "_");
    let sanitized_bb = bb_iri.replace([':', '/', '#', ' '], "_");
    let widget = Widget {
        id: format!("foundation:Widget_{widget_type}_{sanitized_entity}_{sanitized_bb}"),
        widget_type: widget_type.clone(),
        entity_id: entity_iri.clone(),
        position: Position { x: 100.0, y: 100.0 },
        width: default_width,
        default_width_role,
        height: default_height,
        window_state: WindowState::Normal,
        blackboard_iri: bb_iri,
        system_managed: false,
        spec_template_iri,
        content: None,
    };

    if let Err(e) = owl_insert_widget(conn, &widget) {
        return ToolResult {
            success: false,
            result: None,
            error: Some(e),
            concept: None,
        };
    }

    if let Some(app) = app {
        app.emit("widget-added", widget.clone()).ok();
    }

    ToolResult {
        success: true,
        result: Some(
            serde_json::json!({ "widget_iri": widget.id, "widget_type": widget.widget_type, "entity_iri": widget.entity_id, "reused": false }),
        ),
        error: None,
        concept: None,
    }
}

fn remove_widget_from_blackboard_tool(
    conn: &mut Connection,
    args: &Value,
    app: Option<&tauri::AppHandle>,
) -> ToolResult {
    // @story foundation:UserStory_1776965080806
    // @ac foundation:AcceptanceCriterion_1780780686697
    // @ac foundation:AcceptanceCriterion_1780780686741
    // @ac foundation:AcceptanceCriterion_1780780686782
    // @ac foundation:AcceptanceCriterion_1780780686821
    // @ac foundation:AcceptanceCriterion_1780780686861
    use crate::commands::widget::owl_delete_widget;
    use tauri::Emitter;

    let widget_iri = match args["widget_iri"].as_str().filter(|s| !s.is_empty()) {
        Some(w) => w.to_string(),
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("widget_iri is required".to_string()),
                concept: None,
            }
        }
    };

    if let Err(e) = owl_delete_widget(conn, &widget_iri) {
        return ToolResult {
            success: false,
            result: None,
            error: Some(e),
            concept: None,
        };
    }

    if let Some(app) = app {
        app.emit("widget-removed", widget_iri.clone()).ok();
    }

    ToolResult {
        success: true,
        result: Some(serde_json::json!({ "removed": widget_iri })),
        error: None,
        concept: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::owl::{Property, PropertyType};

    // ---- connections via define_property + define_class ----

    #[test]
    fn test_learn_concept_with_connections_creates_object_properties() {
        let mut conn = setup_test_db();

        let props_call = ToolCall {
            name: "define_property".to_string(),
            arguments: serde_json::json!({
                "operations": [
                    {"iri": "foundation:worksAt", "label": "works at", "property_type": "object"},
                    {"iri": "foundation:reportsTo", "label": "reports to", "property_type": "object", "range": "foundation:Employee"}
                ]
            }),
        };
        assert!(execute_tool(&mut conn, &props_call, None, None).success);

        let call = ToolCall {
            name: "define_class".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:Employee",
                    "label": "Employee",
                    "icon": "https://example.com/icon.svg",
                    "super_classes": ["owl:Thing"],
                    "add_properties": ["foundation:worksAt", "foundation:reportsTo"]
                }]
            }),
        };
        let result = execute_tool(&mut conn, &call, None, None);
        assert!(
            result.success,
            "define_class with connections should succeed: {:?}",
            result.error
        );

        let works_at = Property::get(&conn, "foundation:worksAt").unwrap().unwrap();
        assert_eq!(works_at.property_type, PropertyType::ObjectProperty);
        assert!(works_at.domains.iter().any(|d| d == "foundation:Employee"));

        let reports_to = Property::get(&conn, "foundation:reportsTo")
            .unwrap()
            .unwrap();
        assert_eq!(reports_to.property_type, PropertyType::ObjectProperty);
        assert!(reports_to.ranges.iter().any(|r| r == "foundation:Employee"));
    }

    // ---- calculated fields via define_property + define_class ----

    #[test]
    fn test_learn_concept_with_calculated_fields_creates_properties() {
        let mut conn = setup_test_db();

        let props_call = ToolCall {
            name: "define_property".to_string(),
            arguments: serde_json::json!({
                "operations": [
                    {"iri": "foundation:width", "label": "width", "property_type": "datatype"},
                    {"iri": "foundation:height", "label": "height", "property_type": "datatype"},
                    {"iri": "foundation:area", "label": "area", "property_type": "datatype", "formula": "{{foundation:width}} * {{foundation:height}}"}
                ]
            }),
        };
        assert!(execute_tool(&mut conn, &props_call, None, None).success);

        let call = ToolCall {
            name: "define_class".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:Rectangle",
                    "label": "Rectangle",
                    "icon": "https://example.com/icon.svg",
                    "super_classes": ["owl:Thing"],
                    "add_properties": ["foundation:width", "foundation:height", "foundation:area"]
                }]
            }),
        };
        let result = execute_tool(&mut conn, &call, None, None);
        assert!(
            result.success,
            "define_class with calculated fields should succeed: {:?}",
            result.error
        );

        let width = Property::get(&conn, "foundation:width").unwrap().unwrap();
        assert_eq!(width.property_type, PropertyType::DatatypeProperty);

        let area = Property::get(&conn, "foundation:area").unwrap().unwrap();
        assert_eq!(area.property_type, PropertyType::DatatypeProperty);

        let stored = crate::eavto::query::get_by_entity_predicate(
            &conn,
            "foundation:area",
            "foundation:formula",
        )
        .unwrap();
        assert!(
            !stored.triples.is_empty(),
            "Formula triple should be stored"
        );
        assert_eq!(
            stored.triples[0].object.as_literal().unwrap(),
            "{{foundation:width}} * {{foundation:height}}"
        );
    }

    #[test]
    fn test_learn_concept_property_domain_set_to_concept() {
        let mut conn = setup_test_db();

        let props_call = ToolCall {
            name: "define_property".to_string(),
            arguments: serde_json::json!({
                "operations": [{"iri": "foundation:boxSize", "label": "size", "property_type": "datatype"}]
            }),
        };
        assert!(execute_tool(&mut conn, &props_call, None, None).success);

        let call = ToolCall {
            name: "define_class".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:Box",
                    "label": "Box",
                    "icon": "https://example.com/icon.svg",
                    "super_classes": ["owl:Thing"],
                    "add_properties": ["foundation:boxSize"]
                }]
            }),
        };
        execute_tool(&mut conn, &call, None, None);

        let prop = Property::get(&conn, "foundation:boxSize").unwrap().unwrap();
        assert!(
            prop.domains.iter().any(|d| d == "foundation:Box"),
            "Domain should be set to concept IRI, got: {:?}",
            prop.domains
        );
    }

    #[test]
    fn test_define_property_circular_formula_is_rejected() {
        let mut conn = setup_test_db();

        let call = ToolCall {
            name: "define_property".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:selfRef",
                    "label": "self ref",
                    "property_type": "datatype",
                    "range": "xsd:decimal",
                    "unit": "unit:Meter",
                    "formula": "{{foundation:selfRef}} + 1"
                }]
            }),
        };
        let result = execute_tool(&mut conn, &call, None, None);
        assert!(!result.success, "Circular formula should be rejected");
        let err = result.error.unwrap();
        assert!(
            err.contains("Circular"),
            "Expected circular dependency error, got: {err}"
        );
    }

    // ---- define_class upsert: adding properties to existing class ----

    #[test]
    fn test_update_concept_adds_calculated_fields() {
        let mut conn = setup_test_db();

        let radius_call = ToolCall {
            name: "define_property".to_string(),
            arguments: serde_json::json!({
                "operations": [{"iri": "foundation:radius", "label": "radius", "property_type": "datatype"}]
            }),
        };
        assert!(execute_tool(&mut conn, &radius_call, None, None).success);

        let create_call = ToolCall {
            name: "define_class".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:Circle",
                    "label": "Circle",
                    "icon": "https://example.com/icon.svg",
                    "super_classes": ["owl:Thing"],
                    "add_properties": ["foundation:radius"]
                }]
            }),
        };
        execute_tool(&mut conn, &create_call, None, None);

        let circ_call = ToolCall {
            name: "define_property".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:circumference",
                    "label": "circumference",
                    "property_type": "datatype",
                    "formula": "{{foundation:radius}} * 6"
                }]
            }),
        };
        assert!(execute_tool(&mut conn, &circ_call, None, None).success);

        let update_call = ToolCall {
            name: "define_class".to_string(),
            arguments: serde_json::json!({
                "operations": [{
                    "iri": "foundation:Circle",
                    "add_properties": ["foundation:circumference"]
                }]
            }),
        };
        let result = execute_tool(&mut conn, &update_call, None, None);
        assert!(
            result.success,
            "updating concept with new property should succeed: {:?}",
            result.error
        );

        let prop = Property::get(&conn, "foundation:circumference")
            .unwrap()
            .unwrap();
        assert_eq!(prop.property_type, PropertyType::DatatypeProperty);

        let stored = crate::eavto::query::get_by_entity_predicate(
            &conn,
            "foundation:circumference",
            "foundation:formula",
        )
        .unwrap();
        assert!(
            !stored.triples.is_empty(),
            "Formula triple should be stored"
        );
    }
}
