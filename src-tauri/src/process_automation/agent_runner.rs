use crate::ai::AiProvider;
use crate::owl::{get_iri_property, get_literal_property, DbExecutor, Individual};
use std::path::PathBuf;

type Result<T> = std::result::Result<T, String>;

const DEFAULT_TIMEOUT_SECS: u64 = 180;
#[cfg(test)]
pub(crate) static TEST_RESOLUTION_BARRIER: std::sync::Mutex<
    Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
> = std::sync::Mutex::new(None);

pub struct AgentConfig {
    pub provider: AiProvider,
    pub tool_scope: crate::ai::tool_scope::Scope,
    pub model_identifier: String,
    pub system_prompt: String,
    pub max_input_tokens: usize,
    pub(crate) budget: crate::ai::context_budget::Budget,
}

/// Resolves a fully configured AiProvider for the given agent IRI,
/// falling back to the configured service/model when the agent has none.
pub async fn resolve_agent_config(executor: &DbExecutor, agent_iri: &str) -> Result<AgentConfig> {
    resolve_agent_config_inner(executor, agent_iri, false, None, None).await
}

pub(crate) async fn resolve_task_agent_config(
    executor: &DbExecutor,
    agent_iri: &str,
    requested_reserve: Option<u32>,
    local_model_path: impl Fn(&str) -> Result<PathBuf> + Sync,
) -> Result<AgentConfig> {
    resolve_agent_config_inner(executor, agent_iri, false, Some(&local_model_path), requested_reserve).await
}

#[cfg(test)]
mod task_provider_tests {
    use super::*;
    use crate::eavto::{store, Object, Triple};

    #[tokio::test]
    async fn specialist_task_inherits_local_model_without_a_credential() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("task-provider.sqlite");
        let mut conn = crate::owl::initialize_db(&path).unwrap();
        let iri = |s, p, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let literal = |s, p, value: &str| Triple::new(s, p, Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        });
        store::assert_triples(&mut conn, &[
            iri("test:designer", "rdf:type", "foundation:SoftwareAgent"),
            iri("test:service-setting", "rdf:type", "foundation:SoftwareSetting"),
            literal("test:service-setting", "foundation:settingKey", "aiService"),
            literal("test:service-setting", "foundation:settingValue", "test:local-service"),
            iri("test:local-service", "rdf:type", "foundation:AIAPIService"),
            iri("test:local-service", "foundation:configuredModel", "test:model"),
            iri("test:model", "rdf:type", "foundation:AIModel"),
            literal("test:model", "foundation:modelIdentifier", "test-local.gguf"),
        ], "test").unwrap();
        let executor = DbExecutor::new(conn, path);
        let config = resolve_task_agent_config(&executor, "test:designer", None, |identifier| {
            assert_eq!(identifier, "test-local.gguf");
            Ok(dir.path().join(identifier))
        }).await.unwrap();
        assert!(matches!(config.provider, AiProvider::Local(_)));
        assert!(config.tool_scope.allows("replace_property_values"));
    }


    #[tokio::test]
    async fn context_budget_delegation_checks_reserve_before_provider_authentication() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("delegated-reserve.sqlite");
        let mut conn = crate::owl::initialize_db(&path).unwrap();
        let iri = |s, p, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let literal = |s, p, value: &str| Triple::new(s, p, Object::Literal {
            value: value.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        });
        store::assert_triples(&mut conn, &[
            iri("test:agent", "rdf:type", "foundation:SoftwareAgent"),
            iri("test:agent", "foundation:usesService", "test:service"),
            iri("test:service", "rdf:type", "foundation:AIAPIService"),
            iri("test:service", "foundation:configuredModel", "test:model"),
            literal("test:service", "foundation:aiAuthenticationMode", "chatgpt_plan"),
            literal("test:service", "foundation:apiBaseUrl", "https://api.openai.com/v1"),
            iri("test:model", "rdf:type", "foundation:AIModel"),
            literal("test:model", "foundation:modelIdentifier", "fixture-luna"),
            Triple::new("test:model", "foundation:modelMaxOutputTokens", Object::Integer(128_000)),
        ], "test").unwrap();
        let executor = DbExecutor::new(conn, path);
        let error = resolve_task_agent_config(&executor, "test:agent", Some(128_001), |_| {
            unreachable!("the fixture declares a remote service")
        }).await.err().expect("the controlled request must be rejected");
        assert!(error.contains("reserva de saída"), "{error}");
    }
}

