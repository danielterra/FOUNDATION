use super::ToolResult;
use crate::eavto::Connection;
use crate::owl::{defaults, OwlError, Property, PropertyType};
use rusqlite;
use serde_json::{json, Value};

#[cfg(test)]
#[path = "property_tests.rs"]
mod tests;

pub fn define_property(
    conn: &mut Connection,
    args: &Value,
    app: Option<&tauri::AppHandle>,
    rolled_back: &mut bool,
) -> ToolResult {
    super::batch::run_atomic_observed(conn, args, app, rolled_back, define_property_one)
}

// @story foundation:UserStory_1798649316758
// @ac foundation:AcceptanceCriterion_1798649316266
enum DefaultChange {
    Keep,
    Set(String),
    Clear,
}

fn default_change(args: &Value) -> crate::owl::Result<DefaultChange> {
    let clear = match &args["clear_default"] {
        Value::Bool(flag) => *flag,
        Value::Null => false,
        _ => return Err(OwlError::ValidationError("clear_default must be a boolean".into())),
    };
    match &args["default_value"] {
        Value::Null if clear => Ok(DefaultChange::Clear),
        Value::Null => Ok(DefaultChange::Keep),
        _ if clear => Err(OwlError::ValidationError(
            "Do not combine default_value with clear_default=true".into(),
        )),
        // Keep the lexical form. In particular, never parse a decimal string as f64.
        Value::String(v) => Ok(DefaultChange::Set(v.clone())),
        Value::Number(v) => Ok(DefaultChange::Set(v.to_string())),
        Value::Bool(v) => Ok(DefaultChange::Set(v.to_string())),
        _ => Err(OwlError::ValidationError(
            "default_value must be a string, number or boolean".into(),
        )),
    }
}

// The base ontology defines hasStatus on these four domains. A single
// unrelated domain can be repaired by restoring the complete base definition.
const STATUS_DOMAINS: &[&str] = &[
    "foundation:Continuant",
    "foundation:Occurrent",
    "foundation:Organization",
    "foundation:Quality",
];

fn status_definition_error(
    existing_domains: &[String],
    requested_domains: &[String],
    property_type: PropertyType,
    range: Option<&str>,
) -> Option<String> {
    if property_type != PropertyType::ObjectProperty || range != Some("foundation:Status") {
        return Some("foundation:hasStatus must remain an object property with range foundation:Status. Use describe_property to inspect it and preserve its canonical type and range.".into());
    }
    if !STATUS_DOMAINS.iter().all(|domain| requested_domains.iter().any(|d| d == domain)) {
        return Some("foundation:hasStatus requires the complete base domains (Continuant, Occurrent, Organization, Quality). Call describe_property and reuse the inherited property where applicable. Preserve all existing domains when using define_property.".into());
    }
    let canonical_repair = existing_domains.len() == 1
        && !STATUS_DOMAINS.contains(&existing_domains[0].as_str())
        && requested_domains.len() == STATUS_DOMAINS.len()
        && STATUS_DOMAINS.iter().all(|domain| requested_domains.iter().any(|d| d == domain));
    if !canonical_repair && existing_domains.iter().any(|domain| !requested_domains.contains(domain)) {
        return Some("Cannot remove domains from global foundation:hasStatus. Reuse the inherited property where applicable. Call describe_property for foundation:hasStatus and preserve every existing domain when using define_property.".into());
    }
    None
}

