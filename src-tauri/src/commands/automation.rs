use crate::owl::vocabulary::{rdf, rdfs};
use crate::owl::{
    get_all_iri_properties, get_iri_property, get_literal_property, is_subclass_of, DbExecutor,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassRef {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationRef {
    pub iri: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationGraphNode {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assigned_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assigned_agent_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invokes_process: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_class_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_class_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_class_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_class_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_payload: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub uses_tools: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assigned_to_roles: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assigned_to_users: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub output_classes: Vec<ClassRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timer_cycle: Option<String>,
    #[serde(rename = "isMultiInstance", skip_serializing_if = "Option::is_none")]
    pub is_multi_instance: Option<bool>,
    #[serde(rename = "isSequential", skip_serializing_if = "Option::is_none")]
    pub is_sequential: Option<bool>,
    #[serde(rename = "batchTotal", skip_serializing_if = "Option::is_none")]
    pub batch_total: Option<usize>,
    #[serde(rename = "realType")]
    pub real_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationGraphEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition_expression: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationGraph {
    pub process_label: String,
    pub is_executable: bool,
    pub nodes: Vec<AutomationGraphNode>,
    pub edges: Vec<AutomationGraphEdge>,
    pub sequence_flow_iris: Vec<String>,
}

fn extract_local_name(iri: &str) -> &str {
    iri.rsplit_once(':')
        .map(|(_, local)| local)
        .or_else(|| iri.rsplit_once('#').map(|(_, local)| local))
        .or_else(|| iri.rsplit_once('/').map(|(_, local)| local))
        .unwrap_or(iri)
}

/// Returns the most specific rdf:type IRI among all types declared on a flow node.
///
/// All declared types are filtered to those that are subclasses of
/// `foundation:automation_FlowNode` (concrete, renderable) and then ranked by
/// specificity: if type A is a subclass of type B, A wins. The winner is the leaf
/// in the subClassOf chain among the candidates.
///
/// Returns `Err` when no renderable concrete type is found, which indicates invalid
/// data that must be fixed at the source rather than silently defaulted.
fn most_specific_flow_node_type(conn: &Connection, node_iri: &str) -> Result<String, String> {
    let all_types = get_all_iri_properties(conn, node_iri, rdf::TYPE).map_err(|e| e.to_string())?;

    let mut candidates: Vec<String> = all_types
        .into_iter()
        .filter(|t| is_subclass_of(conn, t, "foundation:automation_FlowNode"))
        .collect();

    if candidates.is_empty() {
        return Err(format!(
            "node {} has no rdf:type that is a subclass of automation_FlowNode — data is invalid",
            node_iri
        ));
    }

    // Keep only the most specific: remove any candidate that has a strictly more
    // specific sibling (i.e. another candidate that is_subclass_of it but is not it).
    let snapshot = candidates.clone();
    candidates.retain(|candidate| {
        !snapshot
            .iter()
            .any(|other| other != candidate && is_subclass_of(conn, other, candidate))
    });

    // After pruning, exactly one leaf should remain in well-formed data.
    // If multiple unrelated leaves remain (parallel roots), take the first
    // alphabetically for determinism — that scenario is itself a data oddity.
    candidates.sort();
    candidates.into_iter().next().ok_or_else(|| {
        format!(
            "node {} has no concrete rdf:type after specificity filtering",
            node_iri
        )
    })
}

/// Resolves the canonical bpmn_* render type for a node by walking rdfs:subClassOf
/// until a class with the "bpmn_" local-name prefix is found.
fn resolve_bpmn_render_type(conn: &Connection, type_iri: &str) -> String {
    let mut visited = std::collections::HashSet::new();
    let mut queue = vec![type_iri.to_string()];
    while let Some(current) = queue.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        let local = extract_local_name(&current);
        if local.starts_with("bpmn_") {
            return local.to_string();
        }
        if let Ok(supers) = get_all_iri_properties(conn, &current, "rdfs:subClassOf") {
            let bpmn_super = supers
                .iter()
                .find(|s| extract_local_name(s).starts_with("bpmn_"));
            if let Some(bpmn) = bpmn_super {
                return extract_local_name(bpmn).to_string();
            }
            for s in supers {
                if s != "owl:Thing" {
                    queue.push(s);
                }
            }
        }
    }
    extract_local_name(type_iri).to_string()
}

fn get_members_by_part_of_process(
    conn: &Connection,
    process_iri: &str,
    is_sequence_flow: bool,
) -> Result<Vec<String>, String> {
    use crate::eavto::query;
    let result = query::get_by_predicate_object(conn, "foundation:partOfProcess", process_iri)
        .map_err(|e| e.to_string())?;
    let mut iris = Vec::new();
    for triple in &result.triples {
        let type_iri = get_iri_property(conn, &triple.subject, rdf::TYPE)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let is_sf = is_subclass_of(conn, &type_iri, "foundation:bpmn_SequenceFlow");
        if is_sf == is_sequence_flow {
            iris.push(triple.subject.clone());
        }
    }
    Ok(iris)
}

pub fn build_automation_graph(
    conn: &rusqlite::Connection,
    automation_iri: &str,
) -> Result<AutomationGraph, String> {
    let process_label = get_literal_property(conn, automation_iri, rdfs::LABEL)
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| automation_iri.to_string());

    let flow_node_iris = get_members_by_part_of_process(conn, automation_iri, false)?;
    let sequence_flow_iris = get_members_by_part_of_process(conn, automation_iri, true)?;

    let mut nodes: Vec<AutomationGraphNode> = Vec::new();
    for node_iri in flow_node_iris {
        let type_iri = most_specific_flow_node_type(conn, &node_iri)?;
        // bpmn_* canonical type sent to the frontend renderer
        let node_type = resolve_bpmn_render_type(conn, &type_iri);
        // concrete local name used for property-specific reads
        let raw_type = extract_local_name(&type_iri).to_string();

        let mut label = get_literal_property(conn, &node_iri, rdfs::LABEL)
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| node_iri.clone());

        let (status, status_color, status_icon) =
            match crate::core_ontology::status::get_entity_status_info(conn, &node_iri) {
                Some((_, label, color, icon)) => (Some(label), color, icon),
                None => (None, None, None),
            };

        let (assigned_agent, assigned_agent_iri) = if raw_type == "automation_AgentTask" {
            let agent_iri = get_iri_property(conn, &node_iri, "foundation:assignedAgent")
                .map_err(|e| e.to_string())?;
            if let Some(iri) = agent_iri {
                let label =
                    get_literal_property(conn, &iri, rdfs::LABEL).map_err(|e| e.to_string())?;
                (label, Some(iri))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let invokes_process = if raw_type == "automation_SubProcess" {
            get_iri_property(conn, &node_iri, "foundation:calledElement")
                .map_err(|e| e.to_string())?
        } else if raw_type == "process_SubProcess" {
            get_iri_property(conn, &node_iri, "foundation:invokesProcess")
                .map_err(|e| e.to_string())?
        } else {
            None
        };

        if let Some(ref process_iri) = invokes_process {
            if let Ok(Some(process_label)) = get_literal_property(conn, process_iri, rdfs::LABEL) {
                label = process_label;
            }
        }

        let (
            input_class_label,
            input_class_icon,
            output_class_label,
            output_class_icon,
            output_classes,
        ) = if raw_type == "automation_SubProcess" {
            let (mut in_lbl, mut in_icon, mut out_lbl, mut out_icon) = (None, None, None, None);
            let mut out_classes: Vec<ClassRef> = Vec::new();

            // Input: from the StartEvent of the called process
            if let Some(ref process_iri) = invokes_process {
                let sub_nodes = get_members_by_part_of_process(conn, process_iri, false)?;
                for sub_iri in &sub_nodes {
                    let sub_is_start = get_all_iri_properties(conn, sub_iri, rdf::TYPE)
                        .map_err(|e| e.to_string())?
                        .iter()
                        .any(|t| {
                            is_subclass_of(conn, t, "foundation:automation_StartEvent")
                                || is_subclass_of(conn, t, "foundation:process_StartEvent")
                        });
                    if sub_is_start {
                        if let Ok(Some(c)) =
                            get_iri_property(conn, sub_iri, "foundation:inputClass")
                        {
                            in_lbl = get_literal_property(conn, &c, rdfs::LABEL)
                                .map_err(|e| e.to_string())?;
                            in_icon = {
                                use crate::eavto::{query, Object};
                                query::get_by_entity_predicate(conn, &c, "foundation:hasIcon")
                                    .map_err(|e| e.to_string())
                                    .map(|r| {
                                        r.triples.into_iter().next().and_then(|t| match t.object {
                                            Object::Iri(icon_iri) => {
                                                crate::owl::icon_iri_to_display(conn, &icon_iri)
                                            }
                                            Object::Literal { value, .. } => {
                                                Some(crate::owl::icon_literal_to_display(&value))
                                            }
                                            _ => None,
                                        })
                                    })?
                            };
                        }
                        break;
                    }
                }
            }

            // Outputs: one handle per Segway, labelled by the triggering EndEvent
            let segway_iris = get_all_iri_properties(conn, &node_iri, "foundation:hasSegway")
                .map_err(|e| e.to_string())?;
            for segway_iri in &segway_iris {
                if let Ok(Some(end_iri)) =
                    get_iri_property(conn, segway_iri, "foundation:segwayFromEndEvent")
                {
                    let end_lbl = get_literal_property(conn, &end_iri, rdfs::LABEL)
                        .map_err(|e| e.to_string())?
                        .unwrap_or_else(|| end_iri.clone());
                    let (lbl, icon) = if let Ok(Some(class_iri)) =
                        get_iri_property(conn, &end_iri, "foundation:outputClass")
                    {
                        let class_lbl = get_literal_property(conn, &class_iri, rdfs::LABEL)
                            .map_err(|e| e.to_string())?
                            .unwrap_or_else(|| class_iri.clone());
                        let i = {
                            use crate::eavto::{query, Object};
                            query::get_by_entity_predicate(conn, &class_iri, "foundation:hasIcon")
                                .map_err(|e| e.to_string())
                                .map(|r| {
                                    r.triples.into_iter().next().and_then(|t| match t.object {
                                        Object::Iri(icon_iri) => {
                                            crate::owl::icon_iri_to_display(conn, &icon_iri)
                                        }
                                        Object::Literal { value, .. } => {
                                            Some(crate::owl::icon_literal_to_display(&value))
                                        }
                                        _ => None,
                                    })
                                })?
                        };
                        (format!("{} ({})", class_lbl, end_lbl), i)
                    } else {
                        (end_lbl, None)
                    };
                    out_classes.push(ClassRef { label: lbl, icon });
                }
            }

            if out_classes.len() == 1 {
                let single = out_classes.remove(0);
                out_lbl = Some(single.label);
                out_icon = single.icon;
            }

            (in_lbl, in_icon, out_lbl, out_icon, out_classes)
        } else {
            let (in_lbl, in_icon) =
                if let Ok(Some(iri)) = get_iri_property(conn, &node_iri, "foundation:inputClass") {
                    let lbl = get_literal_property(conn, &iri, rdfs::LABEL)
                        .map_err(|e| e.to_string())?
                        .unwrap_or_else(|| iri.clone());
                    let icon = {
                        use crate::eavto::{query, Object};
                        query::get_by_entity_predicate(conn, &iri, "foundation:hasIcon")
                            .map_err(|e| e.to_string())
                            .map(|r| {
                                r.triples.into_iter().next().and_then(|t| match t.object {
                                    Object::Iri(icon_iri) => {
                                        crate::owl::icon_iri_to_display(conn, &icon_iri)
                                    }
                                    Object::Literal { value, .. } => Some(value),
                                    _ => None,
                                })
                            })?
                    };
                    (Some(lbl), icon)
                } else {
                    (None, None)
                };
            let (out_lbl, out_icon) = if let Ok(Some(iri)) =
                get_iri_property(conn, &node_iri, "foundation:outputClass")
            {
                let lbl = get_literal_property(conn, &iri, rdfs::LABEL)
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| iri.clone());
                let icon = {
                    use crate::eavto::{query, Object};
                    query::get_by_entity_predicate(conn, &iri, "foundation:hasIcon")
                        .map_err(|e| e.to_string())
                        .map(|r| {
                            r.triples.into_iter().next().and_then(|t| match t.object {
                                Object::Iri(icon_iri) => {
                                    crate::owl::icon_iri_to_display(conn, &icon_iri)
                                }
                                Object::Literal { value, .. } => Some(value),
                                _ => None,
                            })
                        })?
                };
                (Some(lbl), icon)
            } else {
                (None, None)
            };
            (in_lbl, in_icon, out_lbl, out_icon, vec![])
        };

        let message_payload = if raw_type == "automation_NOVAMessageTask" {
            get_literal_property(conn, &node_iri, "foundation:messagePayload")
                .map_err(|e| e.to_string())?
        } else {
            None
        };

        let timer_cycle = if raw_type == "automation_TimerStartEvent" {
            let event_def_iri = get_iri_property(conn, &node_iri, "foundation:eventDefinition")
                .map_err(|e| e.to_string())?;
            if let Some(def_iri) = event_def_iri {
                get_literal_property(conn, &def_iri, "foundation:timeCycle")
                    .map_err(|e| e.to_string())?
            } else {
                None
            }
        } else {
            None
        };

        let (is_multi_instance, is_sequential, batch_total) = if raw_type == "automation_SubProcess"
        {
            let loop_col = get_literal_property(conn, &node_iri, "foundation:loopCollection")
                .map_err(|e| e.to_string())?;
            if loop_col.is_some() {
                let seq_val = get_literal_property(conn, &node_iri, "foundation:isSequential")
                    .map_err(|e| e.to_string())?
                    .map(|v| v != "false");
                (Some(true), seq_val, None)
            } else {
                (None, None, None)
            }
        } else {
            (None, None, None)
        };

        let (uses_tools, assigned_to_roles, assigned_to_users) = if raw_type
            == "automation_UserTask"
        {
            let tool_iris = get_all_iri_properties(conn, &node_iri, "foundation:usesTool")
                .map_err(|e| e.to_string())?;
            let tools: Vec<String> = tool_iris
                .iter()
                .filter_map(|iri| get_literal_property(conn, iri, rdfs::LABEL).ok().flatten())
                .collect();

            let role_iris = get_all_iri_properties(conn, &node_iri, "foundation:assignedToRole")
                .map_err(|e| e.to_string())?;
            let roles: Vec<String> = role_iris
                .iter()
                .filter_map(|iri| get_literal_property(conn, iri, rdfs::LABEL).ok().flatten())
                .collect();

            let user_iris = get_all_iri_properties(conn, &node_iri, "foundation:assignedToUser")
                .map_err(|e| e.to_string())?;
            let users: Vec<String> = user_iris
                .iter()
                .filter_map(|iri| get_literal_property(conn, iri, rdfs::LABEL).ok().flatten())
                .collect();

            (tools, roles, users)
        } else {
            (vec![], vec![], vec![])
        };

        nodes.push(AutomationGraphNode {
            id: node_iri,
            node_type,
            label,
            assigned_agent,
            assigned_agent_iri,
            invokes_process,
            status,
            status_color,
            status_icon,
            input_class_label,
            input_class_icon,
            output_class_label,
            output_class_icon,
            message_payload,
            uses_tools,
            assigned_to_roles,
            assigned_to_users,
            output_classes,
            timer_cycle,
            is_multi_instance,
            is_sequential,
            batch_total,
            real_type: raw_type,
        });
    }

    let mut edges: Vec<AutomationGraphEdge> = Vec::new();
    for (i, flow_iri) in sequence_flow_iris.iter().enumerate() {
        // automation_SequenceFlow uses sourceRef/targetRef;
        // process_SequenceFlow uses process_sourceRef/process_targetRef
        let source = get_iri_property(conn, flow_iri, "foundation:sourceRef")
            .map_err(|e| e.to_string())?
            .or_else(|| {
                get_iri_property(conn, flow_iri, "foundation:process_sourceRef")
                    .ok()
                    .flatten()
            });
        let target = get_iri_property(conn, flow_iri, "foundation:targetRef")
            .map_err(|e| e.to_string())?
            .or_else(|| {
                get_iri_property(conn, flow_iri, "foundation:process_targetRef")
                    .ok()
                    .flatten()
            });

        if let (Some(source), Some(target)) = (source, target) {
            let label =
                get_literal_property(conn, flow_iri, rdfs::LABEL).map_err(|e| e.to_string())?;
            let condition_expression =
                get_literal_property(conn, flow_iri, "foundation:conditionExpression")
                    .map_err(|e| e.to_string())?;

            edges.push(AutomationGraphEdge {
                id: format!("e{}", i + 1),
                source,
                target,
                label,
                condition_expression,
                source_handle: None,
            });
        }
    }

    // Synthetic edges from SubProcess Segways (replace SequenceFlow-based output routing)
    let subprocess_nodes: Vec<&str> = nodes
        .iter()
        .filter(|n| n.node_type == "bpmn_SubProcess")
        .map(|n| n.id.as_str())
        .collect();
    let edge_offset = edges.len();
    for (si, &sp_iri) in subprocess_nodes.iter().enumerate() {
        let segway_iris = get_all_iri_properties(conn, sp_iri, "foundation:hasSegway")
            .map_err(|e| e.to_string())?;
        for (gi, segway_iri) in segway_iris.iter().enumerate() {
            let to_node = get_iri_property(conn, segway_iri, "foundation:segwayToNode")
                .map_err(|e| e.to_string())?;
            let seg_label =
                get_literal_property(conn, segway_iri, rdfs::LABEL).map_err(|e| e.to_string())?;
            if let Some(target) = to_node {
                edges.push(AutomationGraphEdge {
                    id: format!("seg{}_{}", si, gi + edge_offset),
                    source: sp_iri.to_string(),
                    target,
                    label: seg_label,
                    condition_expression: None,
                    source_handle: Some(format!("output-{}", gi)),
                });
            }
        }
    }

    // Synthetic edges from ErrorHandlers attached to nodes in this process
    let node_iris: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let error_edge_offset = edges.len();
    for (ei, &failed_node_iri) in node_iris.iter().enumerate() {
        use crate::eavto::query;
        let handlers =
            query::get_by_predicate_object(conn, "foundation:appliesTo", failed_node_iri)
                .map_err(|e| e.to_string())?;
        for (hi, triple) in handlers.triples.iter().enumerate() {
            let handler_iri = &triple.subject;
            let type_iri = get_iri_property(conn, handler_iri, rdf::TYPE)
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            if type_iri != "foundation:ErrorHandler" {
                continue;
            }
            if let Ok(Some(fallback_iri)) =
                get_iri_property(conn, handler_iri, "foundation:fallbackNode")
            {
                edges.push(AutomationGraphEdge {
                    id: format!("err{}_{}", ei, hi + error_edge_offset),
                    source: failed_node_iri.to_string(),
                    target: fallback_iri,
                    label: Some("on error".to_string()),
                    condition_expression: None,
                    source_handle: Some("error".to_string()),
                });
            }
        }
    }

    let root_type = get_iri_property(conn, automation_iri, rdf::TYPE)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let is_executable = is_subclass_of(conn, &root_type, "foundation:Automation");

    Ok(AutomationGraph {
        process_label,
        is_executable,
        nodes,
        edges,
        sequence_flow_iris,
    })
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1773785262708
// @ac foundation:AcceptanceCriterion_1780672048243
pub async fn automation__get_graph(
    process_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let graph = build_automation_graph(conn, &process_iri)?;
            serde_json::to_string(&graph).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn automation__run(
    automation_iri: String,
    input_iri: Option<String>,
    dry_run: Option<bool>,
    app: AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let dry_run = dry_run.unwrap_or(false);

    executor.read({
        let automation_iri = automation_iri.clone();
        move |conn| {
            get_iri_property(conn, &automation_iri, "foundation:controlClass")
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!(
                    "Automation {} has no controlClass defined and cannot run. Configure controlClass before starting.",
                    automation_iri
                ))
                .map(|_| ())
        }
    }).await?;

    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::process_automation::executor::run_process(
            &app,
            &automation_iri,
            input_iri,
            dry_run,
        )
        .await
        {
            crate::commands::log_backend(
                "error",
                &format!("[automation] Run failed for {}: {}", automation_iri, e),
            );
        }
    });
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn automation__find_for_types(
    type_iris: Vec<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let page_size = limit.unwrap_or(200).max(1).min(500) as i64;
            let page_offset = offset.unwrap_or(0) as i64;

            if type_iris.is_empty() {
                return serde_json::to_string(&Vec::<AutomationRef>::new())
                    .map_err(|e| e.to_string());
            }

            let placeholders: String = type_iris
                .iter()
                .enumerate()
                .map(|(i, _)| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");

            let sql = format!(
                "SELECT DISTINCT a.subject, COALESCE(lbl.object_value, a.subject) AS label
             FROM triples_current a
             JOIN triples_current t
               ON t.subject = a.subject
              AND t.predicate = 'rdf:type'
              AND t.object = 'foundation:Automation'
             LEFT JOIN triples_current lbl
               ON lbl.subject = a.subject
              AND lbl.predicate = 'rdfs:label'
             WHERE a.predicate = 'foundation:inputClass'
               AND a.object IN ({})
             ORDER BY COALESCE(lbl.object_value, a.subject) ASC
             LIMIT ?{} OFFSET ?{}",
                placeholders,
                type_iris.len() + 1,
                type_iris.len() + 2,
            );

            let mut params: Vec<rusqlite::types::Value> = type_iris
                .iter()
                .map(|s| rusqlite::types::Value::Text(s.clone()))
                .collect();
            params.push(rusqlite::types::Value::Integer(page_size));
            params.push(rusqlite::types::Value::Integer(page_offset));

            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let results: Vec<AutomationRef> = stmt
                .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                    Ok(AutomationRef {
                        iri: row.get(0)?,
                        label: row.get(1)?,
                    })
                })
                .map_err(|e| e.to_string())?
                .filter_map(|r| r.ok())
                .collect();

            serde_json::to_string(&results).map_err(|e| e.to_string())
        })
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepExecutionDetail {
    pub iri: String,
    pub node_iri: String,
    pub node_label: String,
    pub node_type: String,
    pub status_label: String,
    pub status_color: Option<String>,
    pub status_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_summary: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub execution_output: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowExecutionDetail {
    pub iri: String,
    pub process_iri: String,
    pub process_label: String,
    pub status_label: String,
    pub status_color: Option<String>,
    pub status_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_instance_iri: Option<String>,
    pub steps: Vec<StepExecutionDetail>,
    pub step_page: StepExecutionPageMetadata,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepExecutionPageMetadata {
    pub total_count: i64,
    pub loaded_count: usize,
    pub next_cursor: Option<crate::core_ontology::automation_execution::ExecutionHistoryCursor>,
    pub has_more: bool,
    pub snapshot_tx: i64,
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn automation__get_execution(
    execution_iri: String,
    snapshot_tx: Option<i64>,
    cursor: Option<crate::core_ontology::automation_execution::ExecutionHistoryCursor>,
    limit: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            if cursor.is_some() && snapshot_tx.is_none() {
                return Err("A continuation cursor requires the original snapshotTx".to_string());
            }
            let snapshot_tx = match snapshot_tx {
                Some(snapshot_tx) => snapshot_tx,
                None => crate::owl::current_snapshot_tx(conn)?,
            };

            let process_iri = crate::owl::get_iri_property_as_of(
                conn,
                &execution_iri,
                "foundation:executesProcess",
                snapshot_tx,
            )
            .map_err(|e| e.to_string())?
            .unwrap_or_default();

            let process_label = crate::owl::get_literal_property_as_of(
                conn,
                &process_iri,
                rdfs::LABEL,
                snapshot_tx,
            )
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| process_iri.clone());

            let (exec_status_label, exec_status_color, exec_status_icon) =
                match crate::owl::get_iri_property_as_of(
                    conn,
                    &execution_iri,
                    "foundation:hasStatus",
                    snapshot_tx,
                )? {
                    Some(status_iri) => crate::core_ontology::status::get_status_info_as_of(
                        conn,
                        &status_iri,
                        snapshot_tx,
                    )?,
                    None => ("Unknown".to_string(), None, None),
                };

            let error_message = crate::owl::get_literal_property_as_of(
                conn,
                &execution_iri,
                "foundation:errorMessage",
                snapshot_tx,
            )?;

            let control_instance_iri = crate::owl::get_iri_property_as_of(
                conn,
                &execution_iri,
                "foundation:controlInstance",
                snapshot_tx,
            )?;

            let (step_page, step_total_count, step_next_cursor, step_has_more, step_snapshot_tx) =
                crate::core_ontology::automation_execution::list_step_executions(
                    conn,
                    &execution_iri,
                    Some(snapshot_tx),
                    cursor,
                    limit.unwrap_or(25),
                )?;

            let mut steps = Vec::new();
            for step_page_item in step_page {
                let step_iri = step_page_item.iri;
                let node_iri = crate::owl::get_iri_property_as_of(
                    conn,
                    &step_iri,
                    "foundation:executesStep",
                    snapshot_tx,
                )?
                .unwrap_or_default();

                let node_label = crate::owl::get_literal_property_as_of(
                    conn,
                    &node_iri,
                    rdfs::LABEL,
                    snapshot_tx,
                )?
                .unwrap_or_else(|| node_iri.clone());

                let node_type = crate::owl::get_all_iri_properties_as_of(
                    conn,
                    &node_iri,
                    rdf::TYPE,
                    snapshot_tx,
                )?
                .into_iter()
                .next()
                .map(|t| extract_local_name(&t).to_string())
                .unwrap_or_default();

                let (step_status_label, step_status_color, step_status_icon) =
                    match step_page_item.status_iri.as_deref() {
                        Some(status_iri) => crate::core_ontology::status::get_status_info_as_of(
                            conn,
                            status_iri,
                            snapshot_tx,
                        )?,
                        None => ("Unknown".to_string(), None, None),
                    };

                let started_at = Some(step_page_item.started_at);

                let finished_at = step_page_item.finished_at;

                let input_context = crate::core_ontology::automation_execution::get_input_context(
                    conn,
                    &step_iri,
                    snapshot_tx,
                )?;
                let execution_summary = crate::owl::get_literal_property_as_of(
                    conn,
                    &step_iri,
                    "foundation:executionSummary",
                    snapshot_tx,
                )?;
                let execution_output =
                    crate::core_ontology::automation_execution::get_execution_output(
                        conn,
                        &step_iri,
                        snapshot_tx,
                    )?;
                let step_error = crate::core_ontology::automation_execution::get_step_error(
                    conn,
                    &step_iri,
                    snapshot_tx,
                )?;

                steps.push(StepExecutionDetail {
                    iri: step_iri,
                    node_iri,
                    node_label,
                    node_type,
                    status_label: step_status_label,
                    status_color: step_status_color,
                    status_icon: step_status_icon,
                    started_at,
                    finished_at,
                    input_context,
                    execution_summary,
                    execution_output,
                    step_error,
                });
            }

            let loaded_step_count = steps.len();
            let detail = WorkflowExecutionDetail {
                iri: execution_iri,
                process_iri,
                process_label,
                status_label: exec_status_label,
                status_color: exec_status_color,
                status_icon: exec_status_icon,
                error_message,
                control_instance_iri,
                steps,
                step_page: StepExecutionPageMetadata {
                    total_count: step_total_count,
                    loaded_count: loaded_step_count,
                    next_cursor: step_next_cursor,
                    has_more: step_has_more,
                    snapshot_tx: step_snapshot_tx,
                },
            };

            serde_json::to_string(&detail).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1773785292592
// @ac foundation:AcceptanceCriterion_1780672049351
// @ac foundation:AcceptanceCriterion_1780672049399
// @ac foundation:AcceptanceCriterion_1780672049449
pub async fn automation__list_executions(
    automation_iri: String,
    range_start: Option<String>,
    range_end: Option<String>,
    snapshot_tx: Option<i64>,
    cursor: Option<crate::core_ontology::automation_execution::ExecutionHistoryCursor>,
    limit: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let page = crate::core_ontology::automation_execution::list_workflow_executions(
                conn,
                &automation_iri,
                range_start.as_deref(),
                range_end.as_deref(),
                snapshot_tx,
                cursor,
                limit.unwrap_or(25),
            )?;
            serde_json::to_string(&page).map_err(|error| error.to_string())
        })
        .await
}

// @story foundation:UserStory_1797089294213
// @ac foundation:AcceptanceCriterion_1797089303774
struct ProcessRunGuard(String);

fn active_processes() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static ACTIVE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

fn claim_process(iri: &str) -> Result<ProcessRunGuard, String> {
    if iri.trim().is_empty() {
        return Err("Process IRI is required".into());
    }
    if !active_processes()
        .lock()
        .map_err(|e| e.to_string())?
        .insert(iri.to_string())
    {
        return Err("Process is already running".into());
    }
    Ok(ProcessRunGuard(iri.to_string()))
}

impl Drop for ProcessRunGuard {
    fn drop(&mut self) {
        active_processes()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn process__execute(app: AppHandle, process_iri: String) -> Result<(), String> {
    let _guard = claim_process(&process_iri)?;
    crate::process_automation::executor::run_process(&app, &process_iri, None, false).await
}

#[cfg(test)]
mod process_command_tests {
    use super::*;

    #[test]
    fn rejects_empty_and_duplicate_runs_and_releases_claim() {
        assert!(claim_process(" ").is_err());
        let guard = claim_process("test:process").unwrap();
        assert!(claim_process("test:process").is_err());
        drop(guard);
        assert!(claim_process("test:process").is_ok());
    }
}
