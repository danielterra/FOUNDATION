use crate::owl::DbExecutor;
use crate::owl::{self, Individual, Object, Triple};
use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::HashSet;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

const OPENROUTER_MODELS_PAGE_SIZE: u64 = 1_000;

#[derive(Default)]
struct RecoveryRequests {
    running: bool,
    pending: bool,
}

impl RecoveryRequests {
    fn request(&mut self) -> bool {
        self.pending = true;
        if self.running {
            return false;
        }
        self.running = true;
        true
    }
    fn next(&mut self) -> bool {
        if self.pending {
            self.pending = false;
            true
        } else {
            self.running = false;
            false
        }
    }
}

#[cfg(test)]
mod recovery_request_tests {
    use super::RecoveryRequests;

    #[test]
    fn concurrent_requests_coalesce_and_later_import_is_not_lost() {
        let mut requests = RecoveryRequests::default();
        assert!(requests.request());
        assert!(requests.next());
        assert!(!requests.request());
        assert!(!requests.request());
        assert!(requests.next());
        assert!(!requests.next());
        assert!(requests.request());
        assert!(requests.next());
    }
}

static AI_RECOVERY_REQUESTS: Mutex<RecoveryRequests> = Mutex::new(RecoveryRequests {
    running: false,
    pending: false,
});

struct RecoveryWorkerGuard {
    armed: bool,
}
impl Drop for RecoveryWorkerGuard {
    fn drop(&mut self) {
        if self.armed {
            AI_RECOVERY_REQUESTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .running = false;
        }
    }
}

fn validate_openai_model_catalog_service(
    conn: &crate::owl::Connection,
    service_iri: &str,
) -> Result<(), String> {
    crate::commands::setup_ai::validate_setup_ai_service_structure(conn, service_iri)?;
    let service = Individual::get(conn, service_iri)
        .map_err(|error| format!("Unable to read the selected AI service: {error}"))?
        .ok_or_else(|| format!("AI service '{}' does not exist", service_iri))?;
    let base_url = service
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:apiBaseUrl")
        .and_then(|(_, value)| value.as_literal())
        .unwrap_or_default();
    let is_openai_api = url::Url::parse(&base_url)
        .ok()
        .and_then(|url| url.host_str().map(|host| host == "api.openai.com"))
        .unwrap_or(false);
    if !is_openai_api {
        return Err(format!("'{}' is not an OpenAI service", service_iri));
    }
    Ok(())
}

#[cfg(test)]
mod openai_model_catalog_service_tests {
    use super::validate_openai_model_catalog_service;
    use crate::owl::{Class, ClassType, Individual, Object, Triple};

    fn setup_service(iri: &str, class_iri: &str, base_url: &str) -> crate::owl::Connection {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        Class::new(class_iri)
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "Test AI service",
                "https://example.com/icon.svg",
                None,
                "test",
            )
            .unwrap();
        Individual::new(iri)
            .assert_without_icon(&mut conn, class_iri, "Test AI service", "test")
            .unwrap();
        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                iri,
                "foundation:apiBaseUrl",
                Object::Literal {
                    value: base_url.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )],
            "test",
        )
        .unwrap();
        conn
    }

    #[test]
    fn accepts_a_valid_openai_api_service_from_ontology_types() {
        let conn = setup_service(
            "test:OpenAIService",
            "foundation:AIAPIService",
            "https://api.openai.com/v1",
        );

        assert!(validate_openai_model_catalog_service(&conn, "test:OpenAIService").is_ok());
    }

    #[test]
    fn rejects_a_non_ai_api_service_even_when_its_endpoint_is_openai() {
        let conn = setup_service(
            "test:OtherService",
            "foundation:OtherService",
            "https://api.openai.com/v1",
        );

        assert!(
            validate_openai_model_catalog_service(&conn, "test:OtherService")
                .unwrap_err()
                .contains("is not an AI API service")
        );
    }

    #[test]
    fn rejects_an_ai_api_service_with_a_non_openai_endpoint() {
        let conn = setup_service(
            "test:OtherEndpointService",
            "foundation:AIAPIService",
            "https://example.com/v1",
        );

        assert!(
            validate_openai_model_catalog_service(&conn, "test:OtherEndpointService")
                .unwrap_err()
                .contains("is not an OpenAI service")
        );
    }
}

struct OpenRouterModelPage {
    data: Vec<serde_json::Value>,
    total_count: u64,
}

fn parse_openrouter_model_page(body: serde_json::Value) -> Result<OpenRouterModelPage, String> {
    let data = body
        .get("data")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .ok_or_else(|| {
            "Unexpected response format from /models endpoint: data must be an array".to_string()
        })?;
    let total_count = body
        .get("total_count")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "Unexpected response format from /models endpoint: total_count must be a non-negative integer".to_string())?;

    Ok(OpenRouterModelPage { data, total_count })
}

fn append_openrouter_model_page(
    page: OpenRouterModelPage,
    expected_total: &mut Option<u64>,
    models: &mut Vec<serde_json::Value>,
    model_ids: &mut HashSet<String>,
) -> Result<u64, String> {
    match expected_total {
        Some(expected) if *expected != page.total_count => {
            return Err(format!(
                "OpenRouter catalog changed during pagination: total_count was {} and is now {}",
                expected, page.total_count
            ));
        }
        None => *expected_total = Some(page.total_count),
        _ => {}
    }

    for model in page.data {
        let id = model
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| {
                "OpenRouter model response contains an item without a valid id".to_string()
            })?;
        if model_ids.insert(id.to_string()) {
            models.push(model);
        }
    }

    expected_total.ok_or_else(|| "OpenRouter response omitted total_count".to_string())
}

fn validate_complete_openrouter_catalog(
    models: &[serde_json::Value],
    total_count: u64,
) -> Result<(), String> {
    let collected = u64::try_from(models.len())
        .map_err(|_| "OpenRouter catalog exceeds the supported item count".to_string())?;
    if collected != total_count {
        return Err(format!(
            "OpenRouter catalog is incomplete: collected {} unique models but total_count is {}",
            collected, total_count
        ));
    }
    Ok(())
}

fn advance_openrouter_offset(
    offset: u64,
    page_len: u64,
    total_count: u64,
) -> Result<Option<u64>, String> {
    let next_offset = offset
        .checked_add(page_len)
        .ok_or_else(|| "OpenRouter pagination offset exceeds the supported range".to_string())?;
    if next_offset > total_count {
        return Err(format!(
            "OpenRouter catalog returned more records than total_count: offset {} plus page size {} exceeds {}",
            offset, page_len, total_count
        ));
    }
    if next_offset == total_count {
        return Ok(None);
    }
    if page_len == 0 || page_len != OPENROUTER_MODELS_PAGE_SIZE {
        return Err(format!(
            "OpenRouter catalog is incomplete at offset {}: received {} models, expected another page of {} before total_count {}",
            offset, page_len, OPENROUTER_MODELS_PAGE_SIZE, total_count
        ));
    }
    Ok(Some(next_offset))
}

#[derive(Debug, PartialEq)]
struct ParameterCounts {
    total: Option<u64>,
    active: Option<u64>,
}

