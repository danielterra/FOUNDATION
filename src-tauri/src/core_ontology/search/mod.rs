mod engine;
mod scoring;

use crate::owl::{icon_iri_to_display, vocabulary, Connection, Object, Result};
use engine::{enrich_from_triples, search_global, search_structured};

// Keep the same horizon on every page of one published index. Never
// infer completeness from a multiple of the requested page size.
const COVERAGE_BUDGET: usize = 2048;
pub(crate) struct GlobalTextCandidates(Option<Vec<String>>, pub(crate) bool);

impl GlobalTextCandidates {
    pub(crate) fn load(query: &str, class: Option<&str>, individual: bool) -> Self {
        match crate::search::coverage_candidates(query, class, individual.then_some(false), COVERAGE_BUDGET) {
            Some((ids, partial)) => Self(Some(ids), partial),
            None => Self(None, false),
        }
    }
}

fn distinct(words: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    words.into_iter().filter(|s| !s.is_empty() && seen.insert(s.to_lowercase())).collect()
}

fn search_tokens(query: &str) -> Vec<String> {
    distinct(query.split_whitespace().map(str::to_lowercase))
}

pub(crate) async fn prepare_global_text_candidates(
    query: &str, _limit: usize, _offset: usize,
) -> Option<GlobalTextCandidates> {
    prepare_typed_candidates(query, None, false).await
}

pub(crate) async fn prepare_class_text_candidates(
    query: &str, class_iri: &str, _limit: usize,
) -> Option<GlobalTextCandidates> {
    prepare_typed_candidates(query, Some(class_iri), false).await
}

pub(crate) async fn prepare_typed_candidates(
    query: &str, class: Option<&str>, individual: bool,
) -> Option<GlobalTextCandidates> {
    if query.trim().is_empty() { return None; }
    let text = query.to_owned();
    let class = class.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        GlobalTextCandidates::load(&text, class.as_deref(), individual)
    }).await.ok()
}

// @story foundation:UserStory_1776171063823
// @ac foundation:AcceptanceCriterion_1780780684927
pub(crate) fn search_class_candidates(
    conn: &Connection,
    candidates: GlobalTextCandidates,
    class_iri: &str,
    query: &str,
    limit: usize,
) -> Result<Option<Vec<SearchResult>>> {
    const BATCH_SIZE: usize = 64;
    if limit == 0 {
        return Ok(Some(Vec::new()));
    }
    let classes: std::collections::HashSet<String> =
        crate::owl::Class::get_descendant_iris(conn, class_iri)?.into_iter().collect();
    let tokens = search_tokens(query);
    let load = |iris: &[String]| {
        crate::eavto::query::batch_load_triples_for_subjects(conn, iris)
            .map_err(|error| crate::owl::OwlError::DatabaseError(error.to_string()))
    };
    let belongs = |triples: &[crate::eavto::Triple]| {
        triples.iter().any(|triple| triple.predicate == "rdf:type"
            && triple.object.as_iri().is_some_and(|class| classes.contains(class)))
    };

    if let Some(iris) = candidates.0 {
        let (results, _) = engine::rank_page(conn, iris, &tokens, None, limit, 0, None, |chunk| {
            let mut batch = load(chunk)?;
            batch.retain(|_, triples| belongs(triples));
            Ok(batch)
        })?;
        if !results.is_empty() { return Ok(Some(results)); }
    }

    // A published index can be empty or stale. Check current class members in
    // bounded batches so a miss never loads the whole class's property payload.
    let iris = crate::owl::Class::get_instances(conn, class_iri)?;
    let mut ranked = Vec::new();
    for chunk in iris.chunks(BATCH_SIZE) {
        let batch = load(chunk)?;
        for iri in chunk {
            let Some(triples) = batch.get(iri) else { continue };
            if !belongs(triples) {
                continue;
            }
            if let Some(score) = scoring::score_entity_against_tokens(iri, triples, &tokens, &mut Vec::new()) {
                ranked.push((iri.clone(), score));
            }
        }
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(limit);
    }
    let matched: Vec<String> = ranked.iter().map(|(iri, _)| iri.clone()).collect();
    let batch = load(&matched)?;
    let results = matched.iter().filter_map(|iri| {
        let triples = batch.get(iri)?;
        Some(enrich_from_triples(conn, iri, triples,
            scoring::matched_properties_for_tokens(iri, triples, &tokens)))
    }).collect();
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

// Split local names and query terms consistently, including acronym boundaries.
fn class_search_words(value: &str) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut words = Vec::new();
    let mut word = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        let previous = i.checked_sub(1).and_then(|j| chars.get(j)).copied();
        let next = chars.get(i + 1).copied();
        let boundary = ch.is_uppercase() && (previous.is_some_and(|c| c.is_lowercase() || c.is_numeric())
            || (previous.is_some_and(char::is_uppercase) && next.is_some_and(char::is_lowercase)));
        if !ch.is_alphanumeric() || boundary {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        }
        if ch.is_alphanumeric() {
            word.extend(ch.to_lowercase());
        }
    }
    if !word.is_empty() { words.push(word); }
    words
}

