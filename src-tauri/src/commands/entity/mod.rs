use crate::owl::{self, Class, Connection, DbExecutor, Individual, Object, Property};
use serde::Serialize;
use std::collections::HashMap;
use tauri::{Emitter, Manager, State};

mod individual;
mod calculations;
mod symmetric;
#[cfg(test)]
mod default_tests;

fn is_false(value: &bool) -> bool { !*value }

fn enqueue_formula_jobs<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    jobs: Vec<crate::commands::formula_worker::NewFormulaRecalcJob>,
) {
    if jobs.is_empty() {
        return;
    }
    let worker = app.state::<crate::commands::formula_worker::FormulaWorker>();
    for job in jobs {
        if let Err(error) = worker.enqueue(job, vec![], vec![]) {
            crate::commands::log_backend("error", &format!("formula job enqueue failed: {error}"));
        }
    }
}

fn decode_write_tx_range(value: &str) -> Result<(i64, i64), String> {
    let [before_tx, after_tx]: [i64; 2] =
        serde_json::from_str(value).map_err(|error| error.to_string())?;
    Ok((before_tx, after_tx))
}

fn remove_iri_property_value(
    conn: &mut Connection,
    entity_id: &str,
    property_iri: &str,
    value_iri: &str,
) -> Result<bool, String> {
    let current_values = crate::owl::get_all_iri_properties(conn, entity_id, property_iri)
        .map_err(|error| error.to_string())?;
    if !current_values.iter().any(|current| current == value_iri) {
        return Ok(false);
    }

    Individual::remove_iri_value(conn, entity_id, property_iri, value_iri, "user")
        .map_err(|error| error.to_string())?;
    Ok(true)
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub group: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_broken_ref: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_literal: Option<bool>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GraphLink {
    pub source: String,
    pub target: String,
    pub label: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityData {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub comment: Option<String>,

    pub types: Vec<crate::owl::Thing>,
    pub super_classes: Vec<crate::owl::Thing>,
    pub sub_classes: Vec<crate::owl::Thing>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disjoint_groups: Vec<DisjointGroup>,
    pub instances: Vec<crate::owl::Thing>,

    pub is_class: bool,
    pub is_locked: bool,
    pub allowed_statuses: Vec<StatusInfo>,

    pub properties: Vec<PropertyValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspector_property_order: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property_order_fingerprint: Option<String>,
    pub backlinks: Vec<PropertyValue>,
    pub status: Option<StatusInfo>,
    pub required_fields: Vec<String>,

    pub nodes: Vec<GraphNode>,
    pub links: Vec<GraphLink>,

    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related_processes: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub applicable_automations: Vec<serde_json::Value>,

    /// MAX(tx) at the moment this entity was loaded. The frontend must pass this value
    /// as `snapshot_tx` to every `inspector__get_backlink_page` call so the "load more"
    /// pages see the same membership set as the initial snapshot.
    pub snapshot_tx: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisjointGroup {
    pub kind: String,
    pub members: Vec<crate::owl::Thing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct StatusInfo {
    pub iri: String,
    pub label: String,
    pub icon: Option<String>,
    pub color: Option<String>,
}

/// Composite keyset cursor emitted by backlink pagination.
/// Shape on the wire: `{ "last_tx": <i64>, "subject": "<IRI>" }`.
/// The frontend must echo both fields verbatim as `after_tx`/`after_subject` to
/// `inspector__get_backlink_page` for the next page.
#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BacklinkCursor {
    pub last_tx: i64,
    pub subject: String,
}

#[derive(Debug, Serialize, Clone)]
#[cfg_attr(test, derive(Default))]
#[serde(rename_all = "camelCase")]
pub struct PropertyValue {
    pub property: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub property_label: String,
    pub property_comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_eligible: Option<bool>,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_entity_kind: Option<crate::core_ontology::entity_kind::EntityKind>,
    pub value_label: Option<String>,
    pub value_icon: Option<String>,
    pub is_object_property: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub is_symmetric: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation_direction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symmetric_next_cursor: Option<String>,
    pub source_class: Option<String>,
    pub source_class_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_class_icon: Option<String>,
    pub unit: Option<String>,
    pub unit_label: Option<String>,
    pub datatype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_status: Option<StatusInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_total: Option<usize>,
    /// Composite keyset cursor for the first "load more" call on this backlink group.
    /// Shape: `{ "last_tx": i64, "subject": String }` — the `last_tx` and `subject`
    /// of the PAGE_SIZE-th item in the `last_tx DESC, subject ASC` order.
    /// `None` when the group fits entirely in the snapshot page (no "load more").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backlink_next_cursor: Option<BacklinkCursor>,
    /// Stable value-key cursor bound to this entity, property, and snapshot.
    /// `None` when the property fits in the initial snapshot page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property_next_cursor: Option<crate::owl::PropertyValueCursor>,
    pub is_calculated: bool,
    pub is_query_property: bool,
    pub formula_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calculation_state: Option<String>,
    pub is_empty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_class_iri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_class_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_class_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_info: Option<FileInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_behavior_rules: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_config: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_property_picker: Option<bool>,
    /// True when the value shown is a mask, not the stored value
    /// (`foundation:isSecret`). The real value comes only from a dedicated reveal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_secret: Option<bool>,
    /// IRI of the parent property this one depends on (`foundation:dependsOnProperty`).
    /// The inspector hides this field until the parent has a value, then renders it
    /// directly below the parent. `None` for an independent property.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on_property: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub file_path: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<i64>,
    pub file_type_iri: Option<String>,
}

/// Search for instances by label and property values
#[tauri::command]
#[allow(non_snake_case)]
pub async fn owl__search_entities(
    query: String,
    limit: Option<usize>,
    type_iri: Option<String>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let limit = limit.unwrap_or(100);
    let candidates = if type_iri.is_none() {
        crate::core_ontology::search::prepare_global_text_candidates(&query, limit, 0).await
    } else if let Some(class_iri) = type_iri.as_deref().filter(|iri| *iri != "owl:Class") {
        crate::core_ontology::search::prepare_class_text_candidates(&query, class_iri, limit).await
    } else {
        None
    };
    executor
        .read(move |conn| {
            let results = if type_iri.as_deref() == Some("owl:Class") {
                crate::core_ontology::search::search_classes(conn, &query, limit)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|r| crate::core_ontology::search::SearchResult {
                        id: r.id,
                        label: r.label,
                        icon: r.icon,
                        entity_type: "class".to_string(),
                        matched_properties: vec![],
                        class_type: None,
                        status: None,
                    })
                    .collect()
            } else if let Some(ref class_iri) = type_iri {
                let tokens: Vec<String> =
                    query.split_whitespace().map(|s| s.to_lowercase()).collect();
                let indexed = match candidates {
                    Some(candidates) => crate::core_ontology::search::search_class_candidates(
                        conn, candidates, class_iri, &query, limit,
                    ).map_err(|e| e.to_string())?,
                    None => None,
                };
                match indexed {
                    Some(results) => results,
                    None => crate::core_ontology::search::search(
                        conn, &tokens, None, Some(class_iri.as_str()), None, false, limit, 0,
                    ).map_err(|e| e.to_string())?.0,
                }
            } else {
                let search = match candidates {
                    Some(candidates) => {
                        crate::core_ontology::search::search_instances_with_candidates(
                            conn,
                            &query,
                            limit,
                            Some(candidates),
                        )
                    }
                    None => crate::core_ontology::search::search_instances(conn, &query, limit),
                };
                search.map_err(|e| e.to_string())?
            };
            serde_json::to_string(&results).map_err(|e| e.to_string())
        })
        .await
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BacklinkPageItem {
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_entity_kind: Option<crate::core_ontology::entity_kind::EntityKind>,
    pub value_label: Option<String>,
    pub value_icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_status: Option<StatusInfo>,
}

/// Returns a keyset-paginated page of backlink subjects for a given entity + predicate +
/// source_class group, as-of `snapshot_tx`. Ordered by `last_tx DESC, subject ASC` —
/// consistent total order that avoids gaps when multiple backlinks share the same `last_tx`.
/// Membership is frozen at `snapshot_tx`. Response: `{ items, next_cursor, has_more }`.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn inspector__get_backlink_page(
    entity_iri: String,
    predicate: String,
    source_class: Option<String>,
    after_tx: Option<i64>,
    after_subject: Option<String>,
    snapshot_tx: i64,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    const PAGE_SIZE: usize = 5;
    executor
        .read(move |conn| {
            let after_cursor = match (after_tx, after_subject) {
                (Some(tx), Some(subj)) => Some((tx, subj)),
                _ => None,
            };
            let mut page = crate::eavto::query::get_backlinks_page(
                conn,
                &entity_iri,
                &predicate,
                source_class.as_deref(),
                after_cursor,
                PAGE_SIZE + 1,
                snapshot_tx,
            )
            .map_err(|e| e.to_string())?;

            let has_more = page.len() > PAGE_SIZE;
            page.truncate(PAGE_SIZE);

            let next_cursor: Option<BacklinkCursor> = if has_more {
                page.last().map(|(subj, tx)| BacklinkCursor {
                    last_tx: *tx,
                    subject: subj.clone(),
                })
            } else {
                None
            };

            let subjects: Vec<String> = page.into_iter().map(|(iri, _)| iri).collect();

            let things = crate::owl::Thing::get_batch(conn, &subjects);
            let entity_kinds =
                crate::core_ontology::entity_kind::resolve_entity_kinds(conn, &subjects)
                    .map_err(|e| e.to_string())?;

            let status_iris =
                crate::owl::get_first_iri_property_batch(conn, &subjects, "foundation:hasStatus")
                    .unwrap_or_default();

            let unique_status_iris: Vec<String> = status_iris
                .values()
                .cloned()
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();

            let mut status_cache: std::collections::HashMap<String, StatusInfo> =
                std::collections::HashMap::new();
            for status_iri in unique_status_iris {
                if crate::owl::is_instance_of(conn, &status_iri, "foundation:Status") {
                    let thing = crate::owl::Thing::get(conn, &status_iri);
                    let (icon, color) =
                        crate::core_ontology::status::resolve_status_appearance(conn, &status_iri);
                    status_cache.insert(
                        status_iri.clone(),
                        StatusInfo {
                            iri: status_iri,
                            label: thing.label,
                            icon,
                            color,
                        },
                    );
                }
            }

            let items: Vec<BacklinkPageItem> = subjects
                .iter()
                .map(|iri| {
                    let thing = things
                        .get(iri)
                        .cloned()
                        .unwrap_or_else(|| crate::owl::Thing::get(conn, iri));
                    let value_status = status_iris
                        .get(iri)
                        .and_then(|siri| status_cache.get(siri))
                        .cloned();
                    BacklinkPageItem {
                        value: iri.clone(),
                        value_entity_kind: entity_kinds.get(iri).copied(),
                        value_label: Some(thing.label),
                        value_icon: thing.icon,
                        value_status,
                    }
                })
                .collect();

            let response = serde_json::json!({
                "items": items,
                "next_cursor": next_cursor,
                "has_more": has_more,
            });
            serde_json::to_string(&response).map_err(|e| e.to_string())
        })
        .await
}

/// Item returned by `inspector__get_property_value_page`, covering both IRI-valued and
/// literal-valued properties with a single unified shape.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PropertyPageItem {
    /// True for IRI/blank (object property), false for literals.
    pub is_object_property: bool,
    /// IRI string for object properties; lexical value string for literals.
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_entity_kind: Option<crate::core_ontology::entity_kind::EntityKind>,
    /// Resolved label for the target entity (object properties only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_label: Option<String>,
    /// Icon for the target entity (object properties only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_icon: Option<String>,
    /// `foundation:hasStatus` info for the target entity (object properties only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_status: Option<StatusInfo>,
    /// XSD datatype IRI (literal properties only, e.g. `xsd:string`, `xsd:integer`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub datatype: Option<String>,
    /// BCP-47 language tag (literal properties only, when present).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Returns a keyset-paginated page of forward property values for a given entity + predicate,
/// as-of `snapshot_tx`, ordered by the natural property value key.
/// Covers both IRI-valued (object) and literal-valued properties.
/// Response: `{ items, next_cursor, has_more, snapshot_tx }`.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn inspector__get_property_value_page(
    entity_iri: String,
    predicate: String,
    cursor: Option<crate::owl::PropertyValueCursor>,
    snapshot_tx: i64,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    const PAGE_SIZE: usize = 5;
    executor
        .read(move |conn| {
            let page = crate::owl::get_property_values_page(
                conn,
                &entity_iri,
                &predicate,
                PAGE_SIZE,
                snapshot_tx,
                cursor.as_ref(),
            )
            .map_err(|e| e.to_string())?;

            let iri_rows: Vec<String> = page
                .items
                .iter()
                .filter_map(|row| row.object.as_iri().map(str::to_string))
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();

            let things = if iri_rows.is_empty() {
                std::collections::HashMap::new()
            } else {
                crate::owl::Thing::get_batch(conn, &iri_rows)
            };
            let entity_kinds =
                crate::core_ontology::entity_kind::resolve_entity_kinds(conn, &iri_rows)
                    .map_err(|e| e.to_string())?;

            let status_iris = if iri_rows.is_empty() {
                std::collections::HashMap::new()
            } else {
                crate::owl::get_first_iri_property_batch(conn, &iri_rows, "foundation:hasStatus")
                    .unwrap_or_default()
            };

            let unique_status_iris: Vec<String> = status_iris
                .values()
                .cloned()
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();

            let mut status_cache: std::collections::HashMap<String, StatusInfo> =
                std::collections::HashMap::new();
            for status_iri in unique_status_iris {
                if crate::owl::is_instance_of(conn, &status_iri, "foundation:Status") {
                    let thing = crate::owl::Thing::get(conn, &status_iri);
                    let (icon, color) =
                        crate::core_ontology::status::resolve_status_appearance(conn, &status_iri);
                    status_cache.insert(
                        status_iri.clone(),
                        StatusInfo {
                            iri: status_iri,
                            label: thing.label,
                            icon,
                            color,
                        },
                    );
                }
            }

            let items: Vec<PropertyPageItem> = page
                .items
                .iter()
                .map(|row| {
                    let is_object = row.object.as_iri().is_some();
                    if is_object {
                        let iri = row.object.as_iri().unwrap_or_default().to_string();
                        let thing = things
                            .get(&iri)
                            .cloned()
                            .unwrap_or_else(|| crate::owl::Thing::get(conn, &iri));
                        let value_status = status_iris
                            .get(&iri)
                            .and_then(|siri| status_cache.get(siri))
                            .cloned();
                        PropertyPageItem {
                            is_object_property: true,
                            value_entity_kind: entity_kinds.get(&iri).copied(),
                            value: iri,
                            value_label: Some(thing.label),
                            value_icon: thing.icon,
                            value_status,
                            datatype: None,
                            language: None,
                        }
                    } else {
                        let language = match &row.object {
                            crate::owl::Object::Literal { language, .. } => language.clone(),
                            _ => None,
                        };
                        PropertyPageItem {
                            is_object_property: false,
                            value: row.object.as_literal().unwrap_or_default(),
                            value_entity_kind: None,
                            value_label: None,
                            value_icon: None,
                            value_status: None,
                            datatype: row.object.datatype().map(str::to_string),
                            language,
                        }
                    }
                })
                .collect();

            let response = serde_json::json!({
                "items": items,
                "next_cursor": page.next_cursor,
                "has_more": page.has_more,
                "snapshot_tx": page.snapshot_tx,
            });
            serde_json::to_string(&response).map_err(|e| e.to_string())
        })
        .await
}

/// Reads only requested forward property values for a semantic widget from one revision.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__get_entity_property_snapshot<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    entity_iri: String,
    property_iris: Vec<String>,
    property_projections: Option<HashMap<String, Vec<String>>>,
    snapshot_tx: Option<i64>,
    page_size: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| owl::with_read_snapshot(conn, |conn, _| {
            let mut snapshot =
                crate::core_ontology::semantic_widget_data::get_entity_property_snapshot(
                    conn,
                    &entity_iri,
                    &property_iris,
                    snapshot_tx,
                    page_size.unwrap_or(20),
                    property_projections.as_ref(),
                )?;
            let worker = app.try_state::<crate::commands::formula_worker::FormulaWorker>();
            let query = app.try_state::<crate::commands::query_worker::QueryWorker>();
            let mut view = calculations::Projection::new(conn, worker.as_deref(), snapshot.snapshot_tx).with_query_worker(query.as_deref());
            for page in &mut snapshot.properties {
                view.page(page);
            }
            serde_json::to_string(&snapshot).map_err(|error| error.to_string())
        }))
        .await
}

