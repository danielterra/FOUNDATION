use super::scoring::{
    entity_type_matches, matched_properties_for_tokens, score_entity_against_tokens,
};
use super::SearchResult;
use crate::core_ontology::status::get_entity_status_info;
use crate::owl::{
    icon_iri_to_display, Class, Connection, Individual, Object, OwlError, Result, Thing,
};

const BROWSE_PREFETCH_EXTRA: usize = 1000;

// Class browsing already loaded the current forward facts. Resolve status from
// those facts without loading the entity's potentially dense backlinks.
fn browse_status(
    conn: &Connection,
    triples: &[crate::eavto::Triple],
) -> Option<(String, String, Option<String>, Option<String>)> {
    for iri in triples.iter()
        .filter(|triple| !matches!(triple.predicate.as_str(), "rdf:type" | "rdfs:label" | "rdfs:comment" | "foundation:hasIcon"))
        .filter_map(|triple| triple.object.as_iri())
    {
        if crate::owl::is_instance_of(conn, iri, "foundation:Status") {
            let label = Thing::get(conn, iri).label;
            let (icon, color) = crate::core_ontology::status::resolve_status_appearance(conn, iri);
            return Some((iri.to_string(), label, color, icon));
        }
    }
    None
}

pub(super) fn enrich_from_triples(
    conn: &Connection,
    iri: &str,
    triples: &[crate::eavto::Triple],
    matched_properties: Vec<serde_json::Value>,
) -> SearchResult {
    enrich_with_status(conn, iri, triples, matched_properties, get_entity_status_info(conn, iri))
}

fn enrich_browse_from_triples(
    conn: &Connection,
    iri: &str,
    triples: &[crate::eavto::Triple],
) -> SearchResult {
    enrich_with_status(conn, iri, triples, Vec::new(), browse_status(conn, triples))
}

fn enrich_with_status(
    conn: &Connection,
    iri: &str,
    triples: &[crate::eavto::Triple],
    matched_properties: Vec<serde_json::Value>,
    status_info: Option<(String, String, Option<String>, Option<String>)>,
) -> SearchResult {
    let label = triples
        .iter()
        .find(|t| t.predicate == "rdfs:label")
        .and_then(|t| t.object.as_literal())
        .map(|s| s.to_string())
        .unwrap_or_else(|| iri.to_string());

    let icon = triples
        .iter()
        .find(|t| t.predicate == "foundation:hasIcon")
        .and_then(|t| match &t.object {
            Object::Iri(iri) => icon_iri_to_display(conn, iri),
            Object::Literal { value, .. } => Some(crate::owl::icon_literal_to_display(value)),
            _ => None,
        });

    let type_iri = triples
        .iter()
        .filter(|t| t.predicate == "rdf:type")
        .filter_map(|t| t.object.as_iri())
        .find(|iri| {
            !iri.starts_with("owl:") && !iri.starts_with("rdf:") && !iri.starts_with("rdfs:")
        })
        .or_else(|| {
            triples
                .iter()
                .find(|t| t.predicate == "rdf:type")
                .and_then(|t| t.object.as_iri())
        })
        .map(|s| s.to_string());

    let is_class = type_iri.as_deref() == Some("owl:Class");
    let entity_type = if is_class { "class" } else { "individual" }.to_string();

    let class_type = if is_class {
        None
    } else {
        type_iri.as_deref().and_then(|t| {
            if t.starts_with("owl:") || t.starts_with("rdf:") || t.starts_with("rdfs:") {
                None
            } else {
                let type_thing = Thing::get(conn, t);
                Some(serde_json::json!({
                    "iri": t,
                    "label": type_thing.label,
                    "icon": type_thing.icon,
                }))
            }
        })
    };

    let status = status_info.map(|(s_iri, s_label, s_color, s_icon)| {
        serde_json::json!({
            "iri": s_iri,
            "label": s_label,
            "icon": s_icon,
            "color": s_color,
        })
    });

    SearchResult {
        id: iri.to_string(),
        label,
        icon,
        entity_type,
        matched_properties,
        class_type,
        status,
    }
}