/// Search the current ontology class definitions directly. The text index may
/// be incomplete during indexing, so it cannot determine class membership.
pub(crate) fn search_class_definitions(
    conn: &Connection,
    query: &str,
    class_scope: Option<&str>,
    filters: Option<&[(String, String, String)]>,
    include_retracted: bool,
    limit: usize,
    offset: usize,
) -> Result<(Vec<SearchResult>, usize)> {
    use crate::eavto::query;
    use crate::owl::{Class, Individual, OwlError};

    let mut iris: Vec<String> = if include_retracted {
        Individual::find_by_class_with_date_range(conn, "owl:Class", None, None, true)?
    } else {
        query::get_by_predicate_object(conn, "rdf:type", "owl:Class")?
            .triples.into_iter().map(|triple| triple.subject).collect()
    };
    iris.sort_unstable();
    iris.dedup();

    // An explicit class scope still applies when the caller also requests classes.
    if let Some(scope) = class_scope.filter(|scope| *scope != "owl:Class") {
        let members = if include_retracted {
            Individual::find_by_class_with_date_range(conn, scope, None, None, true)?
        } else {
            Class::get_instances(conn, scope)?
        };
        let members: std::collections::HashSet<_> = members.into_iter().collect();
        iris.retain(|iri| members.contains(iri));
    }
    if let Some(filters) = filters.filter(|filters| !filters.is_empty()) {
        let constraints: Vec<_> = filters.iter().map(|(detail, value, operator)|
            query::PropertyFilter::Compare(detail.as_str(), value.as_str(), operator.as_str())
        ).collect();
        let (matches, _) = query::find_by_properties_with_options(
            conn, &constraints, include_retracted, usize::MAX, 0
        ).map_err(|error| OwlError::DatabaseError(error.to_string()))?;
        let matches: std::collections::HashSet<_> = matches.into_iter().collect();
        iris.retain(|iri| matches.contains(iri));
    }

    let tokens = distinct(class_search_words(query));
    let exact_iri = query.trim().contains(':') && query.split_whitespace().count() == 1;
    let phrase = tokens.join(" ");
    let compact = tokens.join("");
    let mut ranked = Vec::new();
    for chunk in iris.chunks(64) {
        let mut triples = query::batch_load_triples_for_subjects(conn, chunk)
            .map_err(|error| OwlError::DatabaseError(error.to_string()))?;
        if include_retracted {
            let missing: Vec<_> = chunk.iter().filter(|iri| !triples.contains_key(*iri)).cloned().collect();
            if !missing.is_empty() {
                triples.extend(query::batch_load_retracted_triples_for_subjects(conn, &missing)
                    .map_err(|error| OwlError::DatabaseError(error.to_string()))?);
            }
        }
        for iri in chunk {
            let Some(facts) = triples.get(iri) else { continue };
            let label = facts.iter().find(|t| t.predicate == "rdfs:label")
                .and_then(|t| t.object.as_literal()).unwrap_or_else(|| iri.clone());
            let label_words = class_search_words(&label);
            let iri_words = class_search_words(iri);
            let compact_label = label_words.join("");
            let compact_iri = iri_words.join("");
            let direct = exact_iri && iri.eq_ignore_ascii_case(query.trim());
            if exact_iri && !direct { continue; }
            let coverage = tokens.iter().filter(|token| {
                let part = token.as_str();
                label_words.iter().chain(iri_words.iter()).any(|word| word.contains(part))
                    || compact_label.contains(part) || compact_iri.contains(part)
            }).count();
            if !tokens.is_empty() && coverage == 0 { continue; }
            let rank = if direct || iri.to_lowercase().rsplit(':').next() == Some(compact.as_str()) { 0 }
                else if tokens == label_words || tokens == iri_words || compact == compact_label { 1 }
                else if label_words.join(" ").starts_with(&phrase) { 2 } else { 3 };
            ranked.push((std::cmp::Reverse(coverage), rank, label.len(), label.to_lowercase(), iri.clone()));
        }
    }
    ranked.sort();
    let total = ranked.len();
    let page: Vec<String> = ranked.into_iter().skip(offset).take(limit).map(|r| r.4).collect();
    let mut results = Vec::new();
    for chunk in page.chunks(64) {
        let mut facts = query::batch_load_triples_for_subjects(conn, chunk)
            .map_err(|error| OwlError::DatabaseError(error.to_string()))?;
        if include_retracted {
            let missing: Vec<_> = chunk.iter().filter(|iri| !facts.contains_key(*iri)).cloned().collect();
            if !missing.is_empty() {
                facts.extend(query::batch_load_retracted_triples_for_subjects(conn, &missing)
                    .map_err(|error| OwlError::DatabaseError(error.to_string()))?);
            }
        }
        for iri in chunk {
            if let Some(triples) = facts.get(iri) {
                let label = triples.iter().find(|t| t.predicate == "rdfs:label")
                    .and_then(|t| t.object.as_literal()).unwrap_or_else(|| iri.clone());
                let icon = triples.iter().find(|t| t.predicate == "foundation:hasIcon")
                    .and_then(|t| match &t.object {
                        Object::Iri(icon) => icon_iri_to_display(conn, icon),
                        Object::Literal { value, .. } => Some(crate::owl::icon_literal_to_display(value)),
                        _ => None,
                    });
                results.push(SearchResult { id: iri.clone(), label, icon, entity_type: "class".into(),
                    matched_properties: Vec::new(), class_type: None, status: None });
            }
        }
    }
    Ok((results, total))
}