/// Reads the next page of one semantic widget property at its original revision.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__get_entity_property_page(
    app: tauri::AppHandle,
    entity_iri: String,
    property_iri: String,
    projection_property_iris: Option<Vec<String>>,
    cursor: Option<crate::owl::PropertyValueCursor>,
    snapshot_tx: i64,
    page_size: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| owl::with_read_snapshot(conn, |conn, _| {
            let mut page =
                crate::core_ontology::semantic_widget_data::get_property_page_with_projection(
                    conn,
                    &entity_iri,
                    &property_iri,
                    page_size.unwrap_or(20),
                    snapshot_tx,
                    cursor.as_ref(),
                    projection_property_iris.as_deref(),
                )?;
            let worker = app.try_state::<crate::commands::formula_worker::FormulaWorker>();
            let query = app.try_state::<crate::commands::query_worker::QueryWorker>();
            calculations::Projection::new(conn, worker.as_deref(), snapshot_tx).with_query_worker(query.as_deref()).page(&mut page);
            serde_json::to_string(&page).map_err(|error| error.to_string())
        }))
        .await
}

/// Reads and filters one or more entity-linked record collections at a shared snapshot.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__get_entity_records_page(
    app: tauri::AppHandle,
    request: crate::core_ontology::semantic_widget_data::EntityRecordsPageRequest,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| owl::with_read_snapshot(conn, |conn, _| {
            let mut page = crate::core_ontology::semantic_widget_data::get_entity_records_page(
                conn, &request,
            )?;
            let worker = app.try_state::<crate::commands::formula_worker::FormulaWorker>();
            let query = app.try_state::<crate::commands::query_worker::QueryWorker>();
            let mut projection = calculations::Projection::new(conn, worker.as_deref(), page.snapshot_tx).with_query_worker(query.as_deref());
            for info in &mut page.sources {
                if request.sources.iter().any(|source| source.alias == info.alias
                    && source.direction.as_deref() != Some("incoming")) {
                    info.calculation_state = projection.state(&page.entity_iri, &info.property_iri);
                }
            }
            projection.rows(&mut page.rows, &request.sources);
            serde_json::to_string(&page).map_err(|error| error.to_string())
        }))
        .await
}