fn parse_parameter_quantity(token: &str, following: Option<&str>) -> Option<u64> {
    let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.');
    let (number, multiplier) = match token.chars().last()?.to_ascii_lowercase() {
        'k' => (&token[..token.len() - 1], 1_000_f64),
        'm' => (&token[..token.len() - 1], 1_000_000_f64),
        'b' => (&token[..token.len() - 1], 1_000_000_000_f64),
        't' => (&token[..token.len() - 1], 1_000_000_000_000_f64),
        _ => {
            let unit = following?.trim_matches(|c: char| !c.is_ascii_alphabetic());
            let multiplier = match unit.to_ascii_lowercase().as_str() {
                "thousand" => 1_000_f64,
                "million" => 1_000_000_f64,
                "billion" => 1_000_000_000_f64,
                "trillion" => 1_000_000_000_000_f64,
                _ => return None,
            };
            (token, multiplier)
        }
    };
    let value = number.parse::<f64>().ok()? * multiplier;
    (value.is_finite() && value > 0.0 && value.fract() == 0.0 && value <= u64::MAX as f64)
        .then_some(value as u64)
}

fn parse_parameter_counts(description: &str) -> ParameterCounts {
    let parsed = description
        .split(|character| matches!(character, ',' | ';' | '\n'))
        .map(parse_parameter_counts_segment)
        .collect::<Vec<_>>();
    ParameterCounts {
        total: unique(parsed.iter().filter_map(|counts| counts.total).collect()),
        active: unique(parsed.iter().filter_map(|counts| counts.active).collect()),
    }
}

fn openrouter_context_length(value: Option<u64>) -> Result<Option<i64>, String> {
    value
        .map(i64::try_from)
        .transpose()
        .map_err(|_| "OpenRouter context length exceeds the supported range".to_string())
}

fn openrouter_price_per_million(value: Option<f64>) -> Option<f64> {
    value
        .filter(|price| price.is_finite() && *price >= 0.0)
        .map(|price| price * 1_000_000.0)
}

fn parse_parameter_counts_segment(description: &str) -> ParameterCounts {
    let tokens: Vec<&str> = description.split_whitespace().collect();
    let mut totals = Vec::new();
    let mut actives = Vec::new();

    for (index, token) in tokens.iter().enumerate() {
        let (quantity, consumed_unit) = if index + 1 < tokens.len() {
            match parse_parameter_quantity(token, Some(tokens[index + 1])) {
                Some(value)
                    if !token
                        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.')
                        .chars()
                        .last()
                        .is_some_and(|c| {
                            matches!(c.to_ascii_lowercase(), 'k' | 'm' | 'b' | 't')
                        }) =>
                {
                    (Some(value), 1)
                }
                Some(value) => (Some(value), 0),
                None => (None, 0),
            }
        } else {
            (parse_parameter_quantity(token, None), 0)
        };
        let Some(quantity) = quantity else { continue };
        let start = index.saturating_sub(5);
        let end = (index + consumed_unit + 6).min(tokens.len());
        let context = tokens[start..end]
            .iter()
            .enumerate()
            .map(|(offset, word)| {
                (
                    start + offset,
                    word.trim_matches(|c: char| !c.is_ascii_alphabetic())
                        .to_ascii_lowercase(),
                )
            })
            .collect::<Vec<_>>();
        let parameter_positions = context
            .iter()
            .filter(|(_, word)| {
                matches!(
                    word.as_str(),
                    "parameter" | "parameters" | "param" | "params"
                )
            })
            .map(|(position, _)| *position)
            .collect::<Vec<_>>();
        if !parameter_positions
            .iter()
            .any(|position| index.abs_diff(*position) <= 5)
        {
            continue;
        }
        let mut labels = context
            .iter()
            .filter(|(_, word)| word == "total" || word == "active")
            .filter(|(label_position, _)| {
                index.abs_diff(*label_position) <= 1
                    || parameter_positions.iter().any(|parameter_position| {
                        index.abs_diff(*parameter_position) <= 3
                            && parameter_position.abs_diff(*label_position) <= 1
                    })
            })
            .map(|(label_index, word)| (index.abs_diff(*label_index), word.as_str()))
            .collect::<Vec<_>>();
        labels.sort_by_key(|(distance, _)| *distance);
        let nearest_distance = labels.first().map(|(distance, _)| *distance);
        let nearest_labels: Vec<&str> = labels
            .iter()
            .take_while(|(distance, _)| Some(*distance) == nearest_distance)
            .map(|(_, label)| *label)
            .collect();
        match nearest_labels.as_slice() {
            ["total"] => totals.push(quantity),
            ["active"] => actives.push(quantity),
            _ => {}
        }
    }

    ParameterCounts {
        total: unique(totals),
        active: unique(actives),
    }
}

fn unique(values: Vec<u64>) -> Option<u64> {
    let first = *values.first()?;
    values.iter().all(|value| *value == first).then_some(first)
}

fn extract_recommendation(description: &str, start: usize, marker_len: usize) -> Option<String> {
    let recommendation = description[start + marker_len..]
        .trim_start_matches(|character: char| {
            character.is_whitespace() || matches!(character, '-' | '—' | ':')
        })
        .split(['\n', '.', ';'])
        .next()?
        .trim();
    (!recommendation.is_empty()).then(|| recommendation.to_string())
}

fn parse_recommended_use(description: &str) -> Option<String> {
    let lower = description.to_ascii_lowercase();
    let markers = [
        "recommended use",
        "recommended for",
        "recommended application",
        "best for",
    ];
    let recommendations = markers
        .iter()
        .flat_map(|marker| {
            lower
                .match_indices(marker)
                .filter_map(|(start, _)| extract_recommendation(description, start, marker.len()))
        })
        .collect::<HashSet<_>>();

    (recommendations.len() == 1)
        .then(|| recommendations.into_iter().next())
        .flatten()
}

const OPENROUTER_BENCHMARK_SOURCE: &str = "artificial-analysis";