// @story foundation:UserStory_1776171063823
// @ac foundation:AcceptanceCriterion_1780780684927
pub fn search_classes(conn: &Connection, query: &str, limit: usize) -> Result<Vec<ClassSearchResult>> {
    let (results, _) = search_class_definitions(conn, query, None, None, false, limit, 0)?;
    Ok(results.into_iter().map(|result| ClassSearchResult {
        id: result.id, label: result.label, icon: result.icon, is_class: true,
    }).collect())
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
    search_visible(conn, tokens, entity_type_filter, class_iri, filters, include_retracted,
        limit, offset, candidates, None)
}

pub(crate) fn search_visible(
    conn: &Connection,
    tokens: &[String],
    entity_type_filter: Option<&str>,
    class_iri: Option<&str>,
    filters: Option<&[(String, String, String)]>,
    include_retracted: bool,
    limit: usize,
    offset: usize,
    candidates: Option<GlobalTextCandidates>,
    excluded: Option<&std::collections::HashSet<String>>,
) -> Result<(Vec<SearchResult>, usize)> {
    let terms = distinct(tokens.iter().cloned());
    let tokens = terms.as_slice();
    if filters.is_some_and(|filters| {
        filters
            .iter()
            .any(|(predicate, _, _)| super::whatsapp::is_internal_payload_property(predicate))
    }) {
        return Err(crate::owl::OwlError::InvalidOperation(
            "Internal property is unavailable as a search filter".into(),
        ));
    }

    if entity_type_filter == Some("class")
        || (class_iri == Some("owl:Class") && entity_type_filter != Some("individual"))
    {
        let query = tokens.join(" ");
        return search_class_definitions(conn, &query, class_iri, filters, include_retracted, limit, offset);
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
            excluded,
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
            excluded,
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
    use crate::eavto::{Object, Triple};

    #[test]
    fn class_candidates_recover_missing_and_stale_index_matches() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let literal = |value: &str| Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        };
        crate::eavto::store::assert_triples(&mut conn, &[
            Triple::new("test:child", "rdfs:subClassOf", Object::Iri("test:parent".into())),
            Triple::new("test:match", "rdf:type", Object::Iri("test:child".into())),
            Triple::new("test:match", "rdfs:label", literal("Agente de Software")),
            Triple::new("test:wrong", "rdf:type", Object::Iri("test:other".into())),
            Triple::new("test:wrong", "rdfs:label", literal("Agente de Software")),
            Triple::new("test:stale", "rdf:type", Object::Iri("test:parent".into())),
            Triple::new("test:stale", "rdfs:label", literal("Unrelated")),
        ], "test").unwrap();

        for query in ["Agente de Software", "agente de software"] {
            for candidates in [vec![], vec!["test:stale".into(), "test:wrong".into()]] {
                let results = super::search_class_candidates(
                    &conn, super::GlobalTextCandidates(Some(candidates), false), "test:parent", query, 10
                ).unwrap().unwrap();
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].id, "test:match");
            }
        }
        let results = super::search_class_candidates(
            &conn, super::GlobalTextCandidates(Some(vec!["test:wrong".into()]), false),
            "test:parent", "no match", 10
        ).unwrap().unwrap();
        // "match" is the exact local name of the valid member test:match.
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "test:match");
        let absent = super::search_class_candidates(
            &conn, super::GlobalTextCandidates(Some(vec!["test:wrong".into()]), false),
            "test:parent", "missing nonexistent", 10
        ).unwrap().unwrap();
        assert!(absent.is_empty());
        let results = super::search_class_candidates(
            &conn, super::GlobalTextCandidates(Some(vec!["test:match".into()]), false),
            "test:parent", "agente de software", 1
        ).unwrap().unwrap();
        assert_eq!(results[0].id, "test:match");
    }
}