// @story foundation:UserStory_1797091167719
// @ac foundation:AcceptanceCriterion_1797091225840
/// Returns the properties applicable to the outputProperty picker of a FlowNode.
///
/// Resolution chain:
///   node_iri --foundation:partOfProcess--> Automation
///   Automation --foundation:controlClass--> controlClass (owl:Class)
///   Result = properties whose rdfs:domain ⊑ controlClass (including superclasses)
///
/// Returns empty list (not an error) when controlClass cannot be resolved.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn inspector__get_applicable_properties(
    node_iri: String,
    limit: Option<usize>,
    offset: Option<usize>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let automation_iri =
                crate::owl::get_iri_property(conn, &node_iri, "foundation:partOfProcess")
                    .map_err(|e| e.to_string())?;

            let control_class_iri = automation_iri.as_deref().and_then(|auto_iri| {
                crate::owl::get_iri_property(conn, auto_iri, "foundation:controlClass")
                    .ok()
                    .flatten()
            });

            if control_class_iri.is_none() {
                let result = serde_json::json!({
                    "controlClass": null,
                    "controlClassResolved": false,
                    "properties": []
                });
                return serde_json::to_string(&result).map_err(|e| e.to_string());
            }

            let control_class_iri = control_class_iri.unwrap();

            let ancestor_iris = crate::owl::Class::get_ancestor_iris(conn, &control_class_iri)
                .map_err(|e| e.to_string())?;

            // bounded-por-natureza; keyset-tx não agrega (não é append-no-topo)
            let page_size = limit.unwrap_or(500).max(1).min(1000);
            let page_offset = offset.unwrap_or(0);

            let raw_props = crate::owl::Class::get_properties_for_domain_classes_bounded(
                conn,
                &ancestor_iris,
                &[],
                page_size,
                page_offset,
            )
            .map_err(|e| e.to_string())?;

            let properties: Vec<serde_json::Value> = raw_props
                .into_iter()
                .map(|(iri, label, icon, range, property_type)| {
                    serde_json::json!({
                        "iri": iri,
                        "label": label,
                        "icon": icon,
                        "range": range,
                        "propertyType": property_type
                    })
                })
                .collect();

            let result = serde_json::json!({
                "controlClass": control_class_iri,
                "controlClassResolved": true,
                "properties": properties
            });

            serde_json::to_string(&result).map_err(|e| e.to_string())
        })
        .await
}

fn apply_property_presentations(
    conn: &Connection,
    properties: &mut [PropertyValue],
    backlinks: &mut [PropertyValue],
) -> owl::Result<usize> {
    use crate::core_ontology::property_configuration::property_presentation;
    use std::collections::hash_map::Entry;

    // The same predicate can appear in many rows of a single snapshot.
    let mut presentations = HashMap::new();
    for value in properties.iter_mut().chain(backlinks) {
        let presentation = match presentations.entry(value.property.as_str()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                entry.insert(property_presentation(conn, value.property.as_str())?)
            }
        };
        value.presentation.clone_from(&presentation.mode);
        value.language.clone_from(&presentation.language);
    }
    Ok(presentations.len())
}

/// Get entity data with its complete neighborhood for visualization
#[tauri::command]
#[allow(non_snake_case)]
pub async fn inspector__get_entity(
    app: tauri::AppHandle,
    refresh: Option<bool>,
    entity_id: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let t0 = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!("[CMD] inspector__get_entity({entity_id})"),
    );
    let entity_id_log = entity_id.clone();
    // Keep the popularity update asynchronous; the central index worker
    // batches both the persisted counter and the corresponding Tantivy refresh.
    if !refresh.unwrap_or(false) {
        crate::search::track_access(&entity_id);
    }

    let entity_id_for_read = entity_id.clone();
    let app_for_read = app.clone();
    let result = executor
        .read(move |conn| {
            let t_read = std::time::Instant::now();
            owl::with_read_snapshot(conn, |conn, snapshot_tx| {

                let groups = owl::load_graph_node_groups(conn);
                let t2 = std::time::Instant::now();

                let mut data = if let Some(class) =
                    Class::get(conn, &entity_id_for_read).map_err(|e| e.to_string())?
                {
                    get_class_data(conn, &entity_id_for_read, groups, class)?
                } else if let Some(individual) =
                    Individual::get(conn, &entity_id_for_read).map_err(|e| e.to_string())?
                {
                    individual::get_individual_data(
                        conn,
                        &entity_id_for_read,
                        groups,
                        individual,
                        snapshot_tx,
                    )?
                } else {
                    return Err(format!(
                        "Entity {} not found or unknown type",
                        entity_id_for_read
                    ));
                };
                symmetric::consolidate(conn, &entity_id_for_read, snapshot_tx, data.is_class, &mut data.properties)?;
                if !data.is_class {
                    let formula = app_for_read.try_state::<crate::commands::formula_worker::FormulaWorker>();
                    let query = app_for_read.try_state::<crate::commands::query_worker::QueryWorker>();
                    let mut projection = calculations::Projection::new(conn, formula.as_deref(), snapshot_tx).with_query_worker(query.as_deref());
                    for property in &mut data.properties {
                        if property.calculation_state.is_some() {
                            property.calculation_state = projection.state(&entity_id_for_read, &property.property);
                        }
                    }
                }
                let entity_loaded = std::time::Instant::now();
                if data.is_class {
                    let order = crate::core_ontology::inspector_property_order::for_class(
                        conn,
                        &entity_id_for_read,
                    )?;
                    let class_order = order.property_iris;
                    data.inspector_property_order = Some(class_order.clone());
                    data.property_order_fingerprint = Some(order.schema_fingerprint);
                    let positions: HashMap<&str, usize> = class_order
                        .iter()
                        .enumerate()
                        .map(|(index, property)| (property.as_str(), index))
                        .collect();
                    data.properties.sort_by_key(|property| {
                        positions
                            .get(property.property.as_str())
                            .copied()
                            .unwrap_or(usize::MAX)
                    });
                } else {
                    let property_order = crate::core_ontology::inspector_property_order::for_types(
                        conn,
                        &data
                            .types
                            .iter()
                            .map(|type_info| type_info.iri.clone())
                            .collect::<Vec<_>>(),
                    )?
                    .into_iter()
                    .enumerate()
                    .map(|(index, property)| (property, index))
                    .collect::<HashMap<_, _>>();
                    data.properties.sort_by_key(|property| {
                        property_order
                            .get(&property.property)
                            .copied()
                            .unwrap_or(usize::MAX)
                    });
                }
                let property_order_finished = std::time::Instant::now();
                let presentation_rows = data.properties.len() + data.backlinks.len();
                let presentation_predicates =
                    apply_property_presentations(conn, &mut data.properties, &mut data.backlinks)
                        .map_err(|error| error.to_string())?;
                data.snapshot_tx = snapshot_tx;
                let t3 = std::time::Instant::now();

                let json = serde_json::to_string(&data).map_err(|e| e.to_string());
                let t4 = std::time::Instant::now();

                crate::commands::logging::log_backend(
                    "DEBUG",
                    &format!(
                        "[INSPECTOR] get_entity({entity_id_for_read}) \
                read_wait={}ms groups={}ms data={}ms serialize={}ms total={}ms \
                entity_load={}ms property_order={}ms presentation={}ms presentation_rows={presentation_rows} presentation_predicates={presentation_predicates}",
                        t_read.duration_since(t0).as_millis(),
                        t2.duration_since(t_read).as_millis(),
                        t3.duration_since(t2).as_millis(),
                        t4.duration_since(t3).as_millis(),
                        t4.duration_since(t0).as_millis(),
                        entity_loaded.duration_since(t2).as_millis(),
                        property_order_finished.duration_since(entity_loaded).as_millis(),
                        t3.duration_since(property_order_finished).as_millis(),
                    ),
                );

                json
            })
        })
        .await;
    crate::commands::logging::log_backend(
        "DEBUG",
        &format!(
            "[INSPECTOR] get_entity({}) total_async={}ms",
            entity_id_log,
            t0.elapsed().as_millis()
        ),
    );
    let mut entity_data: serde_json::Value = serde_json::from_str(&result?)
        .map_err(|error| format!("Failed to decode entity data: {error}"))?;
    if let Some(properties) = entity_data
        .get_mut("properties")
        .and_then(serde_json::Value::as_array_mut)
    {
        for property in properties {
            let Some(property_iri) = property.get("property").and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            if let Some(worker) = app.try_state::<crate::commands::formula_worker::FormulaWorker>()
            {
                let computed = property.get("calculationState").is_some_and(|state| state.is_string());
                let phase = computed.then(|| worker.field_phase(&entity_id, property_iri)).flatten();
                let error = worker.formula_error(&entity_id, property_iri);
                if let Some(state) = phase {
                    property["calculationState"] = serde_json::Value::String(state.into());
                }
                if let Some(error) = error.filter(|_| !matches!(phase, Some("running" | "pending"))) {
                    property["formulaError"] = serde_json::Value::String(error);
                }
            }
        }
    }
    serde_json::to_string(&entity_data).map_err(|error| error.to_string())
}