/// Resolves the same configured provider as `resolve_agent_config`, but without
/// applying the normal per-request deadline. Use only for durable background
/// ingestion, where a healthy long-running model response must not be cut off by
/// an arbitrary timeout.
pub async fn resolve_agent_config_without_request_deadline(
    executor: &DbExecutor,
    agent_iri: &str,
) -> Result<AgentConfig> {
    resolve_agent_config_inner(executor, agent_iri, true, None, None).await
}

async fn resolve_agent_config_inner(
    executor: &DbExecutor,
    agent_iri: &str,
    without_request_deadline: bool,
    local_model_path: Option<&(dyn Fn(&str) -> Result<PathBuf> + Sync)>,
    requested_reserve: Option<u32>,
) -> Result<AgentConfig> {
    // @story foundation:UserStory_1774329094232
    // @ac foundation:AcceptanceCriterion_1780779687213
    // @ac foundation:AcceptanceCriterion_1780779687291
    // @ac foundation:AcceptanceCriterion_1780779687448
    // @ac foundation:AcceptanceCriterion_1780779687576
    let agent_iri = agent_iri.to_string();
    let can_run_local = local_model_path.is_some();
    let (
        mut api_key,
        authentication_mode,
        model_identifier,
        base_url,
        fallback_models,
        timeout_secs,
        system_prompt,
        max_input_tokens,
        budget,
        tool_scope,
        reasoning_effort,
    ) = executor
        .read(move |conn| {
            #[cfg(test)]
            if let Some((entered, release)) = TEST_RESOLUTION_BARRIER.lock().unwrap().take() {
                entered.send(()).unwrap();
                release.recv().unwrap();
            }
            let service_iri = get_iri_property(conn, &agent_iri, "foundation:usesService")
                .map_err(|e| e.to_string())?
                .or_else(|| {
                    crate::commands::chat::settings::get_ai_service_iri(conn)
                        .ok()
                        .flatten()
                })
                .ok_or_else(|| {
                    format!(
                        "No AI service configured for agent {} and no global default",
                        agent_iri
                    )
                })?;

            let authentication_mode =
                get_literal_property(conn, &service_iri, "foundation:aiAuthenticationMode")
                    .unwrap_or_default()
                    .unwrap_or_else(|| "api_key".to_string());
            let base_url = get_literal_property(conn, &service_iri, "foundation:apiBaseUrl")
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let api_key = if authentication_mode == "chatgpt_plan"
                || (can_run_local && base_url.trim().is_empty())
            {
                String::new()
            } else {
                let api_key_iri = get_iri_property(conn, &service_iri, "foundation:apiKey")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "API key not configured".to_string())?;
                get_literal_property(conn, &api_key_iri, "foundation:credentialValue")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "API key has no value".to_string())?
            };

            let model_iri = get_iri_property(conn, &agent_iri, "foundation:usesModel")
                .map_err(|e| e.to_string())?
                .or(crate::commands::get_setup_ai_model_for_service(
                    conn,
                    &service_iri,
                )?)
                .ok_or_else(|| {
                    format!(
                        "No AI model configured for agent {} and service {}",
                        agent_iri, service_iri
                    )
                })?;

            let model_identifier =
                get_literal_property(conn, &model_iri, "foundation:modelIdentifier")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("Model {} has no modelIdentifier", model_iri))?;

            let agent = Individual::get(conn, &agent_iri)
                .map_err(|error| format!("Failed to read agent context preference: {error}"))?
                .ok_or_else(|| format!("Agent {} not found", agent_iri))?;
            let preference = agent.properties.iter()
                .find(|(property, _)| property == "foundation:maxInputTokensPreference")
                .and_then(|(_, value)| match value {
                    crate::owl::Object::Integer(value) => usize::try_from(*value).ok(),
                    crate::owl::Object::Literal { value, .. } => value.parse().ok(),
                    _ => None,
                }).filter(|&n| n > 0);
            let limits = crate::ai::context_budget::profile::profile(conn, &service_iri, &model_iri)?.effective();
            let budget = crate::ai::context_budget::Budget { limits, preference };
            let max_input_tokens = preference.into_iter().chain(limits.input.map(|n|n as usize)).min().unwrap_or(180_000);

            let fallback_models: Vec<String> =
                get_literal_property(conn, &service_iri, "foundation:fallbackModelIdentifiers")
                    .unwrap_or_default()
                    .and_then(|json| serde_json::from_str(&json).ok())
                    .unwrap_or_default();

            let timeout_secs = get_literal_property(conn, &agent_iri, "foundation:requestTimeout")
                .ok()
                .flatten()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(DEFAULT_TIMEOUT_SECS);

            let agent_base_prompt = Individual::get(conn, &agent_iri)
                .ok()
                .flatten()
                .and_then(|ind| {
                    ind.properties
                        .iter()
                        .find(|(k, _)| k == "foundation:basePrompt")
                        .and_then(|(_, v)| v.as_literal())
                })
                .unwrap_or_default();

            let base_system_prompt = crate::commands::chat::settings::load_base_system_prompt(conn);
            let system_prompt = if agent_base_prompt.is_empty() {
                base_system_prompt
            } else {
                format!("{}\n\n{}", base_system_prompt, agent_base_prompt)
            };

            let tool_scope = crate::ai::tool_scope::load_scope(conn, &agent_iri)?;
            let reasoning_effort = crate::ai::openai_effort::resolve(
                conn, &service_iri, &model_iri, &model_identifier, &base_url,
            )?;
            Ok((
                api_key,
                authentication_mode,
                model_identifier,
                base_url,
                fallback_models,
                timeout_secs,
                system_prompt,
                max_input_tokens,
                budget,
                tool_scope,
                reasoning_effort,
            ))
        })
        .await?;
    if let Some(resolve) = local_model_path.filter(|_| base_url.trim().is_empty()) {
        let model_path = resolve(&model_identifier)?;
        return Ok(AgentConfig {
            provider: AiProvider::Local(crate::ai::local::LocalProvider::new(
                model_path.to_string_lossy().into_owned(),
            )),
            tool_scope,
            model_identifier,
            system_prompt,
            max_input_tokens,
            budget,
        });
    }
    if let Some(reserve) = requested_reserve {
        budget.input(reserve)?;
    }
    if authentication_mode == "chatgpt_plan" {
        api_key = crate::ai::chatgpt_auth::access_token(executor).await?;
    }
    let provider = if without_request_deadline {
        build_provider_without_request_deadline(
            &api_key,
            &model_identifier,
            &base_url,
            &fallback_models,
        )
    } else {
        build_provider(
            &api_key,
            &model_identifier,
            &base_url,
            &fallback_models,
            timeout_secs,
        )
    };
    let provider = match provider {
        AiProvider::OpenAIResponses(p) => AiProvider::OpenAIResponses(p.with_effort(reasoning_effort)),
        provider => provider,
    };
    Ok(AgentConfig {
        provider,
        tool_scope,
        model_identifier,
        system_prompt,
        max_input_tokens,
        budget,
    })
}

