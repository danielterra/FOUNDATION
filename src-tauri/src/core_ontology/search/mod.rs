mod engine;
mod scoring;

use crate::owl::{icon_iri_to_display, vocabulary, Connection, Object, Result, Thing};
use engine::{enrich_from_triples, search_global, search_structured};

pub(crate) struct GlobalTextCandidates(Option<Vec<String>>);

fn search_tokens(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|token| token.to_lowercase())
        .collect()
}

pub(crate) async fn prepare_global_text_candidates(
    query: &str,
    limit: usize,
    offset: usize,
) -> Option<GlobalTextCandidates> {
    let tokens = search_tokens(query);
    if tokens.is_empty() {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        GlobalTextCandidates(crate::search::search_published(
            &tokens.join(" "),
            engine::text_candidate_limit(limit, offset),
        ))
    })
    .await
    .ok()
}

pub(crate) async fn prepare_class_text_candidates(
    query: &str,
    class_iri: &str,
    limit: usize,
) -> Option<GlobalTextCandidates> {
    let query = query.to_owned();
    let class_iri = class_iri.to_owned();
    if query.trim().is_empty() {
        return None;
    }
    tokio::task::spawn_blocking(move || {
        GlobalTextCandidates(crate::search::search_published_by_class(
            &query,
            Some(&class_iri),
            engine::text_candidate_limit(limit, 0),
        ))
    })
    .await
    .ok()
}

pub(crate) fn search_class_candidates(
    conn: &Connection,
    candidates: GlobalTextCandidates,
    class_iri: &str,
    query: &str,
    limit: usize,
) -> Result<Option<Vec<SearchResult>>> {
    let Some(iris) = candidates.0 else { return Ok(None) };
    let classes: std::collections::HashSet<String> =
        crate::owl::Class::get_descendant_iris(conn, class_iri)?.into_iter().collect();
    let batch = crate::eavto::query::batch_load_triples_for_subjects(conn, &iris)
        .map_err(|e| crate::owl::OwlError::DatabaseError(e.to_string()))?;
    let tokens = search_tokens(query);
    let results = iris.iter().filter_map(|iri| {
        let triples = batch.get(iri)?;
        let belongs = triples.iter().any(|t| t.predicate == "rdf:type"
            && t.object.as_iri().is_some_and(|class| classes.contains(class)));
        belongs.then(|| enrich_from_triples(
            conn, iri, triples, scoring::matched_properties_for_tokens(iri, triples, &tokens),
        ))
    }).take(limit).collect();
    Ok(Some(results))
}

/// Rich search result for instances, including matched properties, concept type and status.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    #[serde(rename = "type")]
    pub entity_type: String,
    pub matched_properties: Vec<serde_json::Value>,
    pub class_type: Option<serde_json::Value>,
    pub status: Option<serde_json::Value>,
}

/// Search result for classes and individuals
#[derive(Debug, Clone)]
pub struct ClassSearchResult {
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub is_class: bool,
}

/// Search classes and individuals by IRI, label, comment, and literal properties.
/// Results are ranked by relevance and enriched with concept type, icon, and status.
/// If `query` is a single `prefix:localname` token, load that entity directly from the DB.
/// Returns `None` if the pattern doesn't match or the entity doesn't exist.
pub fn try_iri_direct_lookup(conn: &Connection, query: &str) -> Option<SearchResult> {
    let trimmed = query.trim();
    if trimmed.contains(' ') {
        return None;
    }
    let colon = trimmed.find(':')?;
    if colon == 0 || colon == trimmed.len() - 1 {
        return None;
    }
    let iris = vec![trimmed.to_string()];
    let batch = crate::eavto::query::batch_load_triples_for_subjects(conn, &iris).ok()?;
    let triples = batch.get(trimmed)?;
    if triples.is_empty() {
        return None;
    }
    Some(enrich_from_triples(conn, trimmed, triples, vec![]))
}

// @story foundation:UserStory_1774128781761
// @ac foundation:AcceptanceCriterion_1780758903692
pub fn search_instances(conn: &Connection, query: &str, limit: usize) -> Result<Vec<SearchResult>> {
    search_instances_with_candidates(conn, query, limit, None)
}