/// Returns the GraphNodeType configuration stored in the ontology.
/// The frontend uses this to map group discriminators to visual styles.
#[tauri::command]
#[allow(non_snake_case)]
pub async fn graph__get_node_type_config(
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let configs = owl::get_graph_node_type_config(conn);
            serde_json::to_string(&configs).map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn inspector__save_property_order(
    class_iri: String,
    property_iris: Vec<String>,
    schema_fingerprint: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let order = crate::core_ontology::inspector_property_order::save(
                conn,
                &class_iri,
                property_iris,
                &schema_fingerprint,
            )?;
            serde_json::to_string(&order).map_err(|error| error.to_string())
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__clear_property(
    entity_id: String,
    property_iri: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    let property_iri_clone = property_iri.clone();
    let tx_range = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let before_tx = crate::owl::current_snapshot_tx(conn)?;
            Individual::clear_property(conn, &entity_id_clone, &property_iri_clone, "user")
                .map_err(|e| e.to_string())?;
            let after_tx = crate::owl::current_snapshot_tx(conn)?;
            serde_json::to_string(&[before_tx, after_tx]).map_err(|error| error.to_string())
        })
        .await?;
    let (before_tx, after_tx) = decode_write_tx_range(&tx_range)?;
    let job_ids = crate::commands::formula_worker::create_instance_recalc_jobs_for_change(
        &executor,
        &entity_id,
        &property_iri,
        before_tx,
        after_tx,
    )
    .await?;
    enqueue_formula_jobs(&app, job_ids);
    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__update_property(
    entity_id: String,
    property_iri: String,
    value: String,
    datatype: Option<String>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    update_property_with_formula_hook(entity_id, property_iri, value, datatype, &app, &executor).await
}

pub(crate) async fn update_property_with_formula_hook<R: tauri::Runtime>(
    entity_id: String,
    property_iri: String,
    value: String,
    datatype: Option<String>,
    app: &tauri::AppHandle<R>,
    executor: &DbExecutor,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    let property_iri_clone = property_iri.clone();
    let is_property_formula =
        property_iri == "foundation:formula" || property_iri == "foundation:aggregation";
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            if !value.is_empty() {
                let effective_datatype = datatype.unwrap_or_else(|| {
                    Property::get(conn, &property_iri_clone)
                        .ok()
                        .flatten()
                        .and_then(|p| p.ranges.into_iter().find(|r| r.starts_with("xsd:")))
                        .unwrap_or_else(|| "xsd:string".to_string())
                });
                let individual = Individual::new(&entity_id_clone);
                individual
                    .add_property(
                        conn,
                        &property_iri_clone,
                        vec![Object::Literal {
                            value,
                            datatype: Some(effective_datatype),
                            language: None,
                        }],
                        "user",
                    )
                    .map_err(|e| e.to_string())?;
            }
            Ok(String::new())
        })
        .await?;
    let jobs = if is_property_formula {
        let worker = app.state::<crate::commands::formula_worker::FormulaWorker>();
        worker.cancel_property(&entity_id);
        vec![
            crate::commands::formula_worker::cancel_and_create_property_job(executor, &entity_id)
                .await?,
        ]
    } else {
        crate::commands::formula_worker::create_instance_recalc_jobs(
            executor,
            &entity_id,
            &property_iri,
        )
        .await?
    };
    enqueue_formula_jobs(app, jobs);
    crate::realtime::emit_entity_updated(app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__set_literal_values(
    entity_id: String,
    property_iri: String,
    values: Vec<String>,
    datatype: Option<String>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    let property_iri_clone = property_iri.clone();
    let is_property_formula =
        property_iri == "foundation:formula" || property_iri == "foundation:aggregation";
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let effective_datatype = datatype.unwrap_or_else(|| {
                Property::get(conn, &property_iri_clone)
                    .ok()
                    .flatten()
                    .and_then(|property| {
                        property
                            .ranges
                            .into_iter()
                            .find(|range| range.starts_with("xsd:"))
                    })
                    .unwrap_or_else(|| "xsd:string".to_string())
            });
            let literal_values = values
                .into_iter()
                .map(|value| Object::Literal {
                    value,
                    datatype: Some(effective_datatype.clone()),
                    language: None,
                })
                .collect();
            Individual::new(&entity_id_clone)
                .replace_property_literals(conn, &property_iri_clone, literal_values, "user")
                .map_err(|error| error.to_string())?;
            Ok(String::new())
        })
        .await?;
    let jobs = if is_property_formula {
        let worker = app.state::<crate::commands::formula_worker::FormulaWorker>();
        worker.cancel_property(&entity_id);
        vec![
            crate::commands::formula_worker::cancel_and_create_property_job(&executor, &entity_id)
                .await?,
        ]
    } else {
        crate::commands::formula_worker::create_instance_recalc_jobs(
            &executor,
            &entity_id,
            &property_iri,
        )
        .await?
    };
    enqueue_formula_jobs(&app, jobs);
    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__set_references(
    entity_id: String,
    property_iri: String,
    iris: Vec<String>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    let property_iri_clone = property_iri.clone();
    let tx_range = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let before_tx = crate::owl::current_snapshot_tx(conn)?;
            Individual::clear_property(conn, &entity_id_clone, &property_iri_clone, "user")
                .map_err(|e| e.to_string())?;
            if !iris.is_empty() {
                let individual = Individual::new(&entity_id_clone);
                let values: Vec<owl::Object> = iris.into_iter().map(owl::Object::Iri).collect();
                individual
                    .add_property(conn, &property_iri_clone, values, "user")
                    .map_err(|e| e.to_string())?;
            }
            let after_tx = crate::owl::current_snapshot_tx(conn)?;
            serde_json::to_string(&[before_tx, after_tx]).map_err(|error| error.to_string())
        })
        .await?;
    let (before_tx, after_tx) = decode_write_tx_range(&tx_range)?;
    let job_ids = crate::commands::formula_worker::create_instance_recalc_jobs_for_change(
        &executor,
        &entity_id,
        &property_iri,
        before_tx,
        after_tx,
    )
    .await?;
    enqueue_formula_jobs(&app, job_ids);
    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__add_property_value(
    entity_id: String,
    property_iri: String,
    value_iri: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    let property_iri_clone = property_iri.clone();
    let tx_range = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let before_tx = crate::owl::current_snapshot_tx(conn)?;
            symmetric::ensure_add_allowed(conn, &entity_id_clone, &property_iri_clone, &value_iri, before_tx)?;
            Individual::add_iri_value(
                conn,
                &entity_id_clone,
                &property_iri_clone,
                &value_iri,
                "user",
            )
            .map_err(|e| e.to_string())?;
            let after_tx = crate::owl::current_snapshot_tx(conn)?;
            serde_json::to_string(&[before_tx, after_tx]).map_err(|error| error.to_string())
        })
        .await?;
    let (before_tx, after_tx) = decode_write_tx_range(&tx_range)?;
    let jobs = crate::commands::formula_worker::create_instance_recalc_jobs_for_change(
        &executor,
        &entity_id,
        &property_iri,
        before_tx,
        after_tx,
    )
    .await?;
    enqueue_formula_jobs(&app, jobs);
    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__remove_property_value(
    entity_id: String,
    property_iri: String,
    value_iri: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    let property_iri_clone = property_iri.clone();
    let removal_result = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let before_tx = crate::owl::current_snapshot_tx(conn)?;
            let removed =
                remove_iri_property_value(conn, &entity_id_clone, &property_iri_clone, &value_iri)?;
            let after_tx = crate::owl::current_snapshot_tx(conn)?;
            serde_json::to_string(&(removed, before_tx, after_tx))
                .map_err(|error| error.to_string())
        })
        .await?;
    let (removed, before_tx, after_tx): (bool, i64, i64) =
        serde_json::from_str(&removal_result).map_err(|error| error.to_string())?;

    if removed {
        let jobs = crate::commands::formula_worker::create_instance_recalc_jobs_for_change(
            &executor,
            &entity_id,
            &property_iri,
            before_tx,
            after_tx,
        )
        .await?;
        enqueue_formula_jobs(&app, jobs);
    }

    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__update_status(
    entity_id: String,
    status_iri: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let individual = Individual::new(&entity_id_clone);
            individual
                .add_property(
                    conn,
                    "foundation:hasStatus",
                    vec![Object::Iri(status_iri)],
                    "user",
                )
                .map_err(|e| e.to_string())?;
            Ok("updated".to_string())
        })
        .await?;
    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__get_delete_impact(
    entity_id: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let (cascade_items, backlink_count) =
                Individual::compute_delete_impact(conn, &entity_id).map_err(|e| e.to_string())?;
            let items_json: Vec<serde_json::Value> = cascade_items
                .into_iter()
                .map(|(iri, label, type_label)| {
                    serde_json::json!({
                        "iri": iri,
                        "label": label,
                        "type_label": type_label,
                    })
                })
                .collect();
            serde_json::to_string(&serde_json::json!({
                "cascade_items": items_json,
                "backlink_count": backlink_count,
            }))
            .map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__delete_individual(
    entity_id: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    let retracted_json = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let widget_iris =
                crate::commands::widget::owl_find_widgets_for_entity(conn, &entity_id_clone)?;
            let mut iris = Individual::retract_collecting(conn, &entity_id_clone, "user")
                .map_err(|e| e.to_string())?;

            for widget_iri in &widget_iris {
                if Individual::get(conn, widget_iri)
                    .map_err(|e| e.to_string())?
                    .is_some()
                {
                    iris.extend(
                        Individual::retract_collecting(conn, widget_iri, "user")
                            .map_err(|e| e.to_string())?,
                    );
                }
            }

            serde_json::to_string(&(iris, widget_iris)).map_err(|e| e.to_string())
        })
        .await?;
    let (all_retracted, removed_widgets): (Vec<String>, Vec<String>) =
        serde_json::from_str(&retracted_json).map_err(|e| e.to_string())?;
    crate::search::remove_from_index(&all_retracted);
    for iri in &all_retracted {
        crate::realtime::emit_entity_deleted(&app, iri);
    }
    for widget_iri in removed_widgets {
        app.emit("widget-removed", widget_iri).ok();
    }
    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__define_class_property(
    class_iri: String,
    property_iri: Option<String>,
    label: String,
    property_type: String,
    range: String,
    unit: Option<String>,
    comment: Option<String>,
    default_value: Option<String>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let class_iri_clone = class_iri.clone();
    let final_iri = property_iri.unwrap_or_else(|| {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        format!("foundation:Property_{}", ts)
    });
    let final_iri_clone = final_iri.clone();

    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            owl::with_transaction(conn, |conn| {
                owl::check_system_locked(conn, &class_iri_clone, None).map_err(|e| e.to_string())?;
                let prop_type = match property_type.as_str() {
                    "object" => crate::owl::PropertyType::ObjectProperty,
                    _ => crate::owl::PropertyType::DatatypeProperty,
                };

                let existing = Property::get(conn, &final_iri_clone).map_err(|e| e.to_string())?;
                let domains: Vec<String> = if let Some(ref existing_prop) = existing {
                    let mut domains = existing_prop.domains.clone();
                    if !domains.contains(&class_iri_clone) {
                        domains.push(class_iri_clone.clone());
                    }
                    domains
                } else {
                    vec![class_iri_clone.clone()]
                };
                let domain_refs: Vec<&str> = domains.iter().map(|s| s.as_str()).collect();

                Property::new(&final_iri_clone)
                    .assert(
                        conn,
                        prop_type,
                        &label,
                        comment.as_deref(),
                        &domain_refs,
                        Some(range.as_str()),
                        unit.as_deref(),
                        "user",
                    )
                    .map_err(|e| e.to_string())?;

                if let Some(value) = default_value.as_deref() {
                    owl::defaults::configure(conn, &final_iri_clone, Some(value), "user")?;
                }
                Ok(())
            })?;
            Ok(final_iri_clone.clone())
        })
        .await?;

    crate::realtime::emit_entity_updated(&app, &final_iri);
    crate::realtime::emit_entity_updated(&app, &class_iri);
    Ok(final_iri)
}