fn parse_openrouter_benchmarks(body: serde_json::Value) -> Result<serde_json::Value, String> {
    let meta = body
        .get("meta")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            "Unexpected response format from /benchmarks: meta must be an object".to_string()
        })?;
    let as_of = meta
        .get("as_of")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "OpenRouter benchmark response omitted meta.as_of".to_string())?;
    chrono::DateTime::parse_from_rfc3339(as_of).map_err(|_| {
        "OpenRouter benchmark response has an invalid meta.as_of timestamp".to_string()
    })?;
    let data = body
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            "Unexpected response format from /benchmarks: data must be an array".to_string()
        })?;

    let mut counts = std::collections::HashMap::<String, usize>::new();
    for item in data {
        if item.get("source").and_then(serde_json::Value::as_str)
            != Some(OPENROUTER_BENCHMARK_SOURCE)
        {
            continue;
        }
        if let Some(model_id) = item
            .get("model_permaslug")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            *counts.entry(model_id.to_string()).or_default() += 1;
        }
    }

    let models = data
        .iter()
        .filter(|item| {
            item.get("source").and_then(serde_json::Value::as_str)
                == Some(OPENROUTER_BENCHMARK_SOURCE)
        })
        .filter_map(|item| {
            let model_id = item
                .get("model_permaslug")
                .and_then(serde_json::Value::as_str)?;
            if counts.get(model_id) != Some(&1) {
                return None;
            }

            let score = |key: &str, dimension: &str| {
                let value = item.get(key).and_then(serde_json::Value::as_f64)?;
                (value.is_finite() && value >= 0.0).then(|| {
                    serde_json::json!({
                        "score": value,
                        "dimension": dimension,
                        "source": OPENROUTER_BENCHMARK_SOURCE,
                        "asOf": as_of,
                    })
                })
            };
            let mut benchmarks = serde_json::Map::new();
            for (key, dimension) in [
                ("intelligence_index", "intelligence"),
                ("coding_index", "coding"),
                ("agentic_index", "agentic"),
            ] {
                if let Some(value) = score(key, dimension) {
                    benchmarks.insert(dimension.to_string(), value);
                }
            }
            (!benchmarks.is_empty())
                .then(|| serde_json::json!({ "modelId": model_id, "benchmarks": benchmarks }))
        })
        .collect::<Vec<_>>();

    let ambiguous_model_ids = counts
        .into_iter()
        .filter_map(|(model_id, count)| (count > 1).then_some(model_id))
        .collect::<Vec<_>>();
    let available_dimensions = ["intelligence", "coding", "agentic"]
        .into_iter()
        .filter(|dimension| {
            models
                .iter()
                .any(|model| model["benchmarks"][dimension].is_object())
        })
        .collect::<Vec<_>>();

    Ok(serde_json::json!({
        "available": !available_dimensions.is_empty(),
        "availableDimensions": available_dimensions,
        "source": OPENROUTER_BENCHMARK_SOURCE,
        "sourceUrl": meta.get("source_url").and_then(serde_json::Value::as_str),
        "citation": meta.get("citation").and_then(serde_json::Value::as_str),
        "asOf": as_of,
        "models": models,
        "ambiguousModelIds": ambiguous_model_ids,
    }))
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__list_openrouter_models(
    api_key: String,
    base_url: String,
) -> Result<Vec<serde_json::Value>, String> {
    let base_url = base_url.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))?;

    let mut models = Vec::new();
    let mut model_ids = HashSet::new();
    let mut expected_total = None;
    let mut offset = 0_u64;

    loop {
        let url = format!(
            "{}/models?supported_parameters=tools&limit={}&offset={}",
            base_url, OPENROUTER_MODELS_PAGE_SIZE, offset
        );
        let response = client
            .get(&url)
            .header("Authorization", format!("Bearer {}", api_key))
            .send()
            .await
            .map_err(|e| format!("Failed to fetch models from {}: {}", url, e))?;

        if !response.status().is_success() {
            let status = response.status();
            return Err(format!(
                "OpenRouter models endpoint returned HTTP {} at offset {}",
                status, offset
            ));
        }

        let body: serde_json::Value = response.json().await.map_err(|e| {
            format!(
                "Failed to parse models response at offset {}: {}",
                offset, e
            )
        })?;
        let page = parse_openrouter_model_page(body)?;
        let page_len = u64::try_from(page.data.len())
            .map_err(|_| "OpenRouter page exceeds the supported item count".to_string())?;
        let total_count =
            append_openrouter_model_page(page, &mut expected_total, &mut models, &mut model_ids)?;

        let Some(next_offset) = advance_openrouter_offset(offset, page_len, total_count)? else {
            break;
        };
        offset = next_offset;
    }

    let total_count =
        expected_total.ok_or_else(|| "OpenRouter returned no catalog page".to_string())?;
    validate_complete_openrouter_catalog(&models, total_count)?;

    let result = models
        .iter()
        .map(|m| {
            let input_cost = m["pricing"]["prompt"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok());
            let output_cost = m["pricing"]["completion"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok());
            let description = m["description"].as_str().unwrap_or_default();
            let parameters = parse_parameter_counts(description);
            let recommended_use = parse_recommended_use(description);
            let recommendation_was_provided = recommended_use.is_some();
            let input_modalities = m["architecture"]["input_modalities"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let output_modalities = m["architecture"]["output_modalities"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let supported_parameters = m["supported_parameters"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let publisher = m["id"]
                .as_str()
                .and_then(|id| id.split_once('/').map(|(publisher, _)| publisher));
            let supports_tools = supported_parameters
                .iter()
                .any(|parameter| parameter.as_str() == Some("tools"));

            serde_json::json!({
                "id": m["id"].as_str().unwrap_or(""),
                "name": m["name"].as_str().unwrap_or(""),
                "publisher": publisher,
                "description": description,
                "recommendedUse": recommended_use,
                "recommendedUseStatus": if recommendation_was_provided { "provided" } else { "not_provided" },
                "contextLength": m["context_length"].as_u64(),
                "inputCostPerToken": input_cost,
                "outputCostPerToken": output_cost,
                "inputModalities": input_modalities,
                "outputModalities": output_modalities,
                "supportedParameters": supported_parameters,
                "parameterCountTotal": parameters.total,
                "parameterCountActive": parameters.active,
                "parameterCountStatus": if parameters.total.is_some() || parameters.active.is_some() { "reported" } else { "not_provided_or_ambiguous" },
                "supportsTools": supports_tools,
            })
        })
        .collect();

    Ok(result)
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__list_openrouter_benchmarks(
    api_key: String,
    base_url: String,
) -> Result<serde_json::Value, String> {
    let url = format!(
        "{}/benchmarks?source={}",
        base_url.trim_end_matches('/'),
        OPENROUTER_BENCHMARK_SOURCE
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|error| format!("Failed to create HTTP client: {}", error))?;
    let response = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", api_key))
        .send()
        .await
        .map_err(|error| format!("Failed to fetch OpenRouter benchmarks: {}", error))?;
    if !response.status().is_success() {
        return Err(format!(
            "OpenRouter benchmarks endpoint returned HTTP {}",
            response.status()
        ));
    }
    let body = response
        .json::<serde_json::Value>()
        .await
        .map_err(|error| format!("Failed to parse OpenRouter benchmarks response: {}", error))?;
    parse_openrouter_benchmarks(body)
}

#[cfg(test)]
mod openrouter_metadata_tests {
    use super::{
        advance_openrouter_offset, append_openrouter_model_page, openrouter_context_length,
        openrouter_price_per_million, parse_openrouter_benchmarks, parse_openrouter_model_page,
        parse_parameter_counts, parse_recommended_use, validate_complete_openrouter_catalog,
        OpenRouterModelPage, ParameterCounts, OPENROUTER_MODELS_PAGE_SIZE,
    };
    use std::collections::HashSet;

    fn model_page(ids: &[&str], total_count: u64) -> OpenRouterModelPage {
        OpenRouterModelPage {
            data: ids
                .iter()
                .map(|id| serde_json::json!({ "id": id }))
                .collect(),
            total_count,
        }
    }

    fn benchmark_response(data: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "data": data,
            "meta": {
                "as_of": "2026-11-04T00:00:00Z",
                "source_url": "https://artificialanalysis.ai/",
                "citation": "Artificial Analysis Intelligence Index"
            }
        })
    }

    #[test]
    fn parses_supported_benchmark_dimensions_with_provenance() {
        let parsed = parse_openrouter_benchmarks(benchmark_response(serde_json::json!([{
            "model_permaslug": "provider/model",
            "source": "artificial-analysis",
            "intelligence_index": 70.2,
            "coding_index": 66.1,
            "agentic_index": 58.3
        }])))
        .unwrap();

        assert_eq!(parsed["models"][0]["modelId"], "provider/model");
        for (dimension, expected) in [("intelligence", 70.2), ("coding", 66.1), ("agentic", 58.3)] {
            assert_eq!(
                parsed["models"][0]["benchmarks"][dimension]["score"],
                expected
            );
            assert_eq!(
                parsed["models"][0]["benchmarks"][dimension]["dimension"],
                dimension
            );
            assert_eq!(
                parsed["models"][0]["benchmarks"][dimension]["source"],
                "artificial-analysis"
            );
            assert_eq!(
                parsed["models"][0]["benchmarks"][dimension]["asOf"],
                "2026-11-04T00:00:00Z"
            );
        }
    }

    #[test]
    fn benchmark_model_without_scores_is_explicitly_unscored() {
        let parsed =
            parse_openrouter_benchmarks(benchmark_response(serde_json::json!([]))).unwrap();
        assert_eq!(parsed["available"], false);
        assert_eq!(parsed["availableDimensions"], serde_json::json!([]));
        assert_eq!(parsed["models"], serde_json::json!([]));
    }

    #[test]
    fn incomplete_benchmark_rows_only_expose_verified_dimensions() {
        let parsed = parse_openrouter_benchmarks(benchmark_response(serde_json::json!([{
            "model_permaslug": "provider/model",
            "source": "artificial-analysis",
            "coding_index": 66.1
        }])))
        .unwrap();
        assert_eq!(parsed["models"][0]["benchmarks"]["coding"]["score"], 66.1);
        assert_eq!(parsed["availableDimensions"], serde_json::json!(["coding"]));
        assert!(parsed["models"][0]["benchmarks"]
            .get("intelligence")
            .is_none());
        assert!(parsed["models"][0]["benchmarks"].get("agentic").is_none());

        assert!(parse_openrouter_benchmarks(serde_json::json!({
            "data": [], "meta": {}
        }))
        .is_err());
        assert!(parse_openrouter_benchmarks(serde_json::json!({
            "data": [], "meta": { "as_of": "yesterday" }
        }))
        .is_err());
    }

    #[test]
    fn ambiguous_model_mapping_is_reported_and_not_selected() {
        let row = serde_json::json!({
            "model_permaslug": "provider/model",
            "source": "artificial-analysis",
            "coding_index": 66.1
        });
        let parsed =
            parse_openrouter_benchmarks(benchmark_response(serde_json::json!([row.clone(), row])))
                .unwrap();
        assert_eq!(parsed["models"], serde_json::json!([]));
        assert_eq!(
            parsed["ambiguousModelIds"],
            serde_json::json!(["provider/model"])
        );
    }

    #[test]
    fn parses_openrouter_catalog_page_and_rejects_missing_fields() {
        let page = parse_openrouter_model_page(serde_json::json!({
            "data": [{ "id": "publisher/model" }],
            "total_count": 1
        }))
        .unwrap();
        assert_eq!(page.data.len(), 1);
        assert_eq!(page.total_count, 1);

        assert!(parse_openrouter_model_page(serde_json::json!({ "data": [] })).is_err());
        assert!(parse_openrouter_model_page(serde_json::json!({ "total_count": 0 })).is_err());
        assert!(parse_openrouter_model_page(serde_json::json!({
            "data": [],
            "total_count": -1
        }))
        .is_err());
    }

    #[test]
    fn combines_pages_by_model_id_and_rejects_total_count_changes() {
        let mut expected_total = None;
        let mut models = Vec::new();
        let mut ids = HashSet::new();
        append_openrouter_model_page(
            model_page(&["publisher/a"], 2),
            &mut expected_total,
            &mut models,
            &mut ids,
        )
        .unwrap();
        append_openrouter_model_page(
            model_page(&["publisher/a", "publisher/b"], 2),
            &mut expected_total,
            &mut models,
            &mut ids,
        )
        .unwrap();
        validate_complete_openrouter_catalog(&models, 2).unwrap();
        assert_eq!(models.len(), 2);

        assert!(append_openrouter_model_page(
            model_page(&["publisher/c"], 3),
            &mut expected_total,
            &mut models,
            &mut ids,
        )
        .is_err());
    }

    #[test]
    fn pagination_advances_full_pages_and_rejects_incomplete_pages() {
        assert_eq!(
            advance_openrouter_offset(0, OPENROUTER_MODELS_PAGE_SIZE, 1_500).unwrap(),
            Some(1_000)
        );
        assert_eq!(advance_openrouter_offset(1_000, 500, 1_500).unwrap(), None);
        assert_eq!(advance_openrouter_offset(0, 0, 0).unwrap(), None);
        assert!(advance_openrouter_offset(0, 999, 1_500).is_err());
        assert!(advance_openrouter_offset(0, 1_001, 1_000).is_err());
    }

    #[test]
    fn empty_catalog_is_valid_but_missing_models_are_not() {
        let mut expected_total = None;
        let mut models = Vec::new();
        let mut ids = HashSet::new();
        append_openrouter_model_page(
            model_page(&[], 0),
            &mut expected_total,
            &mut models,
            &mut ids,
        )
        .unwrap();
        validate_complete_openrouter_catalog(&models, 0).unwrap();

        let mut incomplete_total = None;
        let mut incomplete = Vec::new();
        let mut incomplete_ids = HashSet::new();
        append_openrouter_model_page(
            model_page(&["publisher/a"], 2),
            &mut incomplete_total,
            &mut incomplete,
            &mut incomplete_ids,
        )
        .unwrap();
        assert!(validate_complete_openrouter_catalog(&incomplete, 2).is_err());
    }

    #[test]
    fn preserves_missing_and_explicit_zero_context_lengths() {
        assert_eq!(openrouter_context_length(None).unwrap(), None);
        assert_eq!(openrouter_context_length(Some(0)).unwrap(), Some(0));
        assert_eq!(
            openrouter_context_length(Some(128_000)).unwrap(),
            Some(128_000)
        );
        assert!(openrouter_context_length(Some(u64::MAX)).is_err());
    }

    #[test]
    fn preserves_missing_and_explicit_zero_prices() {
        assert_eq!(openrouter_price_per_million(None), None);
        assert_eq!(openrouter_price_per_million(Some(0.0)), Some(0.0));
        assert_eq!(openrouter_price_per_million(Some(0.000_002)), Some(2.0));
        assert_eq!(openrouter_price_per_million(Some(-0.1)), None);
        assert_eq!(openrouter_price_per_million(Some(f64::INFINITY)), None);
    }

    #[test]
    fn parses_explicit_total_and_active_parameter_counts() {
        assert_eq!(
            parse_parameter_counts("70B total parameters, 13B active parameters"),
            ParameterCounts {
                total: Some(70_000_000_000),
                active: Some(13_000_000_000),
            }
        );
        assert_eq!(
            parse_parameter_counts("12B active parameters out of 120B total"),
            ParameterCounts {
                total: Some(120_000_000_000),
                active: Some(12_000_000_000),
            }
        );
    }

    #[test]
    fn parses_explicit_word_units_and_reversed_labels() {
        assert_eq!(
            parse_parameter_counts("Total parameters: 1.5 billion; active parameters: 800 million"),
            ParameterCounts {
                total: Some(1_500_000_000),
                active: Some(800_000_000),
            }
        );
    }

    #[test]
    fn omits_unlabeled_or_conflicting_parameter_counts() {
        assert_eq!(
            parse_parameter_counts("A 70B parameter model with 13B active parameters"),
            ParameterCounts {
                total: None,
                active: Some(13_000_000_000),
            }
        );
        assert_eq!(
            parse_parameter_counts("70B total parameters; 80B total parameters"),
            ParameterCounts {
                total: None,
                active: None,
            }
        );
        assert_eq!(
            parse_parameter_counts("A GPT-4 model for coding"),
            ParameterCounts {
                total: None,
                active: None,
            }
        );
    }

    #[test]
    fn extracts_only_explicit_recommended_use() {
        assert_eq!(
            parse_recommended_use(
                "Recommended for: coding and software engineering. Additional text."
            ),
            Some("coding and software engineering".to_string())
        );
        assert_eq!(
            parse_recommended_use("The model is recommended for legal document review."),
            Some("legal document review".to_string())
        );
        assert_eq!(
            parse_recommended_use("A capable model for coding and analysis."),
            None
        );
        assert_eq!(
            parse_recommended_use(
                "Recommended for coding. Best for research and long-form analysis."
            ),
            None
        );
        assert_eq!(
            parse_recommended_use("Recommended for coding. Recommended for coding."),
            Some("coding".to_string())
        );
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__ensure_openrouter_model(
    service_iri: String,
    model_id: String,
    model_name: String,
    context_length: Option<u64>,
    input_cost_per_token: Option<f64>,
    output_cost_per_token: Option<f64>,
    supports_tools: bool,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    let context_length = openrouter_context_length(context_length)?;
    let input_price_per_million = openrouter_price_per_million(input_cost_per_token);
    let output_price_per_million = openrouter_price_per_million(output_cost_per_token);

    executor
        .write(move |conn| {
            // Return existing IRI if this model was already registered for this service.
            // Query by offeredBy (IRI property) then filter by modelIdentifier (literal).
            let existing =
                owl::find_entities_with_property(conn, "foundation:offeredBy", &service_iri)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|iri| {
                        owl::get_literal_property(conn, iri, "foundation:modelIdentifier")
                            .ok()
                            .flatten()
                            .as_deref()
                            == Some(model_id.as_str())
                    });

            if let Some(iri) = existing {
                return Ok(iri);
            }

            let timestamp = chrono::Utc::now().timestamp_millis();
            let model_iri = format!("foundation:AIModel_{}", timestamp);
            let ind = Individual::new(&model_iri);

            ind.assert(conn, "foundation:AIModel", &model_name, "smart_toy", "ai")
                .map_err(|e| format!("Failed to create AIModel: {}", e))?;

            let mut props: Vec<Triple> = vec![
                Triple::new(
                    &model_iri,
                    "foundation:modelIdentifier",
                    Object::Literal {
                        value: model_id.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(&model_iri, "foundation:offeredBy", Object::Iri(service_iri.clone())),
            ];
            // estimate_call_cost reads price per million tokens, so convert from OR's per-token values
            if let Some(input_price_per_million) = input_price_per_million {
                props.push(Triple::new(
                    &model_iri,
                    "foundation:inputPricePerMTok",
                    Object::Number(input_price_per_million),
                ));
            }
            if let Some(output_price_per_million) = output_price_per_million {
                props.push(Triple::new(
                    &model_iri,
                    "foundation:outputPricePerMTok",
                    Object::Number(output_price_per_million),
                ));
            }
            if supports_tools {
                props.push(Triple::new(
                    &model_iri,
                    "foundation:modelCapability",
                    Object::Literal {
                        value: "tool_calling".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ));
            }

            crate::owl::assert_raw_triples(conn, &props, "ai")
                .map_err(|e| format!("Failed to persist model properties: {}", e))?;

            if let Some(total) = context_length.filter(|&n| n > 0) {
                crate::ai::context_budget::profile::record_catalog_window(
                    conn, &service_iri, &model_iri, &model_id,
                    u32::try_from(total).map_err(|_| "Invalid catalog context length")?,
                )?;
            }
            Ok(model_iri)
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__list_api_calls(
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    cursor: Option<ApiCallCursor>,
    limit: Option<i64>,
    snapshot_tx: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    let page_size = limit.unwrap_or(100).clamp(1, 500) as usize;
    let (range_start, range_end) = api_call_range(from_ms, to_ms)?;
    let requested_snapshot = match cursor.as_ref() {
        Some(cursor) => {
            if cursor.from_ms != from_ms || cursor.to_ms != to_ms {
                return Err("A continuation cursor requires the original date interval".to_string());
            }
            if snapshot_tx.is_some_and(|snapshot| snapshot != cursor.snapshot_tx) {
                return Err("A continuation cursor requires its original snapshotTx".to_string());
            }
            Some(cursor.snapshot_tx)
        }
        None => match snapshot_tx {
            Some(snapshot) => Some(snapshot),
            None => None,
        },
    };
    executor
        .read(move |conn| {
            let pinned_tx = match requested_snapshot {
                Some(snapshot) => snapshot,
                None => crate::owl::current_snapshot_tx(conn)?,
            };
            let result = owl::page_relation_by_datetime_as_of(
                conn,
                "rdf:type",
                "foundation:AIAPICall",
                pinned_tx,
                "foundation:calledAt",
                range_start.as_deref(),
                range_end.as_deref(),
                false,
                cursor
                    .as_ref()
                    .map(|cursor| (cursor.order_key, cursor.iri.as_str())),
                page_size as i64 + 1,
                "foundation:hasStatus",
                "foundation:calledAt",
                "foundation:Status_1772596341042",
                "foundation:Status_1772993026091",
            )?;
            let has_more = result.items.len() > page_size;
            let page_items = result.items.into_iter().take(page_size).collect::<Vec<_>>();
            let next_cursor = if has_more {
                page_items.last().map(|item| ApiCallCursor {
                    order_key: item.key_julian_day,
                    iri: item.subject.clone(),
                    snapshot_tx: pinned_tx,
                    from_ms,
                    to_ms,
                })
            } else {
                None
            };
            let items: Vec<serde_json::Value> = page_items
                .into_iter()
                .filter_map(|row| {
                    let iri = row.subject;
                    let ind = Individual::get(conn, &iri).ok().flatten()?;

                    let called_at = ind
                        .properties
                        .iter()
                        .find(|(k, _)| k == "foundation:calledAt")
                        .and_then(|(_, v)| v.as_literal())
                        .unwrap_or_default();

                    let get_int = |prop: &str| {
                        ind.properties
                            .iter()
                            .find(|(k, _)| k == prop)
                            .and_then(|(_, v)| {
                                if let Object::Integer(n) = v {
                                    Some(*n as u64)
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0)
                    };

                    let get_num = |prop: &str| {
                        ind.properties
                            .iter()
                            .find(|(k, _)| k == prop)
                            .and_then(|(_, v)| match v {
                                Object::Number(n) => Some(*n),
                                Object::Literal { value, .. } => value.parse::<f64>().ok(),
                                _ => None,
                            })
                    };

                    let model = ind
                        .properties
                        .iter()
                        .find(|(k, _)| k == "foundation:model")
                        .and_then(|(_, v)| v.as_literal())
                        .unwrap_or_default();

                    let conv_iri = ind
                        .properties
                        .iter()
                        .find(|(k, _)| k == "foundation:generatedByConversation")
                        .and_then(|(_, v)| {
                            if let Object::Iri(s) = v {
                                Some(s.clone())
                            } else {
                                None
                            }
                        });

                    Some(serde_json::json!({
                        "iri": iri,
                        "model": model,
                        "calledAt": called_at,
                        "inputTokens": get_int("foundation:inputTokens"),
                        "outputTokens": get_int("foundation:outputTokens"),
                        "estimatedCost": get_num("foundation:estimatedCost"),
                        "conversationIri": conv_iri,
                    }))
                })
                .collect();

            Ok(serde_json::json!({
                "items": items,
                "next_cursor": next_cursor,
                "has_more": has_more,
                "snapshot_tx": pinned_tx,
                "total_count": result.stats.total_count,
            }))
        })
        .await
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiCallCursor {
    order_key: f64,
    iri: String,
    snapshot_tx: i64,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
}

fn api_call_range(
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> Result<(Option<String>, Option<String>), String> {
    let start = from_ms
        .map(|millis| {
            DateTime::<Utc>::from_timestamp_millis(millis)
                .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Millis, true))
                .ok_or_else(|| "fromMs is outside the supported date range".to_string())
        })
        .transpose()?;
    let end = to_ms
        .map(|millis| {
            let exclusive_end = millis
                .checked_add(1)
                .ok_or_else(|| "toMs is outside the supported date range".to_string())?;
            DateTime::<Utc>::from_timestamp_millis(exclusive_end)
                .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Millis, true))
                .ok_or_else(|| "toMs is outside the supported date range".to_string())
        })
        .transpose()?;
    Ok((start, end))
}

#[cfg(test)]
mod api_call_history_tests {
    use super::api_call_range;
    use crate::owl::{self, Connection};

    fn setup_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE transactions (id INTEGER PRIMARY KEY, origin TEXT, created_at INTEGER);
             CREATE TABLE origins (id INTEGER PRIMARY KEY, name TEXT UNIQUE);
             CREATE TABLE triples (
                id INTEGER PRIMARY KEY AUTOINCREMENT, subject TEXT NOT NULL, predicate TEXT NOT NULL,
                object TEXT, object_value TEXT, object_type TEXT NOT NULL, object_datatype TEXT,
                object_language TEXT, object_number REAL, object_integer INTEGER, object_datetime INTEGER,
                object_boolean INTEGER, tx INTEGER NOT NULL, origin_id INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL DEFAULT 0, retracted INTEGER NOT NULL DEFAULT 0,
                is_current INTEGER NOT NULL DEFAULT 1
             );",
        )
        .unwrap();
        conn
    }

    fn add_api_call(conn: &Connection, iri: &str, called_at: &str, tx: i64) {
        conn.execute(
            "INSERT INTO triples (subject,predicate,object,object_type,tx) VALUES (?1,'rdf:type','foundation:AIAPICall','iri',?3)",
            rusqlite::params![iri, "foundation:AIAPICall", tx],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO triples (subject,predicate,object_value,object_type,object_datatype,tx) VALUES (?1,'foundation:calledAt',?2,'literal','xsd:dateTime',?3)",
            rusqlite::params![iri, called_at, tx],
        )
        .unwrap();
    }

    fn page(
        conn: &Connection,
        snapshot_tx: i64,
        range_start: Option<&str>,
        range_end: Option<&str>,
        after: Option<(f64, &str)>,
        limit: i64,
    ) -> owl::DateTimePage {
        owl::page_relation_by_datetime_as_of(
            conn,
            "rdf:type",
            "foundation:AIAPICall",
            snapshot_tx,
            "foundation:calledAt",
            range_start,
            range_end,
            false,
            after,
            limit,
            "foundation:hasStatus",
            "foundation:calledAt",
            "foundation:UnusedCompletedStatus",
            "foundation:UnusedFailedStatus",
        )
        .unwrap()
    }

    #[test]
    fn empty_interval_returns_no_items_and_zero_count() {
        let conn = setup_db();
        add_api_call(&conn, "foundation:Call_1", "2026-11-04T12:00:00.000Z", 1);
        let (start, end) =
            api_call_range(Some(1_793_802_000_000), Some(1_793_801_000_000)).unwrap();
        let result = page(&conn, 1, start.as_deref(), end.as_deref(), None, 10);
        assert!(result.items.is_empty());
        assert_eq!(result.stats.total_count, 0);
    }

    #[test]
    fn first_page_and_continuation_keep_date_order_and_snapshot() {
        let conn = setup_db();
        add_api_call(&conn, "foundation:Call_1", "2026-11-04T10:00:00.000Z", 1);
        add_api_call(&conn, "foundation:Call_2", "2026-11-04T11:00:00.000Z", 2);
        add_api_call(&conn, "foundation:Call_3", "2026-11-04T12:00:00.000Z", 3);
        let (start, end) = api_call_range(None, None).unwrap();
        let first = page(&conn, 3, start.as_deref(), end.as_deref(), None, 2);
        assert_eq!(first.stats.total_count, 3);
        assert_eq!(first.items.len(), 2);
        assert_eq!(first.items[0].subject, "foundation:Call_3");
        assert_eq!(first.items[1].subject, "foundation:Call_2");

        add_api_call(&conn, "foundation:Call_4", "2026-11-04T13:00:00.000Z", 4);
        let last = first.items.last().unwrap();
        let continuation = page(
            &conn,
            3,
            start.as_deref(),
            end.as_deref(),
            Some((last.key_julian_day, last.subject.as_str())),
            2,
        );
        assert_eq!(continuation.stats.total_count, 3);
        assert_eq!(continuation.items.len(), 1);
        assert_eq!(continuation.items[0].subject, "foundation:Call_1");
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__get_fallback_models(
    service_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<String>, String> {
    executor
        .read(move |conn| {
            let json = owl::get_literal_property(
                conn,
                &service_iri,
                "foundation:fallbackModelIdentifiers",
            )
            .unwrap_or_default()
            .unwrap_or_default();
            Ok(serde_json::from_str(&json).unwrap_or_default())
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__save_fallback_models(
    service_iri: String,
    model_ids: Vec<String>,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let json = serde_json::to_string(&model_ids)
        .map_err(|e| format!("Failed to serialize fallback models: {}", e))?;
    executor
        .write(move |conn| {
            Individual::new(&service_iri)
                .add_property(
                    conn,
                    "foundation:fallbackModelIdentifiers",
                    vec![Object::Literal {
                        value: json,
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to save fallback models: {}", e))?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__validate_provider_key(api_key: String, base_url: String) -> Result<(), String> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))?;

    let response = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", api_key))
        .send()
        .await
        .map_err(|e| format!("URL unreachable ({}): {}", url, e))?;

    match response.status().as_u16() {
        200..=299 => Ok(()),
        401 => Err("Invalid API key (401 Unauthorized).".to_string()),
        403 => Err("Access denied (403 Forbidden). Check the API key.".to_string()),
        code => Err(format!("Validation failed: HTTP {}.", code)),
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__get_service_base_url(
    service_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<String, String> {
    executor
        .read(move |conn| {
            Ok(
                owl::get_literal_property(conn, &service_iri, "foundation:apiBaseUrl")
                    .unwrap_or_default()
                    .unwrap_or_default(),
            )
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__save_service_base_url(
    service_iri: String,
    base_url: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            Individual::new(&service_iri)
                .add_property(
                    conn,
                    "foundation:apiBaseUrl",
                    vec![Object::Literal {
                        value: base_url,
                        datatype: Some("xsd:anyURI".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to save base URL: {}", e))?;
            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1775262446927
// @ac foundation:AcceptanceCriterion_1780780158793
// @ac foundation:AcceptanceCriterion_1780780158829
// @story foundation:UserStory_1775265802319
// @ac foundation:AcceptanceCriterion_1780780300254
// @ac foundation:AcceptanceCriterion_1780780300288
pub async fn ai__save_api_key(
    _app: AppHandle,
    api_key: String,
    service_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            // Retract previous API key if one is linked to the service
            if let Ok(Some(old_key_iri)) =
                owl::get_iri_property(conn, &service_iri, "foundation:apiKey")
            {
                Individual::retract(conn, &old_key_iri, "ai")
                    .map_err(|e| format!("Failed to retract old credential: {}", e))?;
            }

            let timestamp = chrono::Utc::now().timestamp_millis();
            let api_key_iri = format!("foundation:ClaudeAPIKey_{}", timestamp);
            let credential = Individual::new(&api_key_iri);

            credential
                .assert(
                    conn,
                    "foundation:APIKey",
                    "Claude AI API Key",
                    "vpn_key",
                    "ai",
                )
                .map_err(|e| format!("Failed to create APIKey: {}", e))?;

            credential
                .add_property(
                    conn,
                    "foundation:credentialValue",
                    vec![Object::Literal {
                        value: api_key,
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set credential value: {}", e))?;

            credential
                .add_property(
                    conn,
                    "foundation:credentialCreatedAt",
                    vec![Object::DateTime(
                        chrono::DateTime::from_timestamp_millis(timestamp)
                            .unwrap_or_default()
                            .to_rfc3339(),
                    )],
                    "ai",
                )
                .map_err(|e| format!("Failed to set created timestamp: {}", e))?;

            // Link the new key to the service
            let service = Individual::new(&service_iri);
            service
                .add_property(
                    conn,
                    "foundation:apiKey",
                    vec![Object::Iri(api_key_iri)],
                    "ai",
                )
                .map_err(|e| format!("Failed to link key to service: {}", e))?;

            Ok("saved".to_string())
        })
        .await?;

    super::log_backend("info", "API key saved successfully");

    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1775265802319
// @ac foundation:AcceptanceCriterion_1780780300254
pub async fn ai__delete_api_key(
    service_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write(move |conn| {
            if let Ok(Some(old_key_iri)) =
                owl::get_iri_property(conn, &service_iri, "foundation:apiKey")
            {
                Individual::retract(conn, &old_key_iri, "ai")
                    .map_err(|e| format!("Failed to retract credential: {}", e))?;
            }
            Individual::clear_property(conn, &service_iri, "foundation:apiKey", "ai")
                .map_err(|e| format!("Failed to clear apiKey link: {}", e))?;
            Ok(String::new())
        })
        .await?;

    super::log_backend("info", "API key deleted");
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__get_api_key(
    service_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<Option<String>, String> {
    executor
        .read(move |conn| {
            if let Ok(Some(api_key_iri)) =
                owl::get_iri_property(conn, &service_iri, "foundation:apiKey")
            {
                if let Ok(Some(value)) =
                    owl::get_literal_property(conn, &api_key_iri, "foundation:credentialValue")
                {
                    return Ok(Some(value));
                }
            }
            Ok(None)
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__initialize(
    app: AppHandle,
    _executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    if !AI_RECOVERY_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .request()
    {
        return Ok(());
    }
    let app_for_recovery = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut guard = RecoveryWorkerGuard { armed: true };
        loop {
            {
                let mut requests = AI_RECOVERY_REQUESTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !requests.next() {
                    guard.armed = false;
                    break;
                }
            }
            let retention_gate = app_for_recovery
                .state::<super::setup::StartupRetentionGate>()
                .inner()
                .clone();
            retention_gate.wait().await;
            let executor_state = app_for_recovery.state::<DbExecutor>();
            let cancellation_state = app_for_recovery.state::<super::chat::AiCancellationState>();
            match super::chat::chat__recover_pending_tools(
                app_for_recovery.clone(),
                executor_state,
                cancellation_state,
            )
            .await
            {
                Ok(count) if count > 0 => {
                    super::log_backend(
                        "info",
                        &format!("[RECOVERY] Recovered {} pending tool execution(s)", count),
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    super::log_backend(
                        "warn",
                        &format!("[RECOVERY] Failed to check pending tools: {}", e),
                    );
                    app_for_recovery
                        .emit("ai-error", serde_json::json!({ "message": e }))
                        .ok();
                }
            }
        }
    });

    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__chatgpt_start_auth(
    app: AppHandle,
    auth_state: State<'_, crate::ai::chatgpt_auth::ChatGptAuthState>,
) -> Result<serde_json::Value, String> {
    let result =
        crate::ai::chatgpt_auth::start_auth(app.clone(), auth_state.inner().clone()).await?;
    let reused = result["reused"].as_bool().unwrap_or(false);
    let authorization_url = result["authorizationUrl"].as_str();
    if !reused {
        let authorization_url = authorization_url
            .ok_or_else(|| "ChatGPT sign-in did not provide an authorization URL".to_string())?;
        if let Err(error) = app.opener().open_url(authorization_url, None::<&str>) {
            if let Some(session_id) = result["authSessionId"].as_str() {
                if let Some(session) = auth_state.inner().fail_session(
                    session_id,
                    "browser_open",
                    "Unable to open the ChatGPT sign-in page. Open the authorization page again."
                        .to_string(),
                ).await {
                    let _ = app.emit("chatgpt-auth-status", session);
                }
            }
            crate::commands::log_backend(
                "error",
                &format!(
                    "[CHATGPT_AUTH] authSessionId={} stage=browser_open outcome=error kind={}",
                    result["authSessionId"].as_str().unwrap_or("unknown"),
                    std::any::type_name_of_val(&error)
                ),
            );
            return Err("Unable to open the ChatGPT sign-in page".to_string());
        }
    }
    Ok(serde_json::json!({
        "authSessionId": result["authSessionId"],
        "status": result["status"],
    }))
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__chatgpt_cancel_auth(
    app: AppHandle,
    authSessionId: String,
    auth_state: State<'_, crate::ai::chatgpt_auth::ChatGptAuthState>,
) -> Result<(), String> {
    if let Some(session) = auth_state.inner().cancel_session(&authSessionId).await? {
        let _ = app.emit("chatgpt-auth-status", session);
    }
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__chatgpt_get_connection_status(
    app: AppHandle,
    authSessionId: Option<String>,
    auth_state: State<'_, crate::ai::chatgpt_auth::ChatGptAuthState>,
) -> Result<serde_json::Value, String> {
    let stored_status =
        crate::ai::chatgpt_auth::connection_status(app.state::<DbExecutor>().inner()).await?;
    if stored_status.status == "connected" {
        let mut value = serde_json::to_value(stored_status)
            .map_err(|error| format!("Unable to serialize ChatGPT connection status: {error}"))?;
        if let Some(session) = auth_state.inner().get_active_or_connected_session() {
            if session.status == "connected" {
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "authSessionId".to_string(),
                        serde_json::json!(session.auth_session_id),
                    );
                    object.insert("stage".to_string(), serde_json::json!(session.stage));
                }
            }
        }
        auth_state.inner().cancel_active_session().await;
        return Ok(value);
    }
    let session = authSessionId
        .as_deref()
        .and_then(|session_id| auth_state.inner().get_session(session_id))
        .or_else(|| auth_state.inner().get_active_session());
    if let Some(session) = session {
        if session.status != "connected" {
            return Ok(serde_json::json!({
                "status": session.status,
                "stage": session.stage,
                "email": session.email,
                "planUsageEnabled": false,
                "expiresAt": null,
                "usage": null,
                "showWelcomeConfirmation": false,
                "error": session.error,
                "authSessionId": session.auth_session_id,
            }));
        }
        let mut status = serde_json::to_value(stored_status)
            .map_err(|error| format!("Unable to serialize ChatGPT connection status: {error}"))?;
        if let Some(object) = status.as_object_mut() {
            object.insert(
                "authSessionId".to_string(),
                serde_json::json!(session.auth_session_id),
            );
            object.insert("stage".to_string(), serde_json::json!(session.stage));
        }
        return Ok(status);
    }
    let status =
        crate::ai::chatgpt_auth::connection_status(app.state::<DbExecutor>().inner()).await?;
    serde_json::to_value(status)
        .map_err(|error| format!("Unable to serialize ChatGPT connection status: {error}"))
}

#[tauri::command]
pub async fn ai__chatgpt_acknowledge_plan_use(
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    crate::ai::chatgpt_auth::acknowledge_plan_usage(executor.inner()).await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__chatgpt_get_reasoning_effort(
    serviceIri: String, modelIri: String, executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    executor.read(move |conn| {
        validate_openai_model_catalog_service(conn, &serviceIri)?;
        crate::ai::openai_effort::read(conn, &serviceIri, &modelIri)
    }).await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__chatgpt_set_reasoning_effort(
    serviceIri: String, modelIri: String, effort: String, executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    let saved = executor.write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
        validate_openai_model_catalog_service(conn, &serviceIri)?;
        let settings = crate::ai::openai_effort::save(conn, &serviceIri, &modelIri, &effort)?;
        serde_json::to_string(&settings).map_err(|e| e.to_string())
    }).await?;
    serde_json::from_str(&saved).map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn ai__chatgpt_list_models(
    serviceIri: String,
    executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    let models = crate::ai::chatgpt_auth::list_models(executor.inner()).await?;
    let result = executor
        .write(move |conn| {
            validate_openai_model_catalog_service(conn, &serviceIri)?;

            let mut items = Vec::with_capacity(models.len());
            for model in models {
                let mut hasher = sha2::Sha256::new();
                use sha2::Digest;
                hasher.update(serviceIri.as_bytes());
                hasher.update([0]);
                hasher.update(model.id.as_bytes());
                let hash = hasher.finalize();
                let hash_hex = hash
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                let model_iri = format!("foundation:AIModel_OpenAI_{}", &hash_hex[..24]);
                if Individual::get(conn, &model_iri)
                    .map_err(|error| format!("Unable to inspect model '{}': {error}", model.id))?
                    .is_none()
                {
                    let individual = Individual::new(&model_iri);
                    individual
                        .assert(
                            conn,
                            "foundation:AIModel",
                            &model.name,
                            "psychology_alt",
                            "ai",
                        )
                        .map_err(|error| format!("Unable to add model '{}': {error}", model.id))?;
                    individual
                        .add_property(
                            conn,
                            "foundation:hasStatus",
                            vec![Object::Iri("foundation:Completed".to_string())],
                            "ai",
                        )
                        .map_err(|error| {
                            format!("Unable to set model status '{}': {error}", model.id)
                        })?;
                    individual
                        .add_property(
                            conn,
                            "foundation:modelIdentifier",
                            vec![Object::Literal {
                                value: model.id.clone(),
                                datatype: Some("xsd:string".to_string()),
                                language: None,
                            }],
                            "ai",
                        )
                        .map_err(|error| {
                            format!("Unable to set model identifier '{}': {error}", model.id)
                        })?;
                    individual
                        .add_property(
                            conn,
                            "foundation:offeredBy",
                            vec![Object::Iri(serviceIri.clone())],
                            "ai",
                        )
                        .map_err(|error| format!("Unable to link model '{}': {error}", model.id))?;
                    individual
                        .add_property(
                            conn,
                            "rdfs:comment",
                            vec![Object::Literal {
                                value: format!(
                                    "Model supplied by OpenAI. Publisher: {}",
                                    model.owned_by
                                ),
                                datatype: Some("xsd:string".to_string()),
                                language: None,
                            }],
                            "ai",
                        )
                        .map_err(|error| {
                            format!("Unable to describe model '{}': {error}", model.id)
                        })?;
                }
                items.push(serde_json::json!({
                    "iri": model_iri,
                    "label": model.name,
                    "modelIdentifier": model.id,
                    "ownedBy": model.owned_by,
                }));
            }
            serde_json::to_string(&serde_json::json!({ "models": items }))
                .map_err(|error| format!("Unable to serialize ChatGPT models: {error}"))
        })
        .await?;
    serde_json::from_str(&result)
        .map_err(|error| format!("Unable to parse ChatGPT models: {error}"))
}

#[tauri::command]
pub async fn ai__chatgpt_disconnect(executor: State<'_, DbExecutor>) -> Result<(), String> {
    crate::ai::chatgpt_auth::disconnect(executor.inner()).await
}

// @solution foundation:Solution_1798564647382
#[tauri::command]
#[allow(non_snake_case)]
pub(crate) async fn ai__context_limits(
    service_iri: String, model_iri: String, executor: State<'_, DbExecutor>,
) -> Result<crate::ai::context_budget::profile::Profile, String> {
    executor.read(move |conn| {
        super::validate_setup_ai_model(conn, &model_iri, &service_iri)?;
        crate::ai::context_budget::profile::profile(conn, &service_iri, &model_iri)
    }).await
}

#[tauri::command]
#[allow(non_snake_case)]
pub(crate) async fn ai__save_context_limits(
    service_iri: String, model_iri: String, route: String,
    limits: crate::ai::context_budget::profile::Limits, executor: State<'_, DbExecutor>,
) -> Result<crate::ai::context_budget::profile::Profile, String> {
    let saved = executor.write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
        let settings = crate::ai::context_budget::profile::save(conn, &service_iri, &model_iri, &route, limits)?;
        serde_json::to_string(&settings).map_err(|e| e.to_string())
    }).await?;
    serde_json::from_str(&saved).map_err(|e| e.to_string())
}
