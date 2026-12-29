use crate::core_ontology::whatsapp::is_internal_payload_property;

// @story foundation:UserStory_1774128781761
// @ac foundation:AcceptanceCriterion_1780758903811
pub(super) fn score_entity_against_tokens(
    iri: &str,
    triples: &[crate::eavto::Triple],
    tokens: &[String],
    matched_properties: &mut Vec<serde_json::Value>,
) -> Option<(usize, u64)> {
    let label = triples
        .iter()
        .find(|t| t.predicate == "rdfs:label")
        .and_then(|t| t.object.as_literal())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    let local_part = iri.split(':').last().unwrap_or("").to_lowercase();

    let mut coverage = 0;
    let mut total_score: u64 = 0;
    let normalized_iri = iri.to_lowercase();

    for token in tokens {
        let token_lower = token.to_lowercase();
        let mut token_score: i32 = 0;
        let mut matched_prop: Option<serde_json::Value> = None;

        if normalized_iri == token_lower || local_part == token_lower {
            token_score = 100;
        } else if label == token_lower {
            token_score = 50;
        } else if label.starts_with(&token_lower) {
            token_score = 40;
        } else if label.contains(&token_lower) {
            token_score = 30;
        } else {
            let comment_match = triples.iter().find(|t| {
                t.predicate == "rdfs:comment"
                    && t.object
                        .as_literal()
                        .map(|v| v.to_lowercase().contains(&token_lower))
                        .unwrap_or(false)
            });
            if comment_match.is_some() {
                token_score = 20;
                matched_prop = Some(serde_json::json!({ "detail_iri": "rdfs:comment" }));
            } else {
                let prop_match = triples.iter().find(|t| {
                    t.predicate != "rdfs:label"
                        && t.predicate != "rdfs:comment"
                        && t.predicate != "foundation:hasIcon"
                        && !is_internal_payload_property(&t.predicate)
                        && t.object
                            .as_literal()
                            .map(|v| v.to_lowercase().contains(&token_lower))
                            .unwrap_or(false)
                });
                if let Some(pm) = prop_match {
                    token_score = 10;
                    matched_prop = Some(serde_json::json!({ "detail_iri": pm.predicate }));
                }
            }
        }

        if token_score == 0 {
            continue;
        }
        coverage += 1;
        total_score += token_score as u64;
        if let Some(mp) = matched_prop {
            if !matched_properties.contains(&mp) {
                matched_properties.push(mp);
            }
        }
    }

    (coverage > 0).then_some((coverage, total_score))
}

pub(super) fn matched_properties_for_tokens(
    iri: &str,
    triples: &[crate::eavto::Triple],
    tokens: &[String],
) -> Vec<serde_json::Value> {
    let local_part = iri.split(':').last().unwrap_or("").to_lowercase();
    let label = triples
        .iter()
        .find(|t| t.predicate == "rdfs:label")
        .and_then(|t| t.object.as_literal())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    let mut matched: Vec<serde_json::Value> = Vec::new();

    for token in tokens {
        let tok = token.to_lowercase();

        if iri.to_lowercase().contains(&tok) || local_part.contains(&tok) || label.contains(&tok) {
            continue;
        }

        let prop_match = triples.iter().find(|t| {
            t.predicate != "rdfs:label"
                && t.predicate != "foundation:hasIcon"
                && !is_internal_payload_property(&t.predicate)
                && t.object
                    .as_literal()
                    .map(|v| v.to_lowercase().contains(&tok))
                    .unwrap_or(false)
        });

        if let Some(pm) = prop_match {
            let entry = serde_json::json!({ "detail_iri": pm.predicate });
            if !matched.iter().any(|e| e == &entry) {
                matched.push(entry);
            }
        }
    }

    matched
}

pub(super) fn entity_type_matches(type_iri: Option<&str>, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(f) => {
            let is_class = type_iri == Some("owl:Class");
            let et = if is_class { "class" } else { "individual" };
            et == f
        }
    }
}