// @story foundation:UserStory_1798649316758
// @ac foundation:AcceptanceCriterion_1798649316536
fn set_class_property_default(
    conn: &mut owl::Connection,
    class: &str,
    property: &str,
    value: Option<&str>,
) -> Result<usize, String> {
    owl::with_transaction(conn, |conn| {
        owl::check_system_locked(conn, class, None).map_err(|e| e.to_string())?;
        let definition = Property::get(conn, property)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Propriedade não encontrada.".to_string())?;
        if !definition.domains.iter().any(|iri| iri == class) {
            return Err("Edite o padrão na classe que declara a propriedade.".into());
        }
        owl::defaults::configure(conn, property, value, "user")
    })
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__set_property_default(
    class_iri: String,
    property_iri: String,
    default_value: Option<String>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<usize, String> {
    let class = class_iri.clone();
    let property = property_iri.clone();
    let count = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            set_class_property_default(conn, &class, &property, default_value.as_deref())
                .map(|filled| filled.to_string())
        })
        .await?;
    crate::realtime::emit_entity_updated(&app, &property_iri);
    crate::realtime::emit_entity_updated(&app, &class_iri);
    count.parse().map_err(|_| "Contagem de registros inválida.".into())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__check_property_usage(
    property_iri: String,
    class_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let all_class_iris = owl::Class::get_descendant_iris(conn, &class_iri)
                .unwrap_or_else(|_| vec![class_iri.clone()]);

            let in_placeholders: Vec<String> = (0..all_class_iris.len())
                .map(|i| format!("?{}", i + 2))
                .collect();
            let in_clause = in_placeholders.join(", ");

            let mut params: Vec<String> = vec![property_iri.clone()];
            params.extend(all_class_iris.iter().cloned());

            let count_sql = format!(
                "SELECT COUNT(DISTINCT t_val.subject)
             FROM triples t_val
             JOIN triples t_type ON t_type.subject = t_val.subject
                AND t_type.predicate = 'rdf:type'
                AND t_type.object IN ({in_clause})
                AND t_type.retracted = 0
             WHERE t_val.predicate = ?1
               AND t_val.retracted = 0",
            );
            let count: usize = conn
                .prepare(&count_sql)
                .map_err(|e| e.to_string())?
                .query_row(rusqlite::params_from_iter(params.iter()), |row| {
                    row.get::<_, i64>(0)
                })
                .map_err(|e| e.to_string())
                .map(|n| n as usize)?;

            let examples_sql = format!(
                "SELECT DISTINCT t_val.subject, t_label.object_value
             FROM triples t_val
             JOIN triples t_type ON t_type.subject = t_val.subject
                AND t_type.predicate = 'rdf:type'
                AND t_type.object IN ({in_clause})
                AND t_type.retracted = 0
             LEFT JOIN triples t_label ON t_label.subject = t_val.subject
                AND t_label.predicate = 'rdfs:label'
                AND t_label.retracted = 0
             WHERE t_val.predicate = ?1
               AND t_val.retracted = 0
             LIMIT 5",
            );
            let mut stmt = conn.prepare(&examples_sql).map_err(|e| e.to_string())?;
            let examples: Vec<String> = stmt
                .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(|e| e.to_string())?
                .filter_map(|r| r.ok())
                .map(|(iri, label)| label.unwrap_or(iri))
                .collect();

            serde_json::to_string(&serde_json::json!({ "count": count, "examples": examples }))
                .map_err(|e| e.to_string())
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__remove_class_property(
    property_iri: String,
    class_iri: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let class_iri_clone = class_iri.clone();
    let property_iri_clone = property_iri.clone();

    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let prop = Property::get(conn, &property_iri_clone)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("Property {} not found", property_iri_clone))?;

            let new_domains: Vec<String> = prop
                .domains
                .into_iter()
                .filter(|d| d != &class_iri_clone)
                .collect();
            let domain_refs: Vec<&str> = new_domains.iter().map(|s| s.as_str()).collect();

            let label = prop.label.as_deref().unwrap_or("");
            let prop_type = prop.property_type;
            let range = prop.ranges.first().map(|s| s.as_str());
            let unit = prop.unit.as_deref();
            let comment = prop.comment.as_deref();

            Property::new(&property_iri_clone)
                .assert(
                    conn,
                    prop_type,
                    label,
                    comment,
                    &domain_refs,
                    range,
                    unit,
                    "user",
                )
                .map_err(|e| e.to_string())?;

            Ok("removed".to_string())
        })
        .await?;

    crate::realtime::emit_entity_updated(&app, &class_iri);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__set_system_locked(
    entity_id: String,
    locked: bool,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let entity_id_clone = entity_id.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            owl::set_system_locked(conn, &entity_id_clone, locked).map_err(|e| e.to_string())?;
            Ok(String::new())
        })
        .await?;
    crate::realtime::emit_entity_updated(&app, &entity_id);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__set_property_cardinality(
    class_id: String,
    property_iri: String,
    min_count: Option<u32>,
    max_count: Option<u32>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let class_id_clone = class_id.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let mut restrictions =
                crate::owl::cardinality::get_class_cardinality_restrictions(conn, &class_id_clone)
                    .map_err(|e| e.to_string())?;

            restrictions.retain(|r| r.property_iri != property_iri);

            let has_constraint = min_count.map(|m| m > 0).unwrap_or(false) || max_count.is_some();
            if has_constraint {
                restrictions.push(crate::owl::cardinality::CardinalityRestriction {
                    property_iri: property_iri.clone(),
                    min: min_count,
                    max: max_count,
                    exact: None,
                });
            }

            let prop_refs: Vec<crate::owl::cardinality::PropertyRestriction<'_>> = restrictions
                .iter()
                .map(|r| crate::owl::cardinality::PropertyRestriction {
                    property_iri: &r.property_iri,
                    min: r.min,
                    max: r.max,
                })
                .collect();

            crate::owl::cardinality::set_class_cardinality_restrictions(
                conn,
                &class_id_clone,
                &prop_refs,
                "user",
            )
            .map_err(|e| e.to_string())?;

            Ok(String::new())
        })
        .await?;
    crate::realtime::emit_entity_updated(&app, &class_id);
    Ok(())
}