pub(crate) fn search_instances_with_candidates(
    conn: &Connection,
    query: &str,
    limit: usize,
    candidates: Option<GlobalTextCandidates>,
) -> Result<Vec<SearchResult>> {
    let iri_hit = try_iri_direct_lookup(conn, query);

    let tokens = search_tokens(query);

    let (mut results, _total) =
        search_with_candidates(conn, &tokens, None, None, None, false, limit, 0, candidates)?;

    if let Some(hit) = iri_hit {
        results.retain(|r| r.id != hit.id);
        results.insert(0, hit);
        results.truncate(limit);
    }

    Ok(results)
}

/// Search for classes by label (case-insensitive, ranked by relevance)
pub fn search_classes(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<ClassSearchResult>> {
    use crate::eavto::query;
    use vocabulary::{owl, rdf};

    let all_classes_result = query::get_by_predicate_object(conn, rdf::TYPE, owl::CLASS)?;

    let mut results = Vec::new();
    let query_lower = query.to_lowercase();

    for triple in all_classes_result.triples {
        let class_iri = &triple.subject;

        let thing = Thing::get(conn, class_iri);
        let label_lower = thing.label.to_lowercase();

        if label_lower.contains(&query_lower) {
            let score = if label_lower == query_lower {
                0
            } else if label_lower.starts_with(&query_lower) {
                1
            } else {
                2
            };

            results.push((
                score,
                ClassSearchResult {
                    id: class_iri.clone(),
                    label: thing.label,
                    icon: thing.icon,
                    is_class: true,
                },
            ));
        }
    }

    results.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.label.len().cmp(&b.1.label.len()))
            .then_with(|| a.1.label.cmp(&b.1.label))
    });

    Ok(results.into_iter().take(limit).map(|(_, r)| r).collect())
}

/// Search for individuals by label (case-insensitive, ranked by relevance)
pub fn search_individuals(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<ClassSearchResult>> {
    use crate::eavto::query;
    use vocabulary::{owl, rdf, rdfs};

    let all_types_result = query::get_by_predicate(conn, rdf::TYPE)?;

    let mut seen = std::collections::HashSet::new();
    let mut results = Vec::new();
    let query_lower = query.to_lowercase();

    for triple in all_types_result.triples {
        if let Object::Iri(type_iri) = &triple.object {
            if type_iri == owl::CLASS {
                continue;
            }
        }

        let individual_iri = &triple.subject;

        if !seen.insert(individual_iri.clone()) {
            continue;
        }

        let label_result = query::get_by_entity_predicate(conn, individual_iri, rdfs::LABEL)?;
        if let Some(label_triple) = label_result.triples.first() {
            if let Object::Literal { value: label, .. } = &label_triple.object {
                let label_lower = label.to_lowercase();

                if label_lower.contains(&query_lower) {
                    let icon = {
                        let has_icon_result = query::get_by_entity_predicate(
                            conn,
                            individual_iri,
                            "foundation:hasIcon",
                        )?;
                        has_icon_result
                            .triples
                            .first()
                            .and_then(|t| match &t.object {
                                Object::Iri(iri) => icon_iri_to_display(conn, iri),
                                Object::Literal { value, .. } => {
                                    Some(crate::owl::icon_literal_to_display(value))
                                }
                                _ => None,
                            })
                    };

                    let score = if label_lower == query_lower {
                        0
                    } else if label_lower.starts_with(&query_lower) {
                        1
                    } else {
                        2
                    };

                    results.push((
                        score,
                        ClassSearchResult {
                            id: individual_iri.clone(),
                            label: label.clone(),
                            icon,
                            is_class: false,
                        },
                    ));
                }
            }
        }
    }

    results.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.label.len().cmp(&b.1.label.len()))
            .then_with(|| a.1.label.cmp(&b.1.label))
    });

    Ok(results.into_iter().take(limit).map(|(_, r)| r).collect())
}

/// Unified search across classes and individuals.
///
/// Path A (class_iri or filters provided): loads candidates for that class, optionally
/// applies multi-token AND scoring in Rust, then paginates and enriches.
///
/// Path B (global): uses Tantivy BM25 full-text search to find and rank candidates,
/// then enriches the result page with triple data.
pub fn search(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    class_iri: Option<&str>,
    filters: Option<&[(String, String, String)]>,
    include_retracted: bool,
    limit: usize,
    offset: usize,
) -> Result<(Vec<SearchResult>, usize)> {
    search_with_candidates(
        conn,
        tokens,
        entity_type_filter,
        class_iri,
        filters,
        include_retracted,
        limit,
        offset,
        None,
    )
}