fn build_provider_without_request_deadline(
    api_key: &str,
    model_identifier: &str,
    base_url: &str,
    fallback_models: &[String],
) -> AiProvider {
    if base_url.contains("openai.com") {
        AiProvider::OpenAIResponses(
            crate::ai::openai_responses::OpenAIResponsesProvider::new_without_request_deadline(
                api_key.to_string(),
                model_identifier.to_string(),
            ),
        )
    } else if base_url.contains("openrouter.ai") {
        AiProvider::OpenRouter(
            crate::ai::providers::OpenRouterProvider::with_model_without_request_deadline(
                api_key.to_string(),
                base_url.to_string(),
                model_identifier.to_string(),
                fallback_models.to_vec(),
            ),
        )
    } else {
        AiProvider::Claude(
            crate::ai::providers::ClaudeProvider::with_model_without_request_deadline(
                api_key.to_string(),
                model_identifier.to_string(),
            ),
        )
    }
}

fn build_provider(
    api_key: &str,
    model_identifier: &str,
    base_url: &str,
    fallback_models: &[String],
    timeout_secs: u64,
) -> AiProvider {
    // @story foundation:UserStory_1779386702222
    // @ac foundation:AcceptanceCriterion_1780781584916
    // @ac foundation:AcceptanceCriterion_1780781584970
    // @ac foundation:AcceptanceCriterion_1780781585025
    // @ac foundation:AcceptanceCriterion_1780781585074
    if base_url.contains("openai.com") {
        AiProvider::OpenAIResponses(crate::ai::openai_responses::OpenAIResponsesProvider::new(
            api_key.to_string(),
            model_identifier.to_string(),
            timeout_secs,
        ))
    } else if base_url.contains("openrouter.ai") {
        AiProvider::OpenRouter(crate::ai::providers::OpenRouterProvider::with_model(
            api_key.to_string(),
            base_url.to_string(),
            model_identifier.to_string(),
            fallback_models.to_vec(),
            timeout_secs,
        ))
    } else {
        AiProvider::Claude(crate::ai::providers::ClaudeProvider::with_model(
            api_key.to_string(),
            model_identifier.to_string(),
            timeout_secs,
        ))
    }
}
