use super::scoring::{
    entity_type_matches, score_entity_against_tokens,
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

type Excluded<'a> = Option<&'a std::collections::HashSet<String>>;
type Facts = std::collections::HashMap<String, Vec<crate::eavto::Triple>>;

// Only retain compact rank keys across batches. The page is materialized
// after current membership, access restrictions and coverage are verified.
// @ac foundation:AcceptanceCriterion_1797103014626
// @ac foundation:AcceptanceCriterion_1797103014656
// @ac foundation:AcceptanceCriterion_1797103014678
pub(super) fn rank_page(
    conn: &Connection,
    mut ids: Vec<String>,
    tokens: &[String],
    kind: Option<&str>,
    limit: usize,
    offset: usize,
    excluded: Excluded<'_>,
    load: impl Fn(&[String]) -> Result<Facts>,
) -> Result<(Vec<SearchResult>, usize)> {
    ids.sort_unstable();
    ids.dedup();
    let visible = |chunk: &[String]| {
        let mut batch = load(chunk)?;
        if let Some(properties) = excluded {
            for facts in batch.values_mut() {
                facts.retain(|t| !properties.contains(&t.predicate));
            }
        }
        Ok::<_, OwlError>(batch)
    };
    let mut ranked = Vec::new();
    for chunk in ids.chunks(64) {
        let facts = visible(chunk)?;
        for id in chunk {
            let Some(rows) = facts.get(id).filter(|x| !x.is_empty()) else { continue };
            let class = rows.iter().any(|t| t.predicate == "rdf:type" && t.object.as_iri() == Some("owl:Class"));
            if !entity_type_matches(class.then_some("owl:Class"), kind) { continue; }
            if let Some(score) = score_entity_against_tokens(id, rows, tokens, &mut vec![]) {
                ranked.push((std::cmp::Reverse(score), id));
            }
        }
    }
    ranked.sort_unstable();
    let total = ranked.len();
    let page: Vec<_> = ranked.into_iter().skip(offset).take(limit).map(|(_, id)| id.clone()).collect();
    let mut results = vec![];
    for chunk in page.chunks(64) {
        let facts = visible(chunk)?;
        for id in chunk {
            let Some(rows) = facts.get(id) else { continue };
            let mut matched = vec![];
            score_entity_against_tokens(id, rows, tokens, &mut matched);
            results.push(enrich_from_triples(conn, id, rows, matched));
        }
    }
    Ok((results, total))
}

// @ac foundation:AcceptanceCriterion_1797288527255
pub(super) fn search_structured(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    class_iri: Option<&str>,
    filters: Option<&[(String, String, String)]>,
    include_retracted: bool,
    limit: usize,
    offset: usize,
    excluded: Excluded<'_>,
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

    rank_page(conn, candidate_iris, tokens, entity_type_filter, limit, offset, excluded, load_batch)
}

fn search_global_sql_fallback(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    limit: usize,
    offset: usize,
    excluded: Excluded<'_>,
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

    if !tokens.is_empty() {
        return rank_page(conn, all_iris, tokens, entity_type_filter, limit, offset, excluded, |ids| {
            query::batch_load_triples_for_subjects(conn, ids)
                .map_err(|e| OwlError::DatabaseError(e.to_string()))
        });
    }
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
    Ok((results, total))
}

pub(super) fn search_global(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    class_iri: Option<&str>,
    limit: usize,
    offset: usize,
    candidates: Option<super::GlobalTextCandidates>,
    excluded: Excluded<'_>,
) -> Result<(Vec<SearchResult>, usize)> {
    use crate::eavto::query;

    let index_ready = candidates
        .as_ref()
        .map_or_else(crate::search::is_initialized, |prepared| {
            prepared.0.is_some()
        });
    if !index_ready {
        return search_global_sql_fallback(conn, tokens, entity_type_filter, limit, offset, excluded);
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

    let prepared = candidates.unwrap_or_else(|| super::GlobalTextCandidates::load(
        &tokens.join(" "), class_iri, entity_type_filter == Some("individual")
    ));
    let Some(ids) = prepared.0 else {
        return search_global_sql_fallback(conn, tokens, entity_type_filter, limit, offset, excluded);
    };
    rank_page(conn, ids, tokens, entity_type_filter, limit, offset, excluded, |ids| {
        query::batch_load_triples_for_subjects(conn, ids)
            .map_err(|e| OwlError::DatabaseError(e.to_string()))
    })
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