#[cfg(test)]
mod class_definition_tests {
    use super::search_class_definitions;
    use crate::eavto::{Object, Triple};

    // @ac foundation:AcceptanceCriterion_1797103014579
    // @ac foundation:AcceptanceCriterion_1798550557787
    #[test]
    fn coverage_before_quality_pages_and_unique_properties() {
        let mut db = crate::eavto::test_helpers::setup_test_db();
        let lit = |x: &str| Object::Literal { value: x.into(), datatype: None, language: None };
        let mut facts = vec![];
        for (id, label, extra) in [
            ("test:alpha", "alpha", "x"), ("test:a", "unused", "alpha beta gamma"),
            ("test:b", "unused", "alpha beta"), ("test:d", "alpha", "x"),
            ("test:c", "alpha", "x"), ("test:none", "unrelated", "z")
        ] {
            facts.push(Triple::new(id, "rdf:type", Object::Iri("test:Thing".into())));
            facts.push(Triple::new(id, "rdfs:label", lit(label)));
            facts.push(Triple::new(id, "test:summary", lit(extra)));
        }
        crate::eavto::store::assert_triples(&mut db, &facts, "test").unwrap();
        let ids = ["test:d", "test:c", "test:b", "test:a", "test:none", "test:alpha", "test:d"];
        for query in ["alpha beta gamma", "alpha beta gamma ALPHA alpha"] {
            let mut found = vec![];
            for offset in [0, 2, 4] {
                let candidates = super::GlobalTextCandidates(Some(ids.iter().map(|x| x.to_string()).collect()), false);
                let (page, total) = super::search_with_candidates(&db, &super::search_tokens(query),
                    Some("individual"), None, None, false, 2, offset, Some(candidates)).unwrap();
                assert_eq!(total, 5);
                if offset == 0 {
                    assert_eq!(page[0].matched_properties, [serde_json::json!({"detail_iri":"test:summary"})]);
                }
                found.extend(page.into_iter().map(|v| v.id));
            }
            assert_eq!(found, ["test:a", "test:b", "test:alpha", "test:c", "test:d"]);
        }
        let (fallback, total) = super::search_with_candidates(&db, &super::search_tokens("alpha beta gamma"),
            Some("individual"), None, None, false, 2, 0, Some(super::GlobalTextCandidates(None, false))).unwrap();
        assert_eq!(total, 5);
        assert_eq!(fallback[0].id, "test:a");
        assert_eq!(super::try_iri_direct_lookup(&db, "test:d").unwrap().id, "test:d");
    }