#[tauri::command]
pub async fn widget_inspector__set_property_query_config(
    class_id: String,
    property_iri: String,
    query_config_json: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let prop_iri = property_iri.clone();
    let json = query_config_json.clone();

    let domain_iris: Vec<String> = executor.write_with_priority(
        crate::write_priority::USER_ACTION,
        move |conn| {
        if owl::defaults::get(conn, &prop_iri)?.is_some() {
            return Err("Remova o valor padrão antes de definir uma consulta.".to_string());
        }
        let config = crate::owl::query_property::parse_query_config(&json)
            .map_err(|e| e.to_string())?;
        crate::owl::query_property::validate_query_config(conn, &config)
            .map_err(|e| e.to_string())?;

        use crate::eavto::{store, Triple, Object};
        store::assert_triples(conn, &[Triple::new(&prop_iri, "foundation:queryConfig", Object::Literal {
            value: json.clone(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        })], "user").map_err(|e| e.to_string())?;

        let domains: Vec<String> = conn
            .prepare("SELECT DISTINCT object FROM triples_current WHERE subject = ? AND predicate = 'rdfs:domain'")
            .ok()
            .and_then(|mut stmt| {
                stmt.query_map(rusqlite::params![prop_iri], |row| row.get::<_, String>(0))
                    .ok()
                    .map(|rows| rows.filter_map(|r| r.ok()).collect())
            })
            .unwrap_or_default();

                Ok(domains.join(","))
            },
        )
        .await
        .map(|s| s.split(',').filter(|s| !s.is_empty()).map(String::from).collect())?;

    for domain_iri in &domain_iris {
        let dom = domain_iri.clone();
        let instances: Vec<String> = executor.read(move |conn| {
            let rows: Vec<String> = conn
                .prepare("SELECT DISTINCT subject FROM triples_current WHERE predicate = 'rdf:type' AND object = ?")
                .ok()
                .and_then(|mut stmt| {
                    stmt.query_map(rusqlite::params![dom], |row| row.get::<_, String>(0))
                        .ok()
                        .map(|rows| rows.filter_map(|r| r.ok()).collect())
                })
                .unwrap_or_default();
            Ok(rows.join(","))
        }).await.map(|s| s.split(',').filter(|s| !s.is_empty()).map(String::from).collect())?;

        for iri in instances {
            crate::realtime::emit_entity_updated(&app, &iri);
        }
    }

    crate::realtime::emit_entity_updated(&app, &class_id);
    Ok(())
}

/// Sort backlinks by `last_tx` of the predicate-specific backlink triple —
/// the same key `get_backlinks_page` orders by. This ensures page-1↔page-2
/// boundaries are consistent when the frontend uses `next_cursor` as `after_tx`.
pub(super) fn sort_backlinks_by_recency(
    conn: &Connection,
    entity_iri: &str,
    backlinks: &mut Vec<PropertyValue>,
) {
    let pairs: Vec<(String, String)> = backlinks
        .iter()
        .map(|b| (b.value.clone(), b.property.clone()))
        .collect();
    let last_tx_map = crate::eavto::query::get_backlink_last_tx_batch(conn, entity_iri, &pairs)
        .unwrap_or_default();
    backlinks.sort_by(|a, b| {
        let tx_a = last_tx_map
            .get(&(a.value.clone(), a.property.clone()))
            .copied()
            .unwrap_or(0);
        let tx_b = last_tx_map
            .get(&(b.value.clone(), b.property.clone()))
            .copied()
            .unwrap_or(0);
        tx_b.cmp(&tx_a)
    });
}

pub(super) fn resolve_unit_label(conn: &Connection, unit_iri: &str) -> Option<String> {
    owl::get_literal_property(conn, unit_iri, "qudt:currencyCode")
        .ok()
        .flatten()
        .or_else(|| {
            let label = crate::owl::Thing::get(conn, unit_iri).label;
            if label == unit_iri {
                unit_iri
                    .rsplit_once(':')
                    .map(|(_, local)| local.to_string())
                    .or(Some(label))
            } else {
                Some(label)
            }
        })
}

pub(super) fn resolve_entity_status(
    conn: &Connection,
    properties: &[PropertyValue],
) -> Option<StatusInfo> {
    for prop in properties {
        if !prop.is_object_property || prop.value.is_empty() {
            continue;
        }
        if owl::is_instance_of(conn, &prop.value, "foundation:Status") {
            let (icon, color) =
                crate::core_ontology::status::resolve_status_appearance(conn, &prop.value);
            return Some(StatusInfo {
                iri: prop.value.clone(),
                label: prop
                    .value_label
                    .clone()
                    .unwrap_or_else(|| prop.value.clone()),
                icon,
                color,
            });
        }
    }
    None
}

fn get_class_data(
    conn: &Connection,
    class_id: &str,
    groups: (u8, u8, u8),
    class: Class,
) -> Result<EntityData, String> {
    let (group_class, _group_individual, group_literal) = groups;

    let label = class.label.unwrap_or_else(|| class_id.to_string());
    let icon = class.icon;
    let comment = class.comment;
    let mut reference_iris: std::collections::HashSet<String> = class
        .types
        .iter()
        .chain(class.super_classes.iter())
        .map(|thing| thing.iri.clone())
        .collect();
    for (property_iri, _) in &class.properties {
        if let Some(property) = Property::get(conn, property_iri).map_err(|e| e.to_string())? {
            if property.property_type == crate::owl::PropertyType::ObjectProperty {
                reference_iris.extend(property.ranges);
            }
        }
    }
    for (_, value) in &class.concept_properties {
        if let Some(iri) = value.as_iri() {
            reference_iris.insert(iri.to_string());
        }
    }
    reference_iris.extend(
        class
            .backlinks
            .iter()
            .map(|(subject, _, _)| subject.clone()),
    );
    let reference_iris: Vec<String> = reference_iris.into_iter().collect();
    let entity_kinds =
        crate::core_ontology::entity_kind::resolve_entity_kinds(conn, &reference_iris)
            .map_err(|e| e.to_string())?;

    let mut nodes = Vec::new();
    let mut links = Vec::new();
    let mut added_node_ids = std::collections::HashSet::new();

    nodes.push(GraphNode {
        id: class_id.to_string(),
        label: label.clone(),
        icon: icon.clone(),
        group: group_class,
        is_broken_ref: None,
        is_literal: None,
    });
    added_node_ids.insert(class_id.to_string());

    for super_class in &class.super_classes {
        if !added_node_ids.contains(&super_class.iri) {
            nodes.push(GraphNode {
                id: super_class.iri.clone(),
                label: super_class.label.clone(),
                icon: super_class.icon.clone(),
                group: group_class,
                is_broken_ref: None,
                is_literal: None,
            });
            added_node_ids.insert(super_class.iri.clone());
        }

        links.push(GraphLink {
            source: class_id.to_string(),
            target: super_class.iri.clone(),
            label: "subClassOf".to_string(),
        });
    }

    for sub_class in &class.sub_classes {
        if !added_node_ids.contains(&sub_class.iri) {
            nodes.push(GraphNode {
                id: sub_class.iri.clone(),
                label: sub_class.label.clone(),
                icon: sub_class.icon.clone(),
                group: group_class,
                is_broken_ref: None,
                is_literal: None,
            });
            added_node_ids.insert(sub_class.iri.clone());
        }

        links.push(GraphLink {
            source: sub_class.iri.clone(),
            target: class_id.to_string(),
            label: "subClassOf".to_string(),
        });
    }

    for (property_iri, _source_class_iri) in &class.properties {
        if property_iri == "foundation:inspectorPropertyOrder" {
            continue;
        }
        let prop = Property::get(conn, property_iri)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Property {} not found", property_iri))?;

        let property_label = prop.label.clone().unwrap_or_else(|| property_iri.clone());

        if prop.property_type == crate::owl::PropertyType::ObjectProperty {
            for range_iri in &prop.ranges {
                if !added_node_ids.contains(range_iri) {
                    let range_thing = crate::owl::Thing::get(conn, range_iri);
                    nodes.push(GraphNode {
                        id: range_iri.clone(),
                        label: range_thing.label,
                        icon: range_thing.icon,
                        group: group_class,
                        is_broken_ref: None,
                        is_literal: None,
                    });
                    added_node_ids.insert(range_iri.clone());
                }

                links.push(GraphLink {
                    source: class_id.to_string(),
                    target: range_iri.clone(),
                    label: property_label.clone(),
                });
            }
        } else {
            for range_iri in &prop.ranges {
                let literal_node_id = format!("{}#datatype#{}", class_id, range_iri);

                if !added_node_ids.contains(&literal_node_id) {
                    let range_thing = crate::owl::Thing::get(conn, range_iri);

                    nodes.push(GraphNode {
                        id: literal_node_id.clone(),
                        label: range_thing.label,
                        icon: range_thing.icon,
                        group: group_literal,
                        is_broken_ref: None,
                        is_literal: Some(true),
                    });
                    added_node_ids.insert(literal_node_id.clone());
                }

                links.push(GraphLink {
                    source: class_id.to_string(),
                    target: literal_node_id,
                    label: property_label.clone(),
                });
            }
        }
    }

    let cardinality_restrictions =
        crate::owl::cardinality::get_class_cardinality_restrictions(conn, class_id)
            .unwrap_or_default();

    let cardinality_map: std::collections::HashMap<String, (Option<u32>, Option<u32>)> =
        cardinality_restrictions
            .iter()
            .map(|r| {
                let min = r.min.or(r.exact);
                let max = r.max.or(r.exact);
                (r.property_iri.clone(), (min, max))
            })
            .collect();

    let mut properties = Vec::new();

    for type_thing in &class.types {
        properties.push(PropertyValue {
            default_value: None,
            default_eligible: None,
            presentation: None,
            language: None,
            property: "rdf:type".to_string(),
            property_label: "type".to_string(),
            property_comment: Some("The type of this entity".to_string()),
            value: type_thing.iri.clone(),
            value_entity_kind: entity_kinds.get(&type_thing.iri).copied(),
            value_label: Some(type_thing.label.clone()),
            value_icon: type_thing.icon.clone(),
            is_object_property: true,
            is_symmetric: false,
            relation_direction: None,
            symmetric_next_cursor: None,
            source_class: None,
            source_class_label: None,
            source_class_icon: None,
            unit: None,
            unit_label: None,
            datatype: None,
            value_status: None,
            group_total: None,
            backlink_next_cursor: None,
            property_next_cursor: None,
            is_calculated: false,
            formula_error: None,
            calculation_state: None,
            is_empty: false,
            range_class_iri: None,
            range_class_label: None,
            range_class_icon: None,
            file_info: None,
            min_count: None,
            max_count: None,
            ai_behavior_rules: None,
            is_query_property: false,
            query_config: None,
            is_property_picker: None,
            depends_on_property: None,
            is_secret: None,
        });
    }

    for super_class in &class.super_classes {
        properties.push(PropertyValue {
            default_value: None,
            default_eligible: None,
            presentation: None,
            language: None,
            property: "rdfs:subClassOf".to_string(),
            property_label: "subClassOf".to_string(),
            property_comment: Some("Parent class of this class".to_string()),
            value: super_class.iri.clone(),
            value_entity_kind: entity_kinds.get(&super_class.iri).copied(),
            value_label: Some(super_class.label.clone()),
            value_icon: super_class.icon.clone(),
            is_object_property: true,
            is_symmetric: false,
            relation_direction: None,
            symmetric_next_cursor: None,
            source_class: None,
            source_class_label: None,
            source_class_icon: None,
            unit: None,
            unit_label: None,
            datatype: None,
            value_status: None,
            group_total: None,
            backlink_next_cursor: None,
            property_next_cursor: None,
            is_calculated: false,
            formula_error: None,
            calculation_state: None,
            is_empty: false,
            range_class_iri: None,
            range_class_label: None,
            range_class_icon: None,
            file_info: None,
            min_count: None,
            max_count: None,
            ai_behavior_rules: None,
            is_query_property: false,
            query_config: None,
            is_property_picker: None,
            depends_on_property: None,
            is_secret: None,
        });
    }

    for (property_iri, source_class_iri) in &class.properties {
        if property_iri == "foundation:inspectorPropertyOrder" {
            continue;
        }
        let prop = Property::get(conn, property_iri)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Property {} not found", property_iri))?;

        let property_label = prop.label.unwrap_or_else(|| property_iri.clone());
        let property_comment = prop.comment;

        let is_object_property = prop.property_type == crate::owl::PropertyType::ObjectProperty;
        let (value, value_label, value_icon) = prop
            .ranges
            .first()
            .map(|range_iri| {
                let range_thing = crate::owl::Thing::get(conn, range_iri);
                (range_iri.clone(), range_thing.label, range_thing.icon)
            })
            .unwrap_or_else(|| ("owl:Thing".to_string(), "Any".to_string(), None));
        let value_entity_kind = if is_object_property {
            entity_kinds.get(&value).copied()
        } else {
            None
        };

        let (source_class, source_class_label, source_class_icon) = if source_class_iri != class_id
        {
            let source_thing = crate::owl::Thing::get(conn, source_class_iri);
            (
                Some(source_class_iri.clone()),
                Some(source_thing.label),
                source_thing.icon,
            )
        } else {
            (None, None, None)
        };

        let (unit, unit_label) = if let Some(unit_iri) = &prop.unit {
            let unit_display = owl::get_literal_property(conn, unit_iri, "qudt:symbol")
                .ok()
                .flatten()
                .or_else(|| {
                    let unit_thing = crate::owl::Thing::get(conn, unit_iri);
                    Some(unit_thing.label)
                });

            (Some(unit_iri.clone()), unit_display)
        } else {
            (None, None)
        };

        let (min_count, max_count) = cardinality_map
            .get(property_iri.as_str())
            .copied()
            .unwrap_or((None, None));
        let ai_behavior_rules = prop.ai_behavior_rules.clone();
        let default_eligible = !is_object_property
            && source_class.is_none()
            && owl::defaults::eligible(conn, property_iri)?;
        let default_value = if !is_object_property {
            owl::defaults::get(conn, property_iri)?
        } else {
            None
        };

        properties.push(PropertyValue {
            default_value,
            default_eligible: Some(default_eligible),
            presentation: None,
            language: None,
            property: property_iri.clone(),
            property_label,
            property_comment,
            value,
            value_entity_kind,
            value_label: Some(value_label),
            value_icon,
            is_object_property,
            is_symmetric: false,
            relation_direction: None,
            symmetric_next_cursor: None,
            source_class,
            source_class_label,
            source_class_icon,
            unit,
            unit_label,
            datatype: None,
            value_status: None,
            group_total: None,
            backlink_next_cursor: None,
            property_next_cursor: None,
            is_calculated: false,
            formula_error: None,
            calculation_state: None,
            is_empty: false,
            range_class_iri: None,
            range_class_label: None,
            range_class_icon: None,
            file_info: None,
            min_count,
            max_count,
            ai_behavior_rules,
            is_query_property: prop.query_config.is_some(),
            query_config: prop.query_config.clone(),
            is_property_picker: None,
            depends_on_property: None,
            is_secret: None,
        });
    }

    for (predicate, value_obj) in &class.concept_properties {
        let (property_label, property_comment) =
            if let Ok(Some(prop)) = Property::get(conn, predicate) {
                (
                    prop.label.unwrap_or_else(|| predicate.clone()),
                    prop.comment,
                )
            } else {
                (predicate.clone(), None)
            };

        let is_object_property = value_obj.is_iri();
        let value = if is_object_property {
            value_obj.as_iri().unwrap_or("").to_string()
        } else {
            value_obj.as_literal().unwrap_or_default()
        };

        let value_label = if is_object_property {
            Some(crate::owl::Thing::get(conn, &value).label)
        } else {
            None
        };
        let value_entity_kind = if is_object_property {
            entity_kinds.get(&value).copied()
        } else {
            None
        };

        properties.push(PropertyValue {
            default_value: None,
            default_eligible: None,
            presentation: None,
            language: None,
            property: predicate.clone(),
            property_label,
            property_comment,
            value,
            value_entity_kind,
            value_label,
            value_icon: None,
            is_object_property,
            is_symmetric: false,
            relation_direction: None,
            symmetric_next_cursor: None,
            source_class: None,
            source_class_label: None,
            source_class_icon: None,
            unit: None,
            unit_label: None,
            datatype: value_obj.datatype().map(|s| s.to_string()),
            value_status: None,
            group_total: None,
            backlink_next_cursor: None,
            property_next_cursor: None,
            is_calculated: false,
            formula_error: None,
            calculation_state: None,
            is_empty: false,
            range_class_iri: None,
            range_class_label: None,
            range_class_icon: None,
            file_info: None,
            min_count: None,
            max_count: None,
            ai_behavior_rules: None,
            is_query_property: false,
            query_config: None,
            is_property_picker: None,
            depends_on_property: None,
            is_secret: None,
        });
    }

    let instance_iris: Vec<String> = class.backlinks.iter().map(|(s, _, _)| s.clone()).collect();

    let source_things = crate::owl::Thing::get_batch(conn, &instance_iris);

    let source_status_iris =
        crate::owl::get_first_iri_property_batch(conn, &instance_iris, "foundation:hasStatus")
            .unwrap_or_default();

    let unique_status_iris: Vec<String> = source_status_iris
        .values()
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let mut status_cache: HashMap<String, StatusInfo> = HashMap::new();
    for status_iri in unique_status_iris {
        if owl::is_instance_of(conn, &status_iri, "foundation:Status") {
            let status_thing = crate::owl::Thing::get(conn, &status_iri);
            let (icon, color) =
                crate::core_ontology::status::resolve_status_appearance(conn, &status_iri);
            status_cache.insert(
                status_iri.clone(),
                StatusInfo {
                    iri: status_iri,
                    label: status_thing.label,
                    icon,
                    color,
                },
            );
        }
    }

    let group_total = if class.backlink_total > class.backlinks.len() {
        Some(class.backlink_total)
    } else {
        None
    };

    let mut backlinks = Vec::new();
    for (source_entity, property_iri, _) in &class.backlinks {
        let source_thing = source_things
            .get(source_entity)
            .cloned()
            .unwrap_or_else(|| crate::owl::Thing::get(conn, source_entity));

        let value_status = source_status_iris
            .get(source_entity)
            .and_then(|s| status_cache.get(s))
            .cloned();

        backlinks.push(PropertyValue {
            default_value: None,
            default_eligible: None,
            presentation: None,
            language: None,
            property: property_iri.clone(),
            property_label: "type of".to_string(),
            property_comment: None,
            value: source_entity.clone(),
            value_entity_kind: entity_kinds.get(source_entity).copied(),
            value_label: Some(source_thing.label),
            value_icon: source_thing.icon,
            is_object_property: true,
            is_symmetric: false,
            relation_direction: None,
            symmetric_next_cursor: None,
            source_class: Some(class_id.to_string()),
            source_class_label: None,
            source_class_icon: None,
            unit: None,
            unit_label: None,
            datatype: None,
            value_status,
            group_total,
            backlink_next_cursor: None,
            property_next_cursor: None,
            is_calculated: false,
            formula_error: None,
            calculation_state: None,
            is_empty: false,
            range_class_iri: None,
            range_class_label: None,
            range_class_icon: None,
            file_info: None,
            min_count: None,
            max_count: None,
            ai_behavior_rules: None,
            is_query_property: false,
            query_config: None,
            is_property_picker: None,
            depends_on_property: None,
            is_secret: None,
        });
    }

    sort_backlinks_by_recency(conn, class_id, &mut backlinks);

    let status = resolve_entity_status(conn, &properties);

    let required_fields = cardinality_restrictions
        .iter()
        .filter(|r| r.is_required())
        .map(|r| r.property_iri.clone())
        .collect();

    let allowed_statuses =
        crate::owl::get_all_iri_properties(conn, class_id, "foundation:allowedStatus")
            .unwrap_or_default()
            .into_iter()
            .map(|status_iri| {
                let thing = crate::owl::Thing::get(conn, &status_iri);
                let (icon, color) =
                    crate::core_ontology::status::resolve_status_appearance(conn, &status_iri);
                StatusInfo {
                    iri: status_iri,
                    label: thing.label,
                    icon,
                    color,
                }
            })
            .collect();

    let disjoint_groups = build_disjoint_groups(conn, class_id).unwrap_or_default();
    let related_processes = crate::ai::functions::find_related_processes_for_class(conn, class_id);
    let applicable_automations =
        crate::ai::functions::find_automations_for_types(conn, &[class_id.to_string()]);

    Ok(EntityData {
        id: class_id.to_string(),
        label,
        icon,
        comment,
        is_class: true,
        is_locked: crate::owl::is_system_locked(conn, class_id),
        allowed_statuses,
        types: class.types.clone(),
        super_classes: class.super_classes.clone(),
        sub_classes: class.sub_classes.clone(),
        disjoint_groups,
        instances: vec![],
        properties,
        inspector_property_order: None,
        property_order_fingerprint: None,
        backlinks,
        status,
        required_fields,
        nodes,
        links,
        related_processes,
        applicable_automations,
        snapshot_tx: 0,
    })
}

fn build_disjoint_groups(conn: &Connection, class_iri: &str) -> Result<Vec<DisjointGroup>, String> {
    let mut groups: Vec<DisjointGroup> = Vec::new();

    let pair_iris =
        Class::get_direct_disjoint_pair_iris(conn, class_iri).map_err(|e| e.to_string())?;
    for other in pair_iris {
        let thing = crate::owl::Thing::get(conn, &other);
        groups.push(DisjointGroup {
            kind: "pair".to_string(),
            members: vec![thing],
            group_id: None,
        });
    }

    let adcs = Class::find_all_disjoint_class_sets(conn, class_iri).map_err(|e| e.to_string())?;
    for adc_iri in adcs {
        let members =
            Class::get_all_disjoint_classes_members(conn, &adc_iri).map_err(|e| e.to_string())?;
        let things: Vec<crate::owl::Thing> = members
            .iter()
            .filter(|m| m.as_str() != class_iri)
            .map(|m| crate::owl::Thing::get(conn, m))
            .collect();
        if things.is_empty() {
            continue;
        }
        groups.push(DisjointGroup {
            kind: "all".to_string(),
            members: things,
            group_id: Some(adc_iri),
        });
    }

    Ok(groups)
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__add_class_disjoint(
    class_iri: String,
    disjoint_iri: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let class_iri_clone = class_iri.clone();
    let disjoint_iri_clone = disjoint_iri.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            Class::add_disjoint_with(conn, &class_iri_clone, &disjoint_iri_clone, "user")
                .map_err(|e| e.to_string())?;
            Ok(String::new())
        })
        .await?;
    crate::realtime::emit_entity_updated(&app, &class_iri);
    crate::realtime::emit_entity_updated(&app, &disjoint_iri);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__remove_disjoint_pair(
    class_iri: String,
    disjoint_iri: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let class_iri_clone = class_iri.clone();
    let disjoint_iri_clone = disjoint_iri.clone();
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            Class::remove_disjoint_with(conn, &class_iri_clone, &disjoint_iri_clone, "user")
                .map_err(|e| e.to_string())?;
            Ok(String::new())
        })
        .await?;
    crate::realtime::emit_entity_updated(&app, &class_iri);
    crate::realtime::emit_entity_updated(&app, &disjoint_iri);
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn widget_inspector__retract_disjoint_set(
    group_id: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let group_id_clone = group_id.clone();
    let members_json = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let members = Class::get_all_disjoint_classes_members(conn, &group_id_clone)
                .map_err(|e| e.to_string())?;
            Class::retract_all_disjoint_classes(conn, &group_id_clone, "user")
                .map_err(|e| e.to_string())?;
            serde_json::to_string(&members).map_err(|e| e.to_string())
        })
        .await?;
    let members: Vec<String> = serde_json::from_str(&members_json).unwrap_or_default();
    for iri in members {
        crate::realtime::emit_entity_updated(&app, &iri);
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IriResolution {
    pub label: String,
    pub icon: Option<String>,
}

pub fn resolve_iris_batch(
    conn: &owl::Connection,
    iris: Vec<String>,
) -> HashMap<String, IriResolution> {
    use crate::owl::vocabulary::rdfs;

    if iris.is_empty() {
        return HashMap::new();
    }

    let predicates = &[rdfs::LABEL, "foundation:hasIcon", "rdf:type"];
    let rows = match owl::get_predicates_for_subjects(conn, &iris, predicates) {
        Ok(r) => r,
        Err(_) => return HashMap::new(),
    };

    struct Raw {
        label: Option<String>,
        icon: Option<String>,
    }
    let mut raw: HashMap<String, Raw> = HashMap::new();

    for (subject, predicate, object) in rows {
        let entry = raw.entry(subject).or_insert(Raw {
            label: None,
            icon: None,
        });
        match predicate.as_str() {
            p if p == rdfs::LABEL => {
                if entry.label.is_none() {
                    entry.label = object.as_literal();
                }
            }
            "foundation:hasIcon" => {
                if entry.icon.is_none() {
                    entry.icon = match &object {
                        Object::Iri(icon_iri) => crate::owl::icon_iri_to_display(conn, icon_iri),
                        Object::Literal { value, .. } => {
                            Some(crate::owl::icon_literal_to_display(value))
                        }
                        _ => None,
                    };
                }
            }
            _ => {}
        }
    }

    raw.into_iter()
        .map(|(iri, r)| {
            let label = r.label.unwrap_or_else(|| iri.clone());
            (
                iri,
                IriResolution {
                    label,
                    icon: r.icon,
                },
            )
        })
        .collect()
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn entity__resolve_iris(
    iris: Vec<String>,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            let result = resolve_iris_batch(conn, iris);
            serde_json::to_string(&result).map_err(|e| e.to_string())
        })
        .await
}