pub(crate) fn search_with_candidates(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    class_iri: Option<&str>,
    filters: Option<&[(String, String, String)]>,
    include_retracted: bool,
    limit: usize,
    offset: usize,
    candidates: Option<GlobalTextCandidates>,
) -> Result<(Vec<SearchResult>, usize)> {
    if filters.is_some_and(|filters| {
        filters
            .iter()
            .any(|(predicate, _, _)| super::whatsapp::is_internal_payload_property(predicate))
    }) {
        return Err(crate::owl::OwlError::InvalidOperation(
            "Internal property is unavailable as a search filter".into(),
        ));
    }

    let t0 = std::time::Instant::now();
    let path = if filters.is_some() || include_retracted || class_iri.is_some() {
        "structured"
    } else {
        "global"
    };
    let result = if filters.is_some() || include_retracted || class_iri.is_some() {
        search_structured(
            conn,
            tokens,
            entity_type_filter,
            class_iri,
            filters,
            include_retracted,
            limit,
            offset,
        )
    } else {
        search_global(
            conn,
            tokens,
            entity_type_filter,
            class_iri,
            limit,
            offset,
            candidates,
        )
    };
    let elapsed = t0.elapsed().as_millis();
    crate::commands::log_backend(
        "debug",
        &format!(
            "[CORE] search({} tokens, path={}, class={}) → {}ms",
            tokens.len(),
            path,
            class_iri.unwrap_or("-"),
            elapsed
        ),
    );
    result
}

#[cfg(test)]
mod class_browse_tests {
    use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};

    #[test]
    fn empty_filters_browse_only_current_class_instances() {
        let mut conn = setup_test_db();
        let iri = |value: &str| Object::Iri(value.into());
        let literal = |value: &str| Object::Literal {
            value: value.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        };
        store::assert_triples(
            &mut conn,
            &[
                Triple::new("test:Target", "rdf:type", iri("owl:Class")),
                Triple::new("test:Empty", "rdf:type", iri("owl:Class")),
                Triple::new("test:A", "rdf:type", iri("test:Target")),
                Triple::new("test:A", "rdfs:label", literal("A")),
                Triple::new("test:B", "rdf:type", iri("test:Target")),
                Triple::new("test:B", "rdfs:label", literal("B")),
                Triple::new("test:Other", "rdf:type", iri("test:OtherClass")),
                Triple::new("test:Other", "rdfs:label", literal("Other")),
            ],
            "class-browse-test",
        )
        .unwrap();
        let response = crate::ai::functions::individual::search(
            &conn,
            &serde_json::json!({
            "class_iri": "test:Target", "query": "", "filters": [],
            "type": "individual", "limit": 1, "offset": 1
            }),
        );
        assert!(response.success, "{:?}", response.error);
        let payload = response.result.unwrap();
        assert_eq!(payload["total"], 2);
        assert_eq!(payload["entities"][0]["id"], "test:B");
        let empty = Vec::new();
        let (results, total) = super::search(
            &conn,
            &[],
            Some("individual"),
            Some("test:Target"),
            Some(&empty),
            false,
            1,
            1,
        )
        .unwrap();
        assert_eq!(total, 2);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "test:B");
        let (_, total) = super::search(
            &conn,
            &[],
            Some("individual"),
            Some("test:Empty"),
            Some(&empty),
            false,
            10,
            0,
        )
        .unwrap();
        assert_eq!(total, 0);
        let filters = [("rdfs:label".into(), "A".into(), "=".into())];
        let (results, total) = super::search(
            &conn,
            &[],
            Some("individual"),
            Some("test:Target"),
            Some(&filters),
            false,
            10,
            0,
        )
        .unwrap();
        assert_eq!(total, 1);
        assert_eq!(results[0].id, "test:A");
    }
}

