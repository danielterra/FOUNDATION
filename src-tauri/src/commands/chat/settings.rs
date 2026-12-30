use crate::owl::{Connection, DbExecutor, Individual, Object};

const DEFAULT_TIMEOUT_SECS: u64 = 900;

pub struct AgentConfig {
    pub agent_iri: String,
    pub tool_scope: crate::ai::tool_scope::Scope,
    pub local_profile: Option<std::path::PathBuf>,
    pub api_key: String,
    pub authentication_mode: String,
    pub is_local: bool,
    pub base_url: String,
    pub fallback_models: Vec<String>,
    pub model_identifier: String,
    pub reasoning_effort: Option<String>,
    pub base_system_prompt: String,
    pub system_prompt: String,
    pub(crate) budget: crate::ai::context_budget::Budget,
    pub max_output_tokens: u32,
    pub supports_web_tools: bool,
    pub timeout_secs: u64,
}

pub fn load_agent_config(
    conn: &Connection,
    conversation_iri: &str,
    app: &tauri::AppHandle,
) -> Result<AgentConfig, String> {
    let config_started = std::time::Instant::now();
    let agent_iri = crate::owl::get_iri_property(conn, conversation_iri, "foundation:handledBy")
        .map_err(|e| format!("Failed to get agent for conversation: {}", e))?
        .ok_or_else(|| format!("Conversation {} has no handledBy agent", conversation_iri))?;

    let service_iri = crate::owl::get_iri_property(conn, &agent_iri, "foundation:usesService")
        .map_err(|e| format!("Failed to get service for agent: {}", e))?
        .or_else(|| get_ai_service_iri(conn).ok().flatten())
        .ok_or_else(|| {
            format!(
                "Agent {} has no usesService and no default service configured.",
                agent_iri
            )
        })?;

    let authentication_mode =
        crate::owl::get_literal_property(conn, &service_iri, "foundation:aiAuthenticationMode")
            .map_err(|error| format!("Failed to get AI authentication mode: {error}"))?
            .unwrap_or_else(|| "api_key".to_string());

    let base_url = crate::owl::get_literal_property(conn, &service_iri, "foundation:apiBaseUrl")
        .unwrap_or_default()
        .unwrap_or_default();
    let is_local = base_url.trim().is_empty();

    let api_key = if authentication_mode == "chatgpt_plan" {
        String::new()
    } else {
        match crate::owl::get_iri_property(conn, &service_iri, "foundation:apiKey")
            .map_err(|e| format!("Failed to get apiKey from service: {}", e))?
        {
            Some(api_key_iri) => {
                let key = crate::owl::get_literal_property(
                    conn,
                    &api_key_iri,
                    "foundation:credentialValue",
                )
                .map_err(|e| format!("Failed to get credentialValue: {}", e))?
                .ok_or_else(|| {
                    "API key has no value. Please reconfigure your API key.".to_string()
                })?;
                key
            }
            None if is_local => String::new(),
            None => return Err("The selected AI service requires an API key".to_string()),
        }
    };

    let fallback_models: Vec<String> =
        crate::owl::get_literal_property(conn, &service_iri, "foundation:fallbackModelIdentifiers")
            .unwrap_or_default()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();

    let model_iri = crate::owl::get_iri_property(conn, &agent_iri, "foundation:usesModel")
        .map_err(|e| format!("Failed to get model for agent: {}", e))?
        .or(crate::commands::get_setup_ai_model_for_service(
            conn,
            &service_iri,
        )?)
        .ok_or_else(|| {
            format!(
                "Agent {} has no usesModel and service {} has no configured model.",
                agent_iri, service_iri
            )
        })?;

    crate::commands::validate_setup_ai_model(conn, &model_iri, &service_iri)?;
    crate::commands::validate_setup_ai_service_runtime(conn, &service_iri, &model_iri, app)?;

    let model_identifier =
        crate::owl::get_literal_property(conn, &model_iri, "foundation:modelIdentifier")
            .map_err(|e| format!("Failed to get modelIdentifier: {}", e))?
            .ok_or_else(|| format!("Model {} has no modelIdentifier", model_iri))?;

    let snapshot_tx = crate::owl::current_snapshot_tx(conn)
        .map_err(|e| format!("Failed to capture agent configuration snapshot: {e}"))?;
    if !Individual::exists(conn, &agent_iri).map_err(|e| format!("Failed to get agent: {}", e))? {
        return Err(format!("Agent {} not found", agent_iri));
    }
    let agent_value = |property| {
        Individual::first_property_value_as_of(conn, &agent_iri, property, snapshot_tx)
            .map_err(|e| format!("Failed to read agent property {property}: {e}"))
    };

    let system_prompt = agent_value("foundation:basePrompt")?
        .and_then(|v| v.as_literal())
        .unwrap_or_default();

    let max_output_tokens = agent_value("foundation:maxOutputTokens")?.and_then(|v| {
        if let Object::Integer(n) = v {
            u32::try_from(n).ok().filter(|&n| n > 0)
        } else {
            None
        }
    });

    if !Individual::exists(conn, &model_iri).map_err(|e| format!("Failed to get model: {}", e))? {
        return Err(format!("Model {} not found", model_iri));
    }
    let preference = agent_value("foundation:maxInputTokensPreference")?.and_then(|v| match v {
        Object::Integer(n) => usize::try_from(n).ok(),
        Object::Literal { value, .. } => value.parse().ok(),
        _ => None,
    }).filter(|&n| n > 0);
    let limits = crate::ai::context_budget::profile::profile(conn, &service_iri, &model_iri)?.effective();
    let budget = crate::ai::context_budget::Budget { limits, preference };
    let max_output_tokens = max_output_tokens.unwrap_or_else(|| {
        let default = crate::commands::chat::MAX_OUTPUT_TOKENS;
        default.min(limits.output.unwrap_or(default))
    });
    let max_output_tokens = if is_local {
        max_output_tokens.min(crate::ai::local::LOCAL_MAX_OUTPUT_TOKENS)
    } else { max_output_tokens };
    budget.input(max_output_tokens)?;

    let supports_web_tools = crate::owl::entity_predicate_values_as_of(
        conn,
        &model_iri,
        "foundation:modelCapability",
        snapshot_tx,
    )
    .map_err(|e| format!("Failed to read model capabilities: {e}"))?
    .iter()
    .take(5)
    .any(|triple| matches!(&triple.object, Object::Literal { value, .. } if value == "web_tools"));

    let timeout_secs = Individual::get(conn, "foundation:DefaultAPIRequestTimeoutSetting")
        .ok()
        .flatten()
        .and_then(|s| {
            s.properties
                .iter()
                .find(|(k, _)| k == "foundation:settingValue")
                .and_then(|(_, v)| v.as_literal())
                .and_then(|v| v.parse::<u64>().ok())
        })
        .unwrap_or(DEFAULT_TIMEOUT_SECS);

    let base_system_prompt = load_base_system_prompt(conn);

    crate::commands::log_backend(
        "info",
        &format!(
            "[CHAT_CONFIG_READ] conversation={} elapsed_ms={}",
            conversation_iri,
            config_started.elapsed().as_millis()
        ),
    );
    let local_profile = if is_local {
        conn.path()
            .filter(|path| !path.is_empty())
            .and_then(|path| std::fs::canonicalize(path).ok())
    } else {
        None
    };
    let tool_scope = crate::ai::tool_scope::load_scope(conn, &agent_iri)?;
    Ok(AgentConfig {
        agent_iri,
        tool_scope,
        local_profile,
        api_key,
        authentication_mode,
        is_local,
        reasoning_effort: crate::ai::openai_effort::resolve(
            conn, &service_iri, &model_iri, &model_identifier, &base_url,
        )?,
        base_url,
        fallback_models,
        model_identifier,
        base_system_prompt,
        system_prompt,
        max_output_tokens,
        budget,
        supports_web_tools,
        timeout_secs,
    })
}