#[cfg(test)]
mod resolve_iris_tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
    use crate::owl::vocabulary::rdfs;

    #[test]
    fn test_resolve_iris_empty_returns_empty_map() {
        let conn = setup_test_db();
        let result = resolve_iris_batch(&conn, vec![]);
        assert!(result.is_empty());
    }

    #[test]
    fn test_resolve_iris_unknown_iri_not_included() {
        let conn = setup_test_db();
        let result = resolve_iris_batch(&conn, vec!["foundation:Unknown_999".to_string()]);
        assert!(!result.contains_key("foundation:Unknown_999"));
    }

    #[test]
    fn test_resolve_iris_returns_label_and_icon() {
        let mut conn = setup_test_db();
        store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "foundation:Known_123",
                    rdfs::LABEL,
                    Object::Literal {
                        value: "Known Entity".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "foundation:Known_123",
                    "foundation:hasIcon",
                    Object::Iri("foundation:icon-material-symbols-name-star".to_string()),
                ),
            ],
            "test",
        )
        .unwrap();

        let result = resolve_iris_batch(&conn, vec!["foundation:Known_123".to_string()]);
        let entry = result.get("foundation:Known_123").unwrap();
        assert_eq!(entry.label, "Known Entity");
        assert_eq!(entry.icon.as_deref(), Some("star"));
    }

    #[test]
    fn removing_reference_reports_only_a_real_removal() {
        let mut conn = setup_test_db();
        store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:budget",
                    "test:hasEntry",
                    Object::Iri("test:entry_10".to_string()),
                ),
                Triple::new(
                    "test:budget",
                    "test:hasEntry",
                    Object::Iri("test:entry_20".to_string()),
                ),
                Triple::new(
                    "test:budget",
                    "test:hasEntry",
                    Object::Iri("test:entry_5".to_string()),
                ),
                Triple::new(
                    "test:total",
                    "foundation:aggregation",
                    Object::Literal {
                        value: "SOMA({{test:hasEntry}}.test:amount)".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "test:entry_10",
                    "test:amount",
                    Object::Literal {
                        value: "10".to_string(),
                        datatype: Some("xsd:decimal".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "test:entry_20",
                    "test:amount",
                    Object::Literal {
                        value: "20".to_string(),
                        datatype: Some("xsd:decimal".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "test:entry_5",
                    "test:amount",
                    Object::Literal {
                        value: "5".to_string(),
                        datatype: Some("xsd:decimal".to_string()),
                        language: None,
                    },
                ),
            ],
            "test",
        )
        .unwrap();

        assert_eq!(
            crate::owl::aggregation::evaluate_aggregation_for_instance(
                &conn,
                "test:budget",
                "test:total",
            )
            .unwrap(),
            "35"
        );

        store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:entry_20",
                "test:amount",
                Object::Literal {
                    value: "25".to_string(),
                    datatype: Some("xsd:decimal".to_string()),
                    language: None,
                },
            )],
            "test",
        )
        .unwrap();
        assert_eq!(
            crate::owl::aggregation::evaluate_aggregation_for_instance(
                &conn,
                "test:budget",
                "test:total",
            )
            .unwrap(),
            "40"
        );

        assert!(remove_iri_property_value(
            &mut conn,
            "test:budget",
            "test:hasEntry",
            "test:entry_20",
        )
        .unwrap());
        assert!(!remove_iri_property_value(
            &mut conn,
            "test:budget",
            "test:hasEntry",
            "test:entry_20",
        )
        .unwrap());
        assert_eq!(
            crate::owl::get_all_iri_properties(&conn, "test:budget", "test:hasEntry").unwrap(),
            vec!["test:entry_10".to_string(), "test:entry_5".to_string()]
        );
        assert_eq!(
            crate::owl::aggregation::evaluate_aggregation_for_instance(
                &conn,
                "test:budget",
                "test:total",
            )
            .unwrap(),
            "15"
        );
    }
}