#[cfg(test)]
mod secret_index_tests {
    #[test]
    fn search_matches_secret_literals_without_echoing_them() {
        const CHILD: &str = "FOUNDATION_SECRET_INDEX_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::search_matches_secret_literals_without_echoing_them"
                    )
                    .split_once("::")
                    .unwrap()
                    .1,
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use crate::core_ontology::whatsapp::PROTOCOL_PAYLOAD_PROPERTY;
        use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
        let mut conn = setup_test_db();
        let literal = |value: &str| Object::Literal {
            value: value.into(),
            datatype: None,
            language: None,
        };
        store::assert_triples(
            &mut conn,
            &[
                Triple::new("test:private", "foundation:isSecret", Object::Boolean(true)),
                Triple::new("test:item", "rdfs:label", literal("ordinary label")),
                Triple::new("test:item", "test:private", literal("sensitiveuniqueword")),
                Triple::new(
                    "test:item",
                    "foundation:credentialValue",
                    literal("credentialuniqueword"),
                ),
                Triple::new(
                    "test:item",
                    "foundation:fileProtectionCursor",
                    literal("privatecursoruniqueword"),
                ),
                Triple::new(
                    "test:item",
                    PROTOCOL_PAYLOAD_PROPERTY,
                    literal("protocoluniqueword"),
                ),
            ],
            "test",
        )
        .unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let assert_search_results = || {
            let internal_tokens = ["protocoluniqueword".into()];
            let internal_filter = [(
                PROTOCOL_PAYLOAD_PROPERTY.into(),
                "protocoluniqueword".into(),
                "=".into(),
            )];
            let (global, total) =
                super::search(&conn, &internal_tokens, None, None, None, false, 10, 0).unwrap();
            assert!(global.is_empty());
            assert_eq!(total, 0);
            assert!(
                super::search(&conn, &[], None, None, Some(&internal_filter), false, 10, 0)
                    .is_err()
            );
            for (predicate, term) in [
                ("test:private", "sensitiveuniqueword"),
                ("foundation:credentialValue", "credentialuniqueword"),
                ("foundation:fileProtectionCursor", "privatecursoruniqueword"),
            ] {
                let tokens = [term.to_string()];
                let filters = [(predicate.to_string(), term.to_string(), "=".to_string())];
                let (global, _) =
                    super::search(&conn, &tokens, None, None, None, false, 10, 0).unwrap();
                let (structured, _) =
                    super::search(&conn, &tokens, None, None, Some(&filters), false, 10, 0)
                        .unwrap();
                let local = super::search_instances(&conn, term, 10).unwrap();
                let tool = crate::ai::functions::individual::search;
                let args = serde_json::json!({"query": term, "limit": 10});
                let prepared = runtime.block_on(
                    crate::ai::functions::individual::prepare_search_candidates(&args),
                );
                assert!(prepared.is_some());
                let scheduled = crate::ai::functions::individual::search_with_candidates(
                    &conn, &args, prepared,
                );
                assert_eq!(
                    serde_json::to_value(scheduled).unwrap(),
                    serde_json::to_value(tool(&conn, &args)).unwrap()
                );
                for results in [global, structured, local] {
                    assert_eq!(results.len(), 1);
                    assert_eq!(results[0].id, "test:item");
                    assert_eq!(results[0].label, "ordinary label");
                    assert!(results[0]
                        .matched_properties
                        .contains(&serde_json::json!({"detail_iri": predicate})));
                    assert!(!serde_json::to_string(&results).unwrap().contains(term));
                }
            }
        };

        assert!(!foundation_core::search::is_initialized());
        assert_search_results();

        let directory = tempfile::tempdir().unwrap();
        foundation_core::search::init(directory.path(), &conn);
        assert!(foundation_core::search::is_initialized());
        assert_eq!(
            foundation_core::search::search("credentialuniqueword", None, 10),
            vec!["test:item"]
        );
        assert_search_results();
    }
}

#[cfg(test)]
mod class_candidate_tests {
    #[test]
    fn indexed_candidates_recheck_current_class_and_limit() {
        use crate::eavto::{Object, Triple};
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        crate::eavto::store::assert_triples(&mut conn, &[
            Triple::new("test:child", "rdfs:subClassOf", Object::Iri("test:parent".into())),
            Triple::new("test:match", "rdf:type", Object::Iri("test:child".into())),
            Triple::new("test:stale", "rdf:type", Object::Iri("test:other".into())),
        ], "test").unwrap();
        let candidates = super::GlobalTextCandidates(Some(vec!["test:stale".into(), "test:match".into()]));
        let results = super::search_class_candidates(&conn, candidates, "test:parent", "example", 1).unwrap().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "test:match");
        assert!(super::search_class_candidates(&conn, super::GlobalTextCandidates(None), "test:parent", "example", 1).unwrap().is_none());
    }
}