pub(super) fn define_property_one(conn: &mut Connection, args: &Value) -> ToolResult {
    if let Some(result) = super::individual::reserved_mutation(args) {
        return result;
    }
    let iri = match args.get("iri").and_then(|v| v.as_str()) {
        Some(iri) => iri,
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: iri".to_string()),
                concept: None,
            }
        }
    };

    let existing = match Property::get(conn, iri) {
        Ok(existing) => existing,
        Err(error) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(format!("Cannot inspect {iri} before updating it: {error}")),
                concept: None,
            };
        }
    };
    let is_new = existing.is_none();

    let label = args
        .get("label")
        .and_then(|v| v.as_str())
        .or_else(|| existing.as_ref().and_then(|p| p.label.as_deref()));

    if is_new && label.is_none() {
        return ToolResult {
            success: false,
            result: None,
            error: Some(
                "Missing required parameter: label (required when creating a new property)"
                    .to_string(),
            ),
            concept: None,
        };
    }

    let property_type = match args.get("property_type").and_then(|v| v.as_str()) {
        Some("object") => PropertyType::ObjectProperty,
        Some("datatype") => PropertyType::DatatypeProperty,
        Some(other) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some(format!(
                    "Invalid property_type '{}'. Must be 'object' or 'datatype'",
                    other
                )),
                concept: None,
            }
        }
        None if is_new => return ToolResult {
            success: false,
            result: None,
            error: Some(
                "Missing required parameter: property_type (required when creating a new property)"
                    .to_string(),
            ),
            concept: None,
        },
        None => existing
            .as_ref()
            .map(|p| p.property_type)
            .unwrap_or(PropertyType::ObjectProperty),
    };

    // domains[]: if provided, REPLACES existing domains; otherwise preserve existing
    let domain_strings: Vec<String> =
        if let Some(arr) = args.get("domains").and_then(|v| v.as_array()) {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect()
        } else {
            existing
                .as_ref()
                .map(|p| p.domains.clone())
                .unwrap_or_default()
        };
    let domains: Vec<&str> = domain_strings.iter().map(|s| s.as_str()).collect();

    let range = args.get("range").and_then(|v| v.as_str()).or_else(|| {
        existing
            .as_ref()
            .and_then(|p| p.ranges.first().map(|s| s.as_str()))
    });

    if iri == "foundation:hasStatus" {
        if let Some(property) = existing.as_ref() {
            // assert() writes one range. Require an explicit repair when the
            // stored range set is already invalid or ambiguous.
            let error = if args.get("range").is_none() && property.ranges.len() != 1 {
                Some("Inspect foundation:hasStatus with describe_property and explicitly restore its single range foundation:Status.".to_string())
            } else {
                status_definition_error(&property.domains, &domain_strings, property_type, range)
            };
            if let Some(error) = error {
                return ToolResult { success: false, result: None, error: Some(error), concept: None };
            }
        }
    }

    let comment = args.get("comment").and_then(|v| v.as_str());

    let unit = args
        .get("unit")
        .and_then(|v| v.as_str())
        .or_else(|| existing.as_ref().and_then(|p| p.unit.as_deref()));

    let label_str = label.unwrap_or("");

    match (|| {
        let change = default_change(args)?;
        let schema_change = is_new || args.as_object().is_some_and(|fields| {
            fields.iter().any(|(key, value)| {
                !value.is_null()
                    && !matches!(key.as_str(), "iri" | "default_value" | "clear_default" | "reason")
            })
        });
        if !schema_change {
            // A default-only edit must not reassert labels, domains, ranges or units.
            crate::owl::check_system_locked(conn, iri, None)?;
            if matches!(change, DefaultChange::Keep) {
                return Ok(json!({"iri": iri, "backfilled": 0}));
            }
        }
        if !is_new && matches!(change, DefaultChange::Clear) {
            defaults::configure(conn, iri, None, "ai").map_err(OwlError::ValidationError)?;
        }
        let adds_calculation = ["formula", "aggregation", "query_config"]
            .iter()
            .any(|key| args[*key].is_string());
        if adds_calculation && (matches!(change, DefaultChange::Set(_))
            || (!is_new && defaults::get(conn, iri).map_err(OwlError::ValidationError)?.is_some()))
        {
            return Err(OwlError::ValidationError(
                "A calculated property cannot have a default. Clear the default before adding a calculation.".into(),
            ));
        }
        // @story foundation:UserStory_1797955838984
        // @ac foundation:AcceptanceCriterion_1797955881481
        // Validate the complete definition before replacing any existing schema.
        if let Some(expression) = args.get("aggregation").and_then(Value::as_str) {
            let call = crate::owl::aggregation::parse_aggregation_call(expression)
                .map_err(crate::owl::OwlError::ValidationError)?;
            if call.temporal.is_some() {
                if range != Some("rdf:JSON") || domains.is_empty()
                    || property_type != PropertyType::DatatypeProperty
                    || args.get("formula").and_then(Value::as_str).is_some()
                    || args.get("query_config").and_then(Value::as_str).is_some()
                {
                    return Err(crate::owl::OwlError::ValidationError(
                        "Temporal aggregation requires an owner domain and range rdf:JSON".into(),
                    ));
                }
                if call.temporal_predicates().iter().any(|p| p == iri) {
                    return Err(crate::owl::OwlError::ValidationError(
                        "A temporal aggregation cannot reference itself".into(),
                    ));
                }
                crate::owl::aggregation::validate_aggregation_references(conn, expression)?;
            }
        }
        if schema_change {
            Property::new(iri).assert(
                conn,
                property_type,
                label_str,
                comment,
                &domains,
                range,
                unit,
                "ai",
            )?;
        }

        let has_formula = args.get("formula").and_then(|v| v.as_str()).is_some();
        let has_aggregation = args.get("aggregation").and_then(|v| v.as_str()).is_some();

        if (has_formula || has_aggregation) && args.get("query_config").and_then(Value::as_str).is_some() {
            return Err(crate::owl::OwlError::ValidationError(
                "query_config cannot share the same property with formula or aggregation. Use a query ObjectProperty and a separate DatatypeProperty for the calculation.".into(),
            ));
        }

        if has_formula && has_aggregation {
            return Err(crate::owl::OwlError::ValidationError(
                "A property cannot have both 'formula' and 'aggregation' at the same time. \
                 Use only one of the two fields."
                    .to_string(),
            ));
        }

        if let Some(formula_str) = args.get("formula").and_then(|v| v.as_str()) {
            if property_type != PropertyType::DatatypeProperty {
                return Err(crate::owl::OwlError::ValidationError(
                    "formula is only supported on datatype properties".to_string(),
                ));
            }
            crate::owl::formula::validate_expression(formula_str)?;
            crate::owl::formula::validate_references_numeric(conn, formula_str)?;
            // Shape first, then cycles: a typo should be refused here, not turn into
            // a failure on every instance of the class later.
            crate::owl::expr::validate_syntax(formula_str).map_err(|e| {
                crate::owl::OwlError::ValidationError(format!("Formula syntax error: {}", e))
            })?;
            crate::owl::formula::validate_no_cycle(conn, iri, formula_str)?;
            use crate::eavto::{store, Object, Triple};
            store::assert_triples(
                conn,
                &[Triple::new(
                    iri,
                    "foundation:formula",
                    Object::Literal {
                        value: formula_str.to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                )],
                "ai",
            )?;
            super::batch::queue_formula_recalc(iri.to_string());
        }

        if let Some(aggregation_str) = args.get("aggregation").and_then(|v| v.as_str()) {
            if property_type != PropertyType::DatatypeProperty {
                return Err(crate::owl::OwlError::ValidationError(
                    "aggregation is only supported on datatype properties".to_string(),
                ));
            }
            crate::owl::aggregation::validate_aggregation(aggregation_str)?;
            crate::owl::aggregation::validate_aggregation_references(conn, aggregation_str)?;
            use crate::eavto::{store, Object, Triple};
            store::assert_triples(
                conn,
                &[Triple::new(
                    iri,
                    "foundation:aggregation",
                    Object::Literal {
                        value: aggregation_str.to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                )],
                "ai",
            )?;
            super::batch::queue_formula_recalc(iri.to_string());
        }

        if let Some(query_config_str) = args.get("query_config").and_then(|v| v.as_str()) {
            if property_type != PropertyType::ObjectProperty {
                return Err(crate::owl::OwlError::ValidationError(
                    "query_config is only supported on object properties".to_string(),
                ));
            }
            let config = crate::owl::query_property::parse_query_config(query_config_str)
                .map_err(|e| crate::owl::OwlError::ValidationError(e))?;
            crate::owl::query_property::validate_query_config(conn, &config)?;
            use crate::eavto::{store, Object, Triple};
            store::assert_triples(
                conn,
                &[Triple::new(
                    iri,
                    "foundation:queryConfig",
                    Object::Literal {
                        value: query_config_str.to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                )],
                "ai",
            )?;
            for domain_iri in &domain_strings {
                let instance_iris: Vec<String> = conn
                    .prepare("SELECT DISTINCT subject FROM triples_current WHERE predicate = 'rdf:type' AND object = ?")
                    .ok()
                    .and_then(|mut stmt| {
                        stmt.query_map(rusqlite::params![domain_iri], |row| row.get::<_, String>(0))
                            .ok()
                            .map(|rows| rows.filter_map(|r| r.ok()).collect())
                    })
                    .unwrap_or_default();
                for instance_iri in instance_iris {
                    super::batch::queue_event("entity-updated", json!({"entityId": instance_iri}));
                }
            }
        }

        // Create DomainLabel entries for domain-specific labels
        if let Some(dl_array) = args.get("domain_labels").and_then(|v| v.as_array()) {
            use crate::eavto::{store, Object, Triple};
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            for (i, entry) in dl_array.iter().enumerate() {
                let domain = match entry.get("domain").and_then(|v| v.as_str()) {
                    Some(d) => d,
                    None => continue,
                };
                let forward = match entry.get("forward_label").and_then(|v| v.as_str()) {
                    Some(f) => f,
                    None => continue,
                };
                let dl_iri = format!("foundation:DomainLabel_{now}_{i}");
                let mut dl_triples = vec![
                    Triple::new(
                        &dl_iri,
                        "rdf:type",
                        Object::Iri("foundation:DomainLabel".to_string()),
                    ),
                    Triple::new(
                        &dl_iri,
                        "foundation:onProperty",
                        Object::Iri(iri.to_string()),
                    ),
                    Triple::new(
                        &dl_iri,
                        "foundation:forDomain",
                        Object::Iri(domain.to_string()),
                    ),
                    Triple::new(
                        &dl_iri,
                        "foundation:forwardLabel",
                        Object::Literal {
                            value: forward.to_string(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        },
                    ),
                ];
                if let Some(inverse) = entry.get("inverse_label").and_then(|v| v.as_str()) {
                    dl_triples.push(Triple::new(
                        &dl_iri,
                        "foundation:inverseLabel",
                        Object::Literal {
                            value: inverse.to_string(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        },
                    ));
                }
                store::assert_triples(conn, &dl_triples, "ai")?;
            }
        }

        let backfilled = match change {
            DefaultChange::Set(value) => defaults::configure(conn, iri, Some(&value), "ai")
                .map_err(OwlError::ValidationError)?,
            DefaultChange::Clear | DefaultChange::Keep => 0,
        };
        super::batch::queue_event("entity-updated", json!({"entityId": iri}));
        for domain_iri in &domain_strings {
            super::batch::queue_event("entity-updated", json!({"entityId": domain_iri}));
        }

        Ok::<_, crate::owl::OwlError>(json!({
            "iri": iri,
            "backfilled": backfilled,
        }))
    })() {
        Ok(result) => ToolResult {
            success: true,
            result: Some(result),
            error: None,
            concept: None,
        },
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e.to_string()),
            concept: None,
        },
    }
}

pub fn retract_property(
    conn: &mut Connection,
    args: &Value,
    app: Option<&tauri::AppHandle>,
) -> ToolResult {
    super::batch::run_atomic(conn, args, app, |conn, op| {
        if let Some(result) = super::individual::reserved_mutation(op) {
            return result;
        }
        let iri = match op.get("iri").and_then(|v| v.as_str()) {
            Some(iri) => iri,
            None => {
                return ToolResult {
                    success: false,
                    result: None,
                    error: Some("Missing required parameter: iri".to_string()),
                    concept: None,
                }
            }
        };

        match Property::retract(conn, iri, "ai") {
            Ok(_) => {
                super::batch::queue_event("entity-updated", serde_json::json!({"entityId": iri}));
                ToolResult {
                    success: true,
                    result: Some(serde_json::json!({"iri": iri})),
                    error: None,
                    concept: None,
                }
            }
            Err(e) => ToolResult {
                success: false,
                result: None,
                error: Some(e.to_string()),
                concept: None,
            },
        }
    })
}

pub fn describe_property(conn: &Connection, args: &Value) -> ToolResult {
    // @story foundation:UserStory_1774129467392
    // @ac foundation:AcceptanceCriterion_1780759089561
    // @ac foundation:AcceptanceCriterion_1780759089594
    // @ac foundation:AcceptanceCriterion_1780759089627
    // @ac foundation:AcceptanceCriterion_1780759089661
    // @ac foundation:AcceptanceCriterion_1780759089695
    // @story foundation:UserStory_1775573595027
    // @ac foundation:AcceptanceCriterion_1780780478669
    // @ac foundation:AcceptanceCriterion_1780780478727
    // @ac foundation:AcceptanceCriterion_1780780478766
    // @ac foundation:AcceptanceCriterion_1780780478802
    // @ac foundation:AcceptanceCriterion_1780780478844
    super::batch::run_multi_read(conn, args, describe_property_one)
}

fn describe_property_one(conn: &Connection, args: &Value) -> ToolResult {
    if args.get("iri").is_some() {
        get_property_one(conn, args)
    } else {
        search_properties_one(conn, args)
    }
}

fn is_valid_iri(iri: &str) -> bool {
    !iri.is_empty() && iri.contains(':')
}

fn get_property_one(conn: &Connection, args: &Value) -> ToolResult {
    let iri = match args.get("iri").and_then(|v| v.as_str()) {
        Some(iri) => iri,
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Missing required parameter: iri".to_string()),
                concept: None,
            }
        }
    };

    if !is_valid_iri(iri) {
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!(
                "Invalid IRI '{}': an IRI must contain ':' (e.g. 'foundation:hasStatus' or 'http://example.org/prop'). Use the 'query' field for keyword search instead.",
                iri
            )),
            concept: None,
        };
    }

    match (|| {
        let prop = Property::get(conn, iri)?
            .ok_or_else(|| crate::owl::OwlError::NotFound(iri.to_string()))?;

        let property_type = match prop.property_type {
            PropertyType::ObjectProperty => "object",
            PropertyType::DatatypeProperty => "datatype",
            PropertyType::AnnotationProperty => "annotation",
            PropertyType::RdfProperty => "rdf",
        };

        Ok::<_, crate::owl::OwlError>(json!({
            "iri": prop.iri,
            "label": prop.label,
            "comment": prop.comment,
            "property_type": property_type,
            "domains": prop.domains,
            "ranges": prop.ranges,
            "unit": prop.unit,
            "formula": prop.formula,
            "aggregation": prop.aggregation,
            "query_config": prop.query_config,
            "default_value": defaults::get(conn, iri).map_err(OwlError::ValidationError)?,
            "default_eligible": defaults::eligible(conn, iri).map_err(OwlError::ValidationError)?,
            "aiBehaviorRules": prop.ai_behavior_rules,
        }))
    })() {
        Ok(result) => ToolResult {
            success: true,
            result: Some(result),
            error: None,
            concept: None,
        },
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e.to_string()),
            concept: None,
        },
    }
}