#[cfg(test)]
mod property_presentation_tests {
    use super::*;

    #[test]
    fn inspector_reuses_presentations_within_each_snapshot() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let literal = |value: &str| Object::Literal {
            value: value.to_string(),
            datatype: Some("xsd:string".to_string()),
            language: None,
        };
        let facts = [
            owl::Triple::new(
                "test:full",
                "foundation:propertyPresentation",
                literal("code"),
            ),
            owl::Triple::new("test:full", "foundation:propertyLanguage", literal("rust")),
            owl::Triple::new(
                "test:mode",
                "foundation:propertyPresentation",
                literal("markdown"),
            ),
            owl::Triple::new(
                "test:language",
                "foundation:propertyLanguage",
                literal("pt-BR"),
            ),
        ];
        owl::assert_raw_triples(&mut conn, &facts, "test").unwrap();

        let make_rows = |predicates: &[&str], count: usize| {
            (0..count)
                .map(|index| PropertyValue {
                    property: predicates[index % predicates.len()].to_string(),
                    value: format!("test:value_{index}"),
                    ..PropertyValue::default()
                })
                .collect::<Vec<_>>()
        };
        let forward = ["test:full", "test:mode", "test:language", "test:missing"];
        let inverse = [
            "test:full",
            "test:mode",
            "test:language",
            "test:missing",
            "test:missing_one",
            "test:missing_two",
        ];
        let mut properties = make_rows(&forward, 24);
        let mut backlinks = make_rows(&inverse, 297);

        owl::with_read_snapshot(&conn, |conn, _| {
            use crate::core_ontology::property_configuration::property_presentation;
            let mut expected_properties = make_rows(&forward, 24);
            let mut expected_backlinks = make_rows(&inverse, 297);
            for row in expected_properties
                .iter_mut()
                .chain(&mut expected_backlinks)
            {
                let presentation = property_presentation(conn, &row.property).unwrap();
                row.presentation = presentation.mode;
                row.language = presentation.language;
            }
            let distinct =
                apply_property_presentations(conn, &mut properties, &mut backlinks).unwrap();

            assert_eq!(distinct, 6);
            assert_eq!(
                serde_json::to_value(&properties).unwrap(),
                serde_json::to_value(&expected_properties).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&backlinks).unwrap(),
                serde_json::to_value(&expected_backlinks).unwrap()
            );
            assert_eq!(properties[0].presentation.as_deref(), Some("code"));
            assert_eq!(properties[0].language.as_deref(), Some("rust"));
            assert_eq!(properties[1].language, None);
            assert_eq!(properties[2].presentation, None);
            assert_eq!(properties[3].presentation, None);
            assert_eq!(properties[3].language, None);
            Ok(())
        })
        .unwrap();

        owl::assert_raw_triples(
            &mut conn,
            &[owl::Triple::new(
                "test:full",
                "foundation:propertyLanguage",
                literal("typescript"),
            )],
            "test",
        )
        .unwrap();
        owl::with_read_snapshot(&conn, |conn, _| {
            apply_property_presentations(conn, &mut properties, &mut backlinks).unwrap();
            assert_eq!(properties[0].language.as_deref(), Some("typescript"));
            assert_eq!(backlinks[0].language.as_deref(), Some("typescript"));
            Ok(())
        })
        .unwrap();
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn inspector__get_symmetric_page(
    entity_iri: String,
    predicate: String,
    after_iri: Option<String>,
    snapshot_tx: i64,
    limit: Option<usize>,
    executor: State<'_, crate::owl::DbExecutor>,
) -> Result<String, String> {
    executor.read(move |conn| {
        owl::with_read_snapshot(conn, |conn, _| {
            let page = symmetric::page(conn, &entity_iri, &predicate, after_iri.as_deref(), snapshot_tx, limit.unwrap_or(5))?;
            serde_json::to_string(&page).map_err(|e| e.to_string())
        })
    }).await
}

#[cfg(test)]
pub(crate) fn qa_26_projection(conn:&crate::owl::Connection, worker:&crate::commands::formula_worker::FormulaWorker,owner:&str,p:&str)->String {
    crate::owl::with_read_snapshot(conn,|conn,tx|{
        let mut view=calculations::Projection::new(conn,Some(worker),tx);
        Ok(view.state(owner,p).unwrap())
    }).unwrap()
}