// @ac foundation:AcceptanceCriterion_1797288527255
pub(super) fn search_structured(
    conn: &Connection,
    tokens: &[String],
    _entity_type_filter: Option<&str>,
    class_iri: Option<&str>,
    filters: Option<&[(String, String, String)]>,
    include_retracted: bool,
    limit: usize,
    offset: usize,
) -> Result<(Vec<SearchResult>, usize)> {
    use crate::eavto::query;

    let filters = filters.filter(|filters| class_iri.is_none() || !filters.is_empty());
    let candidate_iris: Vec<String> = if let Some(f) = filters {
        let constraint_refs: Vec<crate::eavto::query::PropertyFilter> = f
            .iter()
            .map(|(d, v, o)| {
                crate::eavto::query::PropertyFilter::Compare(d.as_str(), v.as_str(), o.as_str())
            })
            .collect();
        if let Some(concept) = class_iri {
            let (iris, _) = Individual::find_by_class_and_properties_with_options(
                conn,
                concept,
                &constraint_refs,
                include_retracted,
                usize::MAX,
                0,
                None,
            )?;
            iris
        } else {
            let (iris, _) = query::find_by_properties_with_options(
                conn,
                &constraint_refs,
                include_retracted,
                usize::MAX,
                0,
            )
            .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
            iris
        }
    } else if let Some(concept) = class_iri {
        if include_retracted {
            Individual::find_by_class_with_date_range(conn, concept, None, None, true)?
        } else {
            Class::get_instances(conn, concept)?
        }
    } else {
        return Err(OwlError::InvalidOperation(
            "structured search requires class_iri or filters".to_string(),
        ));
    };

    let load_batch = |subjects: &[String]| -> Result<std::collections::HashMap<String, Vec<crate::eavto::Triple>>> {
        let active = query::batch_load_triples_for_subjects(conn, subjects)
            .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
        if !include_retracted {
            return Ok(active);
        }
        let missing: Vec<String> = subjects.iter()
            .filter(|s| !active.contains_key(s.as_str()))
            .cloned()
            .collect();
        if missing.is_empty() {
            return Ok(active);
        }
        let retracted = query::batch_load_retracted_triples_for_subjects(conn, &missing)
            .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
        let mut combined = active;
        combined.extend(retracted);
        Ok(combined)
    };

    if tokens.is_empty() {
        let total = candidate_iris.len();
        let page: Vec<String> = candidate_iris
            .into_iter()
            .skip(offset)
            .take(limit)
            .collect();
        let batch = load_batch(&page)?;
        let results: Vec<SearchResult> = page
            .iter()
            .map(|iri| {
                let empty = vec![];
                let triples = batch.get(iri.as_str()).unwrap_or(&empty);
                if class_iri.is_some() && filters.is_none() && !include_retracted {
                    enrich_browse_from_triples(conn, iri, triples)
                } else {
                    enrich_from_triples(conn, iri, triples, vec![])
                }
            })
            .collect();
        return Ok((results, total));
    }

    let batch = load_batch(&candidate_iris)?;

    let mut scored: Vec<(String, i32)> = Vec::new();
    for iri in &candidate_iris {
        let empty = vec![];
        let triples = batch.get(iri.as_str()).unwrap_or(&empty);
        let mut matched_props = vec![];
        if let Some(score) = score_entity_against_tokens(iri, triples, tokens, &mut matched_props) {
            scored.push((iri.clone(), score));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1));

    let total = scored.len();
    let page: Vec<String> = scored
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(iri, _)| iri)
        .collect();

    let page_batch = load_batch(&page)?;

    let results: Vec<SearchResult> = page
        .iter()
        .map(|iri| {
            let empty = vec![];
            let triples = page_batch.get(iri.as_str()).unwrap_or(&empty);
            let mut matched_props = vec![];
            score_entity_against_tokens(iri, triples, tokens, &mut matched_props);
            enrich_from_triples(conn, iri, triples, matched_props)
        })
        .collect();

    Ok((results, total))
}