/// Get max input tokens with fallback logic:
/// 1. Check DefaultMaxInputTokensSetting (user updates this setting, not creates new one)
/// 2. Fall back to AIModel's maxInputTokens
pub async fn get_max_input_tokens(executor: &DbExecutor) -> Result<usize, String> {
    executor
        .read(|conn| {
            if let Ok(Some(setting)) =
                Individual::get(conn, "foundation:DefaultMaxInputTokensSetting")
            {
                if let Some(Object::Literal { value, .. }) = setting
                    .properties
                    .iter()
                    .find(|(k, _)| k == "foundation:settingValue")
                    .map(|(_, v)| v)
                {
                    if let Ok(tokens) = value.parse::<usize>() {
                        return Ok(tokens);
                    }
                }
            }

            let model_iri = get_ai_model_iri(conn)?;

            if let Some(iri) = model_iri {
                let model = Individual::get(conn, &iri)
                    .map_err(|e| format!("Failed to get AI model: {}", e))?
                    .ok_or_else(|| format!("Failed to get AI model: IRI not found"))?;

                if let Some(Object::Integer(max_tokens)) = model
                    .properties
                    .iter()
                    .find(|(k, _)| k == "foundation:maxInputTokens")
                    .map(|(_, v)| v)
                {
                    return Ok(*max_tokens as usize);
                }
            }

            Err(concat!(
                "Failed to get max input tokens: DefaultMaxInputTokensSetting not found",
                " and no AI model configured",
            )
            .to_string())
        })
        .await
}

/// Get AI model IRI with fallback logic:
/// Check DefaultAIModelSetting (user updates this setting, not creates new one)
pub fn get_ai_model_iri(conn: &Connection) -> Result<Option<String>, String> {
    if let Ok(Some(setting)) = Individual::get(conn, "foundation:DefaultAIModelSetting") {
        if let Some(Object::Literal { value, .. }) = setting
            .properties
            .iter()
            .find(|(k, _)| k == "foundation:settingValue")
            .map(|(_, v)| v)
        {
            return Ok(Some(value.clone()));
        }
    }

    Ok(None)
}

pub fn load_base_system_prompt(conn: &Connection) -> String {
    Individual::get(conn, "foundation:DefaultSystemPromptSetting")
        .ok()
        .flatten()
        .and_then(|s| {
            s.properties
                .iter()
                .find(|(k, _)| k == "foundation:settingValue")
                .and_then(|(_, v)| v.as_literal())
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

/// Get AI service IRI from DefaultAIServiceSetting (searched by settingKey="aiService")
pub fn get_ai_service_iri(conn: &Connection) -> Result<Option<String>, String> {
    let setting_iris =
        crate::owl::find_entities_with_property(conn, "rdf:type", "foundation:SoftwareSetting")
            .map_err(|e| format!("Failed to query settings: {}", e))?;

    for iri in setting_iris {
        if let Ok(Some(setting)) = Individual::get(conn, &iri) {
            let key = setting
                .properties
                .iter()
                .find(|(k, _)| k == "foundation:settingKey")
                .and_then(|(_, v)| v.as_literal());
            if key.as_deref() == Some("aiService") {
                return Ok(setting
                    .properties
                    .iter()
                    .find(|(k, _)| k == "foundation:settingValue")
                    .and_then(|(_, v)| v.as_literal())
                    .map(|v| v.to_string()));
            }
        }
    }
    Ok(None)
}
