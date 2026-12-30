// @story foundation:UserStory_1774310553229
// @ac foundation:AcceptanceCriterion_1780759469975
// @ac foundation:AcceptanceCriterion_1780759470012
// @ac foundation:AcceptanceCriterion_1780759470049
// @ac foundation:AcceptanceCriterion_1780759470091

use super::{
    resolve_entity_status, resolve_unit_label, BacklinkCursor, EntityData, FileInfo, GraphLink,
    GraphNode, PropertyValue, StatusInfo,
};
use crate::owl::{self, Class, Connection, Individual, Property};
use std::collections::HashMap;

pub(super) fn get_individual_data(
    conn: &Connection,
    individual_id: &str,
    groups: (u8, u8, u8),
    individual: Individual,
    snapshot_tx: i64,
) -> Result<EntityData, String> {
    let t0 = std::time::Instant::now();
    let (group_class, group_individual, group_literal) = groups;
    let n_props = individual.properties.len();
    let n_backlinks = individual.backlinks.len();
    let n_types = individual.types.len();
    crate::commands::logging::log_backend("debug", &format!("[INSPECTOR] {individual_id}: Individual (props={n_props} backlinks={n_backlinks} types={n_types})"));

    let label = individual
        .label
        .unwrap_or_else(|| individual_id.to_string());
    let icon = individual.icon;
    let comment = individual.comment;

    let mut max_tx_per_predicate: std::collections::HashMap<String, i64> =
        std::collections::HashMap::new();
    for (idx, (property_iri, _)) in individual.properties.iter().enumerate() {
        let tx = individual.property_tx.get(idx).copied().unwrap_or(0);
        let entry = max_tx_per_predicate
            .entry(property_iri.clone())
            .or_insert(0);
        if tx > *entry {
            *entry = tx;
        }
    }

    let entity_class_iris: std::collections::HashSet<String> =
        individual.types.iter().map(|t| t.iri.clone()).collect();

    // Pre-fetch all class objects to avoid redundant Class::get calls.
    let t_a = std::time::Instant::now();
    let mut class_cache: HashMap<String, Class> = HashMap::new();
    for type_thing in &individual.types {
        if let Ok(Some(class)) = Class::get(conn, &type_thing.iri) {
            class_cache.insert(type_thing.iri.clone(), class);
        }
    }
    let prop_deps = crate::core_ontology::property_configuration::property_dependencies(conn)
        .map_err(|e| e.to_string())?;
    let secret_props = crate::core_ontology::property_configuration::secret_property_iris(conn)
        .map_err(|e| e.to_string())?;
    let t_b = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: class_cache {}ms",
            t_b.duration_since(t_a).as_millis()
        ),
    );

    // Collect all property IRIs needed (filled + class-defined empty) for a single batch fetch.
    let filled_iris_set: std::collections::HashSet<&str> = individual
        .properties
        .iter()
        .map(|(iri, _)| iri.as_str())
        .collect();
    let mut all_prop_iris: Vec<String> = individual
        .properties
        .iter()
        .map(|(iri, _)| iri.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    {
        let mut seen = std::collections::HashSet::new();
        for type_thing in &individual.types {
            if let Some(class) = class_cache.get(&type_thing.iri) {
                for (prop_iri, _) in &class.properties {
                    if !filled_iris_set.contains(prop_iri.as_str()) && seen.insert(prop_iri.clone())
                    {
                        all_prop_iris.push(prop_iri.clone());
                    }
                }
            }
        }
    }
    let all_prop_iris_refs: Vec<&str> = all_prop_iris.iter().map(|s| s.as_str()).collect();
    let prop_cache = Property::get_batch(conn, &all_prop_iris_refs).unwrap_or_default();
    let t_c = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: prop_cache ({} props) {}ms",
            all_prop_iris_refs.len(),
            t_c.duration_since(t_b).as_millis()
        ),
    );

    let mut stable_properties = Vec::new();
    let mut fwd_cursors = HashMap::new();
    for page in owl::get_initial_property_pages(
        conn,
        individual_id,
        snapshot_tx,
        5,
        &[
            "rdfs:label",
            "rdfs:comment",
            "foundation:hasIcon",
            "rdf:type",
        ],
    )? {
        if let Some(cursor) = page.next_cursor {
            fwd_cursors.insert(cursor.predicate.clone(), cursor);
        }
        stable_properties.extend(
            page.items
                .into_iter()
                .map(|triple| (triple.predicate, triple.object)),
        );
    }

    // Pre-fetch Thing metadata for all range/source class IRIs in one batch.
    let mut thing_iris: std::collections::HashSet<String> = std::collections::HashSet::new();
    for prop in prop_cache.values() {
        if let Some(range_iri) = prop.ranges.first() {
            thing_iris.insert(range_iri.clone());
        }
    }
    for type_thing in &individual.types {
        if let Some(class) = class_cache.get(&type_thing.iri) {
            for (_, source_class_iri) in &class.properties {
                if source_class_iri != &type_thing.iri {
                    thing_iris.insert(source_class_iri.clone());
                }
            }
        }
    }
    // Also include IRI-valued property objects so the property loop can resolve
    // labels/icons from the cache instead of making one Thing::get call per value.
    for (_, value_obj) in &stable_properties {
        if let Some(iri) = value_obj.as_iri() {
            thing_iris.insert(iri.to_string());
        }
    }
    let thing_iris_vec: Vec<String> = thing_iris.into_iter().collect();
    let thing_cache_started = std::time::Instant::now();
    let thing_cache = crate::owl::Thing::get_batch(conn, &thing_iris_vec);
    let thing_cache_finished = std::time::Instant::now();

    // Pre-fetch hasStatus for all forward IRI-valued properties in one batch,
    // replacing per-property resolve_status_for_entity calls that each load the
    // entire target entity just to find one IRI value.
    let object_value_iris: Vec<String> = stable_properties
        .iter()
        .filter_map(|(_, v)| v.as_iri())
        .map(|s| s.to_string())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let fwd_status_started = std::time::Instant::now();
    let fwd_status_iris =
        crate::owl::get_first_iri_property_batch(conn, &object_value_iris, "foundation:hasStatus")
            .unwrap_or_default();
    let fwd_status_finished = std::time::Instant::now();
    let entity_kinds_started = std::time::Instant::now();
    let object_value_kinds =
        crate::core_ontology::entity_kind::resolve_entity_kinds(conn, &object_value_iris)
            .map_err(|e| e.to_string())?;
    let entity_kinds_finished = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: reference metadata thing_iris={} thing_cache={}ms status_iris={} status_batch={}ms entity_kinds={} kind_resolution={}ms",
            thing_iris_vec.len(),
            thing_cache_finished.duration_since(thing_cache_started).as_millis(),
            object_value_iris.len(),
            fwd_status_finished.duration_since(fwd_status_started).as_millis(),
            object_value_kinds.len(),
            entity_kinds_finished.duration_since(entity_kinds_started).as_millis(),
        ),
    );
    let t_d = std::time::Instant::now();

    let unique_fwd_status: Vec<String> = fwd_status_iris
        .values()
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let mut fwd_status_info: HashMap<String, StatusInfo> = HashMap::new();
    for status_iri in unique_fwd_status {
        if crate::owl::is_instance_of(conn, &status_iri, "foundation:Status") {
            let status_thing = thing_cache
                .get(&status_iri)
                .cloned()
                .unwrap_or_else(|| crate::owl::Thing::get(conn, &status_iri));
            let (icon, color) =
                crate::core_ontology::status::resolve_status_appearance(conn, &status_iri);
            fwd_status_info.insert(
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
    let fwd_value_to_status: HashMap<String, StatusInfo> = fwd_status_iris
        .into_iter()
        .filter_map(|(entity_iri, status_iri)| {
            fwd_status_info
                .get(&status_iri)
                .cloned()
                .map(|info| (entity_iri, info))
        })
        .collect();
    let t_e = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: fwd_status_info {}ms",
            t_e.duration_since(t_d).as_millis()
        ),
    );

    let mut properties = Vec::new();
    for (property_iri, value_obj) in &stable_properties {
        let prop_opt = prop_cache.get(property_iri.as_str());
        let (
            property_label,
            property_comment,
            unit,
            unit_label,
            is_object_property,
            prop_ranges,
            ai_behavior_rules,
        ) = if let Some(prop) = prop_opt {
            let label = prop
                .domain_labels
                .iter()
                .find(|dl| entity_class_iris.contains(&dl.domain))
                .map(|dl| dl.forward_label.clone())
                .unwrap_or_else(|| prop.label.clone().unwrap_or_else(|| property_iri.clone()));
            let comment = prop.comment.clone();

            let (unit, unit_label) = if let Some(unit_iri) = &prop.unit {
                let unit_display = resolve_unit_label(conn, unit_iri);
                (Some(unit_iri.clone()), unit_display)
            } else {
                (None, None)
            };

            let is_obj_prop = prop.property_type == crate::owl::PropertyType::ObjectProperty
                || value_obj.is_iri();
            (
                label,
                comment,
                unit,
                unit_label,
                is_obj_prop,
                prop.ranges.clone(),
                prop.ai_behavior_rules.clone(),
            )
        } else {
            (
                property_iri.clone(),
                None,
                None,
                None,
                value_obj.is_iri(),
                vec![],
                None,
            )
        };

        let is_secret_prop = secret_props.contains(property_iri.as_str());

        let value = if is_object_property {
            value_obj.as_iri().unwrap_or("").to_string()
        } else if property_iri == "foundation:filePath" {
            // Stored path is portable (relative to foundation_dir). The frontend's
            // convertFileSrc/openPath need an absolute path to render previews and
            // open files in the OS default app, so we resolve here.
            let stored = value_obj.as_literal().unwrap_or_default();
            if stored.is_empty() {
                stored
            } else {
                crate::paths::resolve_path(&stored)
                    .to_string_lossy()
                    .into_owned()
            }
        } else {
            value_obj.as_literal().unwrap_or_default()
        };

        // A secret never reaches the renderer. The inspector shows the mask and,
        // when a reveal path exists, asks for the real value on an explicit gesture.
        let value = if is_secret_prop && !is_object_property && !value.is_empty() {
            crate::core_ontology::property_configuration::SECRET_MASK.to_string()
        } else {
            value
        };

        let (value_label, value_icon, datatype, value_status) = if is_object_property {
            let target_thing = thing_cache
                .get(&value)
                .cloned()
                .unwrap_or_else(|| crate::owl::Thing::get(conn, &value));
            let status = fwd_value_to_status.get(&value).cloned();
            (Some(target_thing.label), target_thing.icon, None, status)
        } else {
            let stored_dt = value_obj.datatype().map(|s| s.to_string());
            let declared_dt = prop_ranges
                .first()
                .filter(|r| r.as_str() != "xsd:string")
                .cloned();
            let effective_dt = if stored_dt
                .as_deref()
                .map(|dt| dt != "xsd:string")
                .unwrap_or(false)
            {
                stored_dt
            } else {
                declared_dt.or(stored_dt)
            };
            (None, None, effective_dt, None)
        };

        // @story foundation:UserStory_1797091167719
        // @ac foundation:AcceptanceCriterion_1797091225840
        let is_property_picker = if is_object_property {
            matches!(
                prop_ranges.first().map(|s| s.as_str()),
                Some("rdf:Property") | Some("owl:ObjectProperty") | Some("owl:DatatypeProperty")
            )
        } else {
            false
        };

        let (range_class_iri, range_class_label, range_class_icon) =
            if is_object_property && !is_property_picker {
                prop_ranges
                    .first()
                    .map(|range_iri| {
                        let range_thing = thing_cache
                            .get(range_iri)
                            .cloned()
                            .unwrap_or_else(|| crate::owl::Thing::get(conn, range_iri));
                        (
                            Some(range_iri.clone()),
                            Some(range_thing.label),
                            range_thing.icon,
                        )
                    })
                    .unwrap_or((None, None, None))
            } else {
                (None, None, None)
            };

        let file_info =
            if range_class_iri.as_deref() == Some("foundation:File") && !value.is_empty() {
                // Resolve portable/legacy storage formats to an absolute path the
                // frontend can open directly.
                let file_path = owl::get_literal_property(conn, &value, "foundation:filePath")
                    .ok()
                    .flatten()
                    .map(|stored| {
                        crate::paths::resolve_path(&stored)
                            .to_string_lossy()
                            .into_owned()
                    });
                let file_name = owl::get_literal_property(conn, &value, "foundation:fileName")
                    .ok()
                    .flatten();
                let file_size = owl::get_literal_property(conn, &value, "foundation:fileSize")
                    .ok()
                    .flatten()
                    .and_then(|s| s.parse::<i64>().ok());
                let file_type_iri = owl::get_iri_property(conn, &value, "foundation:hasFileType")
                    .ok()
                    .flatten();
                Some(FileInfo {
                    file_path,
                    file_name,
                    file_size,
                    file_type_iri,
                })
            } else {
                None
            };

        let is_query_prop = crate::eavto::query::get_by_entity_predicate(
            conn,
            property_iri,
            "foundation:queryConfig",
        )
        .map(|r| !r.triples.is_empty())
        .unwrap_or(false);

        let is_calculated = is_query_prop
            || crate::eavto::query::get_by_entity_predicate(
                conn,
                property_iri,
                "foundation:formula",
            )
            .map(|r| !r.triples.is_empty())
            .unwrap_or(false)
            || crate::eavto::query::get_by_entity_predicate(
                conn,
                property_iri,
                "foundation:aggregation",
            )
            .map(|r| !r.triples.is_empty())
            .unwrap_or(false);

        let formula_error: Option<String> = None;

        let property_next_cursor = fwd_cursors.remove(property_iri.as_str());
        let value_entity_kind = if is_object_property {
            object_value_kinds.get(&value).copied()
        } else {
            None
        };

        properties.push(PropertyValue {
            default_value: None,
            default_eligible: None,
            presentation: None,
            language: None,
            property: property_iri.clone(),
            property_label,
            property_comment,
            value,
            value_entity_kind,
            value_label,
            value_icon,
            is_object_property,
            is_symmetric: false,
            relation_direction: None,
            symmetric_next_cursor: None,
            source_class: None,
            source_class_label: None,
            source_class_icon: None,
            unit,
            unit_label,
            datatype,
            value_status,
            group_total: None,
            backlink_next_cursor: None,
            property_next_cursor,
            is_calculated,
            is_query_property: is_query_prop,
            formula_error,
            calculation_state: None,
            is_empty: false,
            range_class_iri,
            range_class_label,
            range_class_icon,
            file_info,
            min_count: None,
            max_count: None,
            ai_behavior_rules,
            query_config: None,
            is_property_picker: if is_property_picker { Some(true) } else { None },
            depends_on_property: prop_deps.get(property_iri.as_str()).cloned(),
            is_secret: if is_secret_prop { Some(true) } else { None },
        });
    }

    let t_props = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: property loop {}ms",
            t_props.duration_since(t0).as_millis()
        ),
    );

    properties.sort_by(|a, b| {
        let tx_a = max_tx_per_predicate.get(&a.property).copied().unwrap_or(0);
        let tx_b = max_tx_per_predicate.get(&b.property).copied().unwrap_or(0);
        tx_b.cmp(&tx_a)
    });

    {
        let filled_iris: std::collections::HashSet<String> =
            properties.iter().map(|p| p.property.clone()).collect();
        let mut seen = std::collections::HashSet::new();

        for type_thing in &individual.types {
            if let Some(class) = class_cache.get(&type_thing.iri) {
                for (prop_iri, source_class_iri) in &class.properties {
                    if filled_iris.contains(prop_iri) {
                        continue;
                    }
                    if !seen.insert(prop_iri.clone()) {
                        continue;
                    }

                    let Some(prop) = prop_cache.get(prop_iri.as_str()) else {
                        continue;
                    };

                    let property_label = prop.label.clone().unwrap_or_else(|| prop_iri.clone());
                    let property_comment = prop.comment.clone();
                    let is_object_property =
                        prop.property_type == crate::owl::PropertyType::ObjectProperty;

                    let (source_class, source_class_label, source_class_icon) =
                        if source_class_iri != &type_thing.iri {
                            let source_thing = thing_cache
                                .get(source_class_iri)
                                .cloned()
                                .unwrap_or_else(|| crate::owl::Thing::get(conn, source_class_iri));
                            (
                                Some(source_class_iri.clone()),
                                Some(source_thing.label),
                                source_thing.icon,
                            )
                        } else {
                            (None, None, None)
                        };

                    let (unit, unit_label) = if let Some(unit_iri) = &prop.unit {
                        (Some(unit_iri.clone()), resolve_unit_label(conn, unit_iri))
                    } else {
                        (None, None)
                    };

                    // @story foundation:UserStory_1797091167719
                    // @ac foundation:AcceptanceCriterion_1797091225840
                    let is_property_picker = if is_object_property {
                        matches!(
                            prop.ranges.first().map(|s| s.as_str()),
                            Some("rdf:Property")
                                | Some("owl:ObjectProperty")
                                | Some("owl:DatatypeProperty")
                        )
                    } else {
                        false
                    };

                    let (range_class_iri, range_class_label, range_class_icon) =
                        if is_object_property && !is_property_picker {
                            prop.ranges
                                .first()
                                .map(|range_iri| {
                                    let range_thing = thing_cache
                                        .get(range_iri)
                                        .cloned()
                                        .unwrap_or_else(|| crate::owl::Thing::get(conn, range_iri));
                                    (
                                        Some(range_iri.clone()),
                                        Some(range_thing.label),
                                        range_thing.icon,
                                    )
                                })
                                .unwrap_or((None, None, None))
                        } else {
                            (None, None, None)
                        };

                    let ai_behavior_rules = prop.ai_behavior_rules.clone();
                    let calculation_state = if prop.formula.is_some() || prop.aggregation.is_some()
                    {
                        let marker =
                            crate::core_ontology::materialization::formula_materialization_iri(
                                individual_id,
                                prop_iri,
                            );
                        crate::owl::query_by_entity_predicate(
                            conn,
                            &marker,
                            "foundation:materializationState",
                        )
                        .ok()
                        .and_then(|result| {
                            result.triples.into_iter().max_by_key(|triple| triple.tx)
                        })
                        .and_then(|triple| triple.object.as_literal())
                    } else {
                        None
                    };
                    let is_empty = if prop.formula.is_some() || prop.aggregation.is_some() {
                        calculation_state.as_deref() != Some("awaiting_input")
                    } else {
                        prop.query_config.is_none()
                    };

                    properties.push(PropertyValue {
                        default_value: None,
                        default_eligible: None,
                        presentation: None,
                        language: None,
                        property: prop_iri.clone(),
                        property_label,
                        property_comment,
                        value: String::new(),
                        value_entity_kind: None,
                        value_label: None,
                        value_icon: None,
                        is_object_property,
                        is_symmetric: false,
                        relation_direction: None,
                        symmetric_next_cursor: None,
                        source_class,
                        source_class_label,
                        source_class_icon,
                        unit,
                        unit_label,
                        datatype: if !is_object_property {
                            prop.ranges
                                .first()
                                .filter(|r| r.starts_with("xsd:"))
                                .cloned()
                        } else {
                            None
                        },
                        value_status: None,
                        group_total: None,
                        backlink_next_cursor: None,
                        property_next_cursor: None,
                        is_calculated: prop.query_config.is_some()
                            || prop.formula.is_some()
                            || prop.aggregation.is_some(),
                        is_query_property: prop.query_config.is_some(),
                        formula_error: None,
                        calculation_state,
                        is_empty,
                        range_class_iri,
                        range_class_label,
                        range_class_icon,
                        file_info: None,
                        min_count: None,
                        max_count: None,
                        ai_behavior_rules,
                        query_config: None,
                        is_property_picker: if is_property_picker { Some(true) } else { None },
                        depends_on_property: prop_deps.get(prop_iri.as_str()).cloned(),
                        is_secret: None,
                    });
                }
            }
        }
    }

    let t_empty_props = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: empty-props loop {}ms",
            t_empty_props.duration_since(t_props).as_millis()
        ),
    );

    {
        let mut card_map: HashMap<String, (Option<u32>, Option<u32>)> = HashMap::new();
        for type_thing in &individual.types {
            if let Ok(restrictions) =
                crate::owl::cardinality::get_class_cardinality_restrictions(conn, &type_thing.iri)
            {
                for r in restrictions {
                    let entry = card_map.entry(r.property_iri).or_insert((None, None));
                    let min = r.exact.or(r.min);
                    let max = r.exact.or(r.max);
                    if let Some(m) = min {
                        entry.0 = Some(entry.0.map_or(m, |e: u32| e.max(m)));
                    }
                    if let Some(m) = max {
                        entry.1 = Some(entry.1.map_or(m, |e: u32| e.min(m)));
                    }
                }
            }
        }
        for prop in &mut properties {
            if let Some(&(min, max)) = card_map.get(&prop.property) {
                prop.min_count = min;
                prop.max_count = max;
            }
        }
    }

    let t_cardinality = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: cardinality {}ms",
            t_cardinality.duration_since(t_empty_props).as_millis()
        ),
    );

    let mut nodes = Vec::new();
    let mut links = Vec::new();
    let mut added_node_ids = std::collections::HashSet::new();

    nodes.push(GraphNode {
        id: individual_id.to_string(),
        label: label.clone(),
        icon: icon.clone(),
        group: group_individual,
        is_broken_ref: None,
        is_literal: None,
    });
    added_node_ids.insert(individual_id.to_string());

    for class_thing in &individual.types {
        if !added_node_ids.contains(&class_thing.iri) {
            nodes.push(GraphNode {
                id: class_thing.iri.clone(),
                label: class_thing.label.clone(),
                icon: class_thing.icon.clone(),
                group: group_class,
                is_broken_ref: None,
                is_literal: None,
            });
            added_node_ids.insert(class_thing.iri.clone());
        }

        links.push(GraphLink {
            source: individual_id.to_string(),
            target: class_thing.iri.clone(),
            label: "type".to_string(),
        });
    }

    for prop in &properties {
        if prop.is_object_property {
            if !added_node_ids.contains(&prop.value) {
                let related_thing = crate::owl::Thing::get(conn, &prop.value);
                let entity_exists_flag = conn
                    .query_row(
                        "SELECT 1 FROM triples WHERE subject = ?1 AND retracted = 0 LIMIT 1",
                        rusqlite::params![prop.value],
                        |_| Ok(()),
                    )
                    .is_ok();

                nodes.push(GraphNode {
                    id: prop.value.clone(),
                    label: related_thing.label,
                    icon: if entity_exists_flag {
                        related_thing.icon
                    } else {
                        Some("warning".to_string())
                    },
                    group: group_individual,
                    is_broken_ref: if entity_exists_flag { None } else { Some(true) },
                    is_literal: None,
                });
                added_node_ids.insert(prop.value.clone());
            }

            links.push(GraphLink {
                source: individual_id.to_string(),
                target: prop.value.clone(),
                label: prop.property_label.clone(),
            });
        } else {
            let literal_node_id = format!("{}#literal#{}", individual_id, &prop.property);

            if !added_node_ids.contains(&literal_node_id) {
                let display_value = if let Some(unit_label) = &prop.unit_label {
                    format!("{} {}", prop.value, unit_label)
                } else {
                    prop.value.clone()
                };

                nodes.push(GraphNode {
                    id: literal_node_id.clone(),
                    label: display_value,
                    icon: prop.value_icon.clone(),
                    group: group_literal,
                    is_broken_ref: None,
                    is_literal: Some(true),
                });
                added_node_ids.insert(literal_node_id.clone());
            }

            links.push(GraphLink {
                source: individual_id.to_string(),
                target: literal_node_id,
                label: prop.property_label.clone(),
            });
        }
    }

    let t_graph_nodes = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: graph nodes {}ms",
            t_graph_nodes.duration_since(t_cardinality).as_millis()
        ),
    );

    let backlink_source_iris: Vec<String> = {
        let mut seen = std::collections::HashSet::new();
        individual
            .backlinks
            .iter()
            .map(|b| b.subject.clone())
            .filter(|s| seen.insert(s.clone()))
            .collect()
    };

    let source_things = crate::owl::Thing::get_batch(conn, &backlink_source_iris);
    let t_backlink_things = std::time::Instant::now();
    let backlink_entity_kinds =
        crate::core_ontology::entity_kind::resolve_entity_kinds(conn, &backlink_source_iris)
            .map_err(|e| e.to_string())?;
    let t_backlink_kinds = std::time::Instant::now();

    let unique_class_iris: Vec<String> = individual
        .backlinks
        .iter()
        .filter_map(|b| b.source_class.clone())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let class_things = crate::owl::Thing::get_batch(conn, &unique_class_iris);
    let t_backlink_classes = std::time::Instant::now();

    let mut prop_cache: HashMap<String, (String, Option<String>, Vec<crate::owl::DomainLabel>)> =
        HashMap::new();
    {
        let unique_prop_iris: std::collections::HashSet<String> = individual
            .backlinks
            .iter()
            .map(|b| b.predicate.clone())
            .collect();
        for prop_iri in unique_prop_iris {
            let (label, comment, domain_labels) =
                if let Ok(Some(prop)) = Property::get(conn, &prop_iri) {
                    (
                        prop.label.unwrap_or_else(|| prop_iri.clone()),
                        prop.comment,
                        prop.domain_labels,
                    )
                } else {
                    (prop_iri.clone(), None, vec![])
                };
            prop_cache.insert(prop_iri, (label, comment, domain_labels));
        }
    }
    let t_backlink_predicates = std::time::Instant::now();

    let source_status_iris = crate::owl::get_first_iri_property_batch(
        conn,
        &backlink_source_iris,
        "foundation:hasStatus",
    )
    .unwrap_or_default();

    let unique_status_iris: Vec<String> = source_status_iris
        .values()
        .cloned()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let backlink_statuses = unique_status_iris.len();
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
    let t_backlink_statuses = std::time::Instant::now();

    for b in &individual.backlinks {
        if !added_node_ids.contains(&b.subject) {
            let thing = source_things
                .get(&b.subject)
                .cloned()
                .unwrap_or_else(|| crate::owl::Thing::get(conn, &b.subject));
            nodes.push(GraphNode {
                id: b.subject.clone(),
                label: thing.label,
                icon: thing.icon,
                group: group_individual,
                is_broken_ref: None,
                is_literal: None,
            });
            added_node_ids.insert(b.subject.clone());
        }

        let prop_label = prop_cache
            .get(&b.predicate)
            .map(|(l, _, dls)| {
                b.source_class
                    .as_deref()
                    .and_then(|cls| dls.iter().find(|dl| dl.domain == cls))
                    .map(|dl| {
                        dl.inverse_label
                            .as_deref()
                            .unwrap_or(&dl.forward_label)
                            .to_string()
                    })
                    .unwrap_or_else(|| l.clone())
            })
            .unwrap_or_else(|| b.predicate.clone());

        links.push(GraphLink {
            source: b.subject.clone(),
            target: individual_id.to_string(),
            label: prop_label,
        });
    }

    // Must match PAGE_SIZE in `inspector__get_backlink_page` — both define the keyset
    // boundary so page-1 (snapshot) and page-2+ (paginated) never duplicate or skip.
    const BACKLINK_PAGE_SIZE: usize = 5;

    // For each group (predicate × source_class) that overflows the snapshot page, compute the
    // composite cursor (last_tx, subject) of the PAGE_SIZE-th item in `last_tx DESC, subject ASC`
    // order — the boundary the frontend must echo to `inspector__get_backlink_page`.
    //
    // Backlinks arrive ordered last_tx DESC, subject ASC from get_backlinks_grouped_limited.
    // We accumulate at most PAGE_SIZE items per group and record: the minimum last_tx seen among
    // those items, and — among items that share that minimum last_tx — the maximum subject
    // (the last one in ASC order included in the page). That pair (min_tx, max_subject_at_min_tx)
    // is exactly what the composite cursor predicate `(last_tx < cursor_tx) OR
    // (last_tx = cursor_tx AND subject > cursor_subject)` expects.
    let mut group_cursor: HashMap<(String, Option<String>), Option<BacklinkCursor>> = {
        // Per group: (items_seen, min_last_tx, max_subject_at_min_tx, group_total)
        let mut counts: HashMap<(String, Option<String>), (usize, i64, String, usize)> =
            HashMap::new();
        for b in &individual.backlinks {
            let key = (b.predicate.clone(), b.source_class.clone());
            let entry = counts
                .entry(key)
                .or_insert((0, i64::MAX, String::new(), b.group_total));
            if entry.0 < BACKLINK_PAGE_SIZE {
                entry.0 += 1;
                if b.last_tx < entry.1 {
                    entry.1 = b.last_tx;
                    entry.2 = b.subject.clone();
                } else if b.last_tx == entry.1 && b.subject > entry.2 {
                    entry.2 = b.subject.clone();
                }
            }
        }
        counts
            .into_iter()
            .map(|(key, (_, min_tx, boundary_subject, total))| {
                let cursor = if total > BACKLINK_PAGE_SIZE {
                    Some(BacklinkCursor {
                        last_tx: min_tx,
                        subject: boundary_subject,
                    })
                } else {
                    None
                };
                (key, cursor)
            })
            .collect()
    };

    let backlinks: Vec<PropertyValue> = Vec::new();
    for b in &individual.backlinks {
        let (property_label, property_comment) = {
            let cached = prop_cache.get(&b.predicate);
            let resolved_label = b
                .source_class
                .as_deref()
                .and_then(|cls| {
                    cached.and_then(|(_, _, dls)| {
                        dls.iter()
                            .find(|dl| dl.domain == cls)
                            .or_else(|| dls.iter().find(|dl| dl.domain == "owl:Thing"))
                    })
                })
                .map(|dl| {
                    dl.inverse_label
                        .as_deref()
                        .unwrap_or(&dl.forward_label)
                        .to_string()
                })
                .or_else(|| cached.map(|(l, _, _)| l.clone()))
                .unwrap_or_else(|| b.predicate.clone());
            let comment = cached.and_then(|(_, c, _)| c.clone());
            (resolved_label, comment)
        };

        let source_thing = source_things
            .get(&b.subject)
            .cloned()
            .unwrap_or_else(|| crate::owl::Thing::get(conn, &b.subject));

        let (source_class_iri, source_class_label) = match &b.source_class {
            Some(class_iri) => {
                let label = class_things
                    .get(class_iri)
                    .map(|t| t.label.clone())
                    .unwrap_or_else(|| class_iri.clone());
                (Some(class_iri.clone()), Some(label))
            }
            None => (None, None),
        };

        let value_status = source_status_iris
            .get(&b.subject)
            .and_then(|status_iri| status_cache.get(status_iri))
            .cloned();

        let backlink_next_cursor = group_cursor
            .remove(&(b.predicate.clone(), b.source_class.clone()))
            .flatten();

        properties.push(PropertyValue {
            default_value: None,
            default_eligible: None,
            presentation: None,
            language: None,
            property: b.predicate.clone(),
            property_label,
            property_comment,
            value: b.subject.clone(),
            value_entity_kind: backlink_entity_kinds.get(&b.subject).copied(),
            value_label: Some(source_thing.label),
            value_icon: source_thing.icon,
            is_object_property: true,
            is_symmetric: false,
            relation_direction: None,
            symmetric_next_cursor: None,
            source_class: source_class_iri,
            source_class_label,
            source_class_icon: None,
            unit: None,
            unit_label: None,
            datatype: None,
            value_status,
            group_total: Some(b.group_total),
            backlink_next_cursor,
            property_next_cursor: None,
            is_calculated: false,
            is_query_property: false,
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
            query_config: None,
            is_property_picker: None,
            depends_on_property: None,
            is_secret: None,
        });
    }

    let t_backlinks = std::time::Instant::now();
    if t_backlinks.duration_since(t_graph_nodes).as_millis() >= 100 {
        crate::commands::logging::log_backend("debug", &format!(
            "[INSPECTOR] {individual_id}: backlink_metadata sources={} classes={} predicates={} statuses={backlink_statuses} things_ms={} kinds_ms={} classes_ms={} predicates_ms={} statuses_ms={} assembly_ms={}",
            backlink_source_iris.len(), unique_class_iris.len(), prop_cache.len(),
            t_backlink_things.duration_since(t_graph_nodes).as_millis(),
            t_backlink_kinds.duration_since(t_backlink_things).as_millis(),
            t_backlink_classes.duration_since(t_backlink_kinds).as_millis(),
            t_backlink_predicates.duration_since(t_backlink_classes).as_millis(),
            t_backlink_statuses.duration_since(t_backlink_predicates).as_millis(),
            t_backlinks.duration_since(t_backlink_statuses).as_millis(),
        ));
    }
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: backlinks section {}ms",
            t_backlinks.duration_since(t_graph_nodes).as_millis()
        ),
    );

    let status = resolve_entity_status(conn, &properties);

    let mut required_fields: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for type_thing in &individual.types {
        if let Ok(restrictions) =
            crate::owl::cardinality::get_class_cardinality_restrictions(conn, &type_thing.iri)
        {
            for r in restrictions {
                if r.is_required() && seen.insert(r.property_iri.clone()) {
                    required_fields.push(r.property_iri);
                }
            }
        }
    }

    let mut allowed_statuses: Vec<StatusInfo> = Vec::new();
    let mut seen_status_iris = std::collections::HashSet::new();
    for type_thing in &individual.types {
        let status_iris =
            crate::owl::get_all_iri_properties(conn, &type_thing.iri, "foundation:allowedStatus")
                .unwrap_or_default();
        for status_iri in status_iris {
            if seen_status_iris.insert(status_iri.clone()) {
                let thing = crate::owl::Thing::get(conn, &status_iri);
                let (icon, color) =
                    crate::core_ontology::status::resolve_status_appearance(conn, &status_iri);
                allowed_statuses.push(StatusInfo {
                    iri: status_iri,
                    label: thing.label,
                    icon,
                    color,
                });
            }
        }
    }

    let t_tail = std::time::Instant::now();
    crate::commands::logging::log_backend(
        "debug",
        &format!(
            "[INSPECTOR] {individual_id}: tail (status+required+allowed) {}ms | TOTAL {}ms",
            t_tail.duration_since(t_backlinks).as_millis(),
            t_tail.duration_since(t0).as_millis(),
        ),
    );

    Ok(EntityData {
        id: individual_id.to_string(),
        label,
        icon,
        comment,
        is_class: false,
        is_locked: crate::owl::is_system_locked(conn, individual_id),
        allowed_statuses,
        types: individual.types.clone(),
        super_classes: vec![],
        sub_classes: vec![],
        disjoint_groups: vec![],
        instances: vec![],
        properties,
        inspector_property_order: None,
        property_order_fingerprint: None,
        backlinks,
        status,
        required_fields,
        nodes,
        links,
        related_processes: vec![],
        applicable_automations: vec![],
        snapshot_tx: 0,
    })
}