// @story foundation:UserStory_1774129503369
// @ac foundation:AcceptanceCriterion_1780759287628
// @ac foundation:AcceptanceCriterion_1780759287681
// @ac foundation:AcceptanceCriterion_1780759287716
// @ac foundation:AcceptanceCriterion_1780759287758
// @ac foundation:AcceptanceCriterion_1780759287799
fn search_global_sql_fallback(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    limit: usize,
    offset: usize,
) -> Result<(Vec<SearchResult>, usize)> {
    use crate::eavto::query;

    let all_iris: Vec<String> = conn
        .prepare(
            "SELECT DISTINCT subject FROM triples t
             WHERE predicate = 'rdfs:label' AND retracted = 0 AND t.is_current = 1",
        )
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?
        .query_map([], |row| row.get(0))
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?
        .filter_map(|r| r.ok())
        .collect();

    let batch = query::batch_load_triples_for_subjects(conn, &all_iris)
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?;

    let filter_entity_type = |iri: &String| -> bool {
        if entity_type_filter.is_none() {
            return true;
        }
        let empty = vec![];
        let triples = batch.get(iri.as_str()).unwrap_or(&empty);
        let type_iri = triples
            .iter()
            .find(|t| t.predicate == "rdf:type")
            .and_then(|t| t.object.as_iri());
        super::scoring::entity_type_matches(type_iri, entity_type_filter)
    };

    if tokens.is_empty() {
        let filtered: Vec<String> = all_iris.into_iter().filter(filter_entity_type).collect();
        let total = filtered.len();
        let page: Vec<String> = filtered.into_iter().skip(offset).take(limit).collect();
        let page_batch = query::batch_load_triples_for_subjects(conn, &page)
            .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
        let results = page
            .iter()
            .map(|iri| {
                let empty = vec![];
                let triples = page_batch.get(iri.as_str()).unwrap_or(&empty);
                enrich_from_triples(conn, iri, triples, vec![])
            })
            .collect();
        return Ok((results, total));
    }

    let mut scored: Vec<(String, i32)> = all_iris
        .iter()
        .filter(|iri| filter_entity_type(iri))
        .filter_map(|iri| {
            let empty = vec![];
            let triples = batch.get(iri.as_str()).unwrap_or(&empty);
            let mut matched = vec![];
            super::scoring::score_entity_against_tokens(iri, triples, tokens, &mut matched)
                .map(|score| (iri.clone(), score))
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1));

    let total = scored.len();
    let page: Vec<String> = scored
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(iri, _)| iri)
        .collect();
    let page_batch = query::batch_load_triples_for_subjects(conn, &page)
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
    let results = page
        .iter()
        .map(|iri| {
            let empty = vec![];
            let triples = page_batch.get(iri.as_str()).unwrap_or(&empty);
            let mut matched = vec![];
            super::scoring::score_entity_against_tokens(iri, triples, tokens, &mut matched);
            enrich_from_triples(conn, iri, triples, matched)
        })
        .collect();

    Ok((results, total))
}

pub(super) fn text_candidate_limit(limit: usize, offset: usize) -> usize {
    const TANTIVY_FETCH_MULTIPLIER: usize = 20;
    (offset + limit + 1) * TANTIVY_FETCH_MULTIPLIER
}