    #[test]
    fn partial_agent_page_keeps_public_hits_and_excludes_private_coverage() {
        use crate::ai::functions::individual::search_with_candidates as run;
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let lit = |s: &str| Object::Literal { value: s.into(), datatype: None, language: None };
        crate::eavto::store::assert_triples(&mut conn, &[
            Triple::new("test:a", "rdf:type", Object::Iri("test:Thing".into())),
            Triple::new("test:a", "rdfs:label", lit("alpha")),
            Triple::new("test:a", "foundation:credentialValue", lit("gamma")),
            Triple::new("test:b", "rdf:type", Object::Iri("test:Thing".into())),
            Triple::new("test:b", "rdfs:label", lit("alpha beta")),
        ], "test").unwrap();
        let query = |text, partial| run(&conn, &serde_json::json!({"query":text}), Some(
            super::GlobalTextCandidates(Some(vec!["test:a".to_owned(), "test:b".to_owned()]), partial)
        )).result.unwrap();
        let page = query("alpha beta gamma", true);
        assert_eq!(page["entities"][0]["id"], "test:b");
        assert_eq!(page["entities"][1]["id"], "test:a");
        assert!(page["total"].is_null() && page["partial"] == true);
        assert!(!page.to_string().contains("credentialValue"));
        let hidden = query("gamma", false);
        assert_eq!(hidden["total"], 0);
        assert_eq!(hidden["partial"], false);
    }

    #[test]
    fn fresh_classes_match_any_term_in_distinct_coverage_order() {
        let mut db = crate::eavto::test_helpers::setup_test_db();
        let mut facts = vec![];
        for (id, label) in [("test:Single", "Email"), ("test:Pair", "Email Conversation"),
            ("test:Triple", "Conversation Email Message"), ("test:Other", "Unrelated")] {
            facts.push(Triple::new(id, "rdf:type", Object::Iri("owl:Class".into())));
            facts.push(Triple::new(id, "rdfs:label", Object::Literal { value: label.into(), datatype: None, language: None }));
        }
        crate::eavto::store::assert_triples(&mut db, &facts, "test").unwrap();
        let (hits, total) = search_class_definitions(&db, "Email Conversation Message email", None, None, false, 10, 0).unwrap();
        assert_eq!(total, 3);
        assert_eq!(hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["test:Triple","test:Pair","test:Single"]);
    }

    #[test]
    fn class_definitions_match_names_labels_and_pages() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let label = |value: &str| Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        };
        crate::eavto::store::assert_triples(&mut conn, &[
            Triple::new("test:MonthlyBudget", "rdf:type", Object::Iri("owl:Class".into())),
            Triple::new("test:MonthlyBudget", "rdfs:label", label("Orçamento Mensal")),
            Triple::new("test:BudgetCategory", "rdf:type", Object::Iri("owl:Class".into())),
            Triple::new("test:BudgetCategory", "rdfs:label", label("Categoria do Orçamento")),
            Triple::new("test:NotAClass", "rdf:type", Object::Iri("test:MonthlyBudget".into())),
            Triple::new("test:NotAClass", "rdfs:label", label("Orçamento Mensal")),
        ], "test").unwrap();
        for query in ["MonthlyBudget", "monthlybudget", "monthly budget", "ORÇAMENTO MENSAL", "test:MonthlyBudget"] {
            let (results, total) = search_class_definitions(&conn, query, None, None, false, 10, 0).unwrap();
            assert_eq!(total, if matches!(query, "MonthlyBudget" | "monthly budget" | "ORÇAMENTO MENSAL") { 2 } else { 1 }, "{query}");
            assert_eq!(results[0].id, "test:MonthlyBudget");
            assert_eq!(results[0].entity_type, "class");
        }
        let (page, total) = search_class_definitions(&conn, "orçamento", Some("owl:Class"), None, false, 1, 1).unwrap();
        assert_eq!(total, 2);
        assert_eq!(page.len(), 1);
        let (none, total) = search_class_definitions(&conn, "no matching class", None, None, false, 10, 0).unwrap();
        assert!(none.is_empty());
        assert_eq!(total, 0);
        let filter = vec![("rdfs:label".into(), "Orçamento Mensal".into(), "=".into())];
        let (filtered, total) = search_class_definitions(&conn, "", None, Some(&filter), false, 10, 0).unwrap();
        assert_eq!(total, 1);
        assert_eq!(filtered[0].id, "test:MonthlyBudget");
    }
}