fn search_properties_one(conn: &Connection, args: &Value) -> ToolResult {
    let query_str = args.get("query").and_then(|v| v.as_str()).unwrap_or("");

    let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(50) as usize;

    let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;

    match (|| {
        let query_lower = query_str.to_lowercase();

        // Filter and count are pushed to SQL; full Property objects are only
        // materialised for the requested page slice.
        let (light_items, total) = Property::search_filtered(conn, &query_lower, limit, offset)?;

        // Materialise the full Property for each page item to get domains/ranges/etc.
        let page_iris: Vec<&str> = light_items.iter().map(|(iri, _)| iri.as_str()).collect();
        let prop_map = Property::get_batch(conn, &page_iris)?;

        let properties: Vec<Value> = light_items
            .into_iter()
            .filter_map(|(iri, matched_label)| {
                let prop = prop_map.get(&iri)?;

                let property_type = match prop.property_type {
                    PropertyType::ObjectProperty => "object",
                    PropertyType::DatatypeProperty => "datatype",
                    PropertyType::AnnotationProperty => "annotation",
                    PropertyType::RdfProperty => "rdf",
                };

                let mut entry = json!({
                    "iri": prop.iri,
                    "label": prop.label,
                    "property_type": property_type,
                    "domains": prop.domains,
                    "ranges": prop.ranges,
                    "aiBehaviorRules": prop.ai_behavior_rules,
                });
                if let Some(m) = matched_label {
                    entry["matchedLabel"] = json!(m);
                }
                Some(entry)
            })
            .collect();

        let count = properties.len();
        Ok::<_, crate::owl::OwlError>(json!({
            "properties": properties,
            "count": count,
            "total": total,
            "limit": limit,
            "offset": offset,
        }))
    })() {
        Ok(result) => ToolResult {
            success: true,
            result: Some(result),
            error: None,
            concept: None,
        },
        Err(e) => ToolResult {
            success: false,
            result: None,
            error: Some(e.to_string()),
            concept: None,
        },
    }
}