pub(super) fn search_global(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    class_iri: Option<&str>,
    limit: usize,
    offset: usize,
    candidates: Option<super::GlobalTextCandidates>,
) -> Result<(Vec<SearchResult>, usize)> {
    use crate::eavto::query;

    let index_ready = candidates
        .as_ref()
        .map_or_else(crate::search::is_initialized, |prepared| {
            prepared.0.is_some()
        });
    if !index_ready {
        return search_global_sql_fallback(conn, tokens, entity_type_filter, limit, offset);
    }

    if tokens.is_empty() {
        if let Some(concept) = class_iri {
            let all_iris = Class::get_instances(conn, concept)?;
            let total = all_iris.len();
            let page: Vec<String> = all_iris.into_iter().skip(offset).take(limit).collect();
            let batch = query::batch_load_triples_for_subjects(conn, &page)
                .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
            let results: Vec<SearchResult> = page
                .iter()
                .map(|iri| {
                    let empty = vec![];
                    let triples = batch.get(iri.as_str()).unwrap_or(&empty);
                    enrich_from_triples(conn, iri, triples, vec![])
                })
                .collect();
            return Ok((results, total));
        }

        let big_limit = offset + limit + BROWSE_PREFETCH_EXTRA;
        let iris = crate::search::search_all(None, big_limit);
        if iris.is_empty() {
            return Ok((vec![], 0));
        }
        let batch = query::batch_load_triples_for_subjects(conn, &iris)
            .map_err(|e| OwlError::DatabaseError(e.to_string()))?;
        let filtered: Vec<&String> = iris
            .iter()
            .filter(|iri| {
                if entity_type_filter.is_none() {
                    return true;
                }
                let empty = vec![];
                let triples = batch.get(iri.as_str()).unwrap_or(&empty);
                let type_iri = triples
                    .iter()
                    .find(|t| t.predicate == "rdf:type")
                    .and_then(|t| t.object.as_iri());
                entity_type_matches(type_iri, entity_type_filter)
            })
            .collect();
        let total = filtered.len();
        let page: Vec<&String> = filtered.into_iter().skip(offset).take(limit).collect();
        let results: Vec<SearchResult> = page
            .iter()
            .map(|iri| {
                let empty = vec![];
                let triples = batch.get(iri.as_str()).unwrap_or(&empty);
                enrich_from_triples(conn, iri, triples, vec![])
            })
            .collect();
        return Ok((results, total));
    }

    let iris = match candidates {
        Some(prepared) => prepared.0.unwrap_or_default(),
        None => crate::search::search(
            &tokens.join(" "),
            class_iri,
            text_candidate_limit(limit, offset),
        ),
    };

    if iris.is_empty() {
        return Ok((vec![], 0));
    }

    let batch = query::batch_load_triples_for_subjects(conn, &iris)
        .map_err(|e| OwlError::DatabaseError(e.to_string()))?;

    let mut filtered: Vec<(&String, i32)> = iris
        .iter()
        .filter_map(|iri| {
            let empty = vec![];
            let triples = batch.get(iri.as_str()).unwrap_or(&empty);
            if triples.is_empty() {
                return None;
            }
            let score = score_entity_against_tokens(iri, triples, tokens, &mut Vec::new())?;
            let type_iri = triples
                .iter()
                .find(|t| t.predicate == "rdf:type")
                .and_then(|t| t.object.as_iri());
            entity_type_matches(type_iri, entity_type_filter).then_some((iri, score))
        })
        .collect();
    filtered.sort_by(|(left, left_score), (right, right_score)| {
        right_score.cmp(left_score).then_with(|| left.cmp(right))
    });

    let total = filtered.len();
    let page: Vec<&String> = filtered
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(iri, _)| iri)
        .collect();

    let results: Vec<SearchResult> = page
        .iter()
        .map(|iri| {
            let empty = vec![];
            let triples = batch.get(iri.as_str()).unwrap_or(&empty);
            let matched_props = matched_properties_for_tokens(iri, triples, tokens);
            enrich_from_triples(conn, iri, triples, matched_props)
        })
        .collect();

    Ok((results, total))
}

#[cfg(test)]
mod browse_performance_tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Triple};

    #[test]
    fn class_browse_enriches_status_without_dense_backlinks() {
        let mut conn = setup_test_db();
        let iri = |value: &str| Object::Iri(value.into());
        let literal = |value: &str| Object::Literal {
            value: value.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        };
        let mut facts = vec![
            Triple::new("test:Agent", "rdfs:label", literal("Agent")),
            Triple::new("test:Ready", "rdf:type", iri("foundation:Status")),
            Triple::new("test:Ready", "rdfs:label", literal("Ready")),
            Triple::new("test:Ready", "foundation:color", literal("#123456")),
        ];
        for n in 0..4 {
            let agent = format!("test:agent{n}");
            facts.push(Triple::new(&agent, "rdf:type", iri("test:Agent")));
            facts.push(Triple::new(&agent, "rdfs:label", literal(&agent)));
            facts.push(Triple::new(&agent, "foundation:hasStatus", iri("test:Ready")));
        }
        for n in 0..3000 {
            facts.push(Triple::new(&format!("test:ref{n}"), "test:pointsTo", iri("test:agent0")));
        }
        store::assert_triples(&mut conn, &facts, "test").unwrap();
        let agents = (0..4).map(|n| format!("test:agent{n}")).collect::<Vec<_>>();
        let batch = crate::eavto::query::batch_load_triples_for_subjects(&conn, &agents).unwrap();
        conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_cur_spo ON triples(subject,predicate) WHERE is_current=1 AND retracted=0; CREATE INDEX IF NOT EXISTS idx_cur_pos ON triples(predicate,object,object_value) WHERE is_current=1 AND retracted=0;").unwrap();
        let before = std::time::Instant::now();
        let original = agents.iter().map(|id| enrich_from_triples(&conn, id, &batch[id], vec![])).collect::<Vec<_>>();
        let before_ms = before.elapsed().as_millis();
        let after = std::time::Instant::now();
        let optimized = agents.iter().map(|id| enrich_browse_from_triples(&conn, id, &batch[id])).collect::<Vec<_>>();
        let after_ms = after.elapsed().as_millis();
        assert_eq!(serde_json::to_value(original).unwrap(), serde_json::to_value(optimized).unwrap());
        eprintln!("class browse enrichment, 4 agents / 3000 backlinks: before={before_ms}ms after={after_ms}ms");
    }
}
