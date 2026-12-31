use tauri::{AppHandle, State};

use crate::owl::{self, Connection, DbExecutor, Individual, Object};

#[derive(Debug, Clone, PartialEq, Eq)]
enum SetupAIServiceReadiness {
    Ready,
    NeedsModel,
    NeedsCredentials,
    NeedsEndpoint,
    NeedsModelCatalogSync,
    SelectedModelUnavailable,
    NeedsLocalModel,
    AuthenticationError(String),
    UnsupportedRoute,
}

impl SetupAIServiceReadiness {
    fn status(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NeedsModel => "needs_model",
            Self::NeedsCredentials => "needs_credentials",
            Self::NeedsEndpoint => "needs_endpoint",
            Self::NeedsModelCatalogSync => "needs_model_catalog_sync",
            Self::SelectedModelUnavailable => "selected_model_unavailable",
            Self::NeedsLocalModel => "needs_local_model",
            Self::AuthenticationError(_) => "authentication_error",
            Self::UnsupportedRoute => "unsupported_route",
        }
    }

    fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    fn error(&self) -> Option<&str> {
        match self {
            Self::AuthenticationError(message) => Some(message),
            _ => None,
        }
    }
}

fn setup_ai_runtime_readiness_json(readiness: SetupAIServiceReadiness) -> serde_json::Value {
    serde_json::json!({
        "status": readiness.status(),
        "isReady": readiness.is_ready(),
        "error": readiness.error(),
    })
}

fn setup_ai_service_model_readiness(
    conn: &Connection,
    service: &Individual,
) -> Result<SetupAIServiceReadiness, String> {
    if get_setup_ai_model_for_service(conn, &service.iri)?.is_some() {
        Ok(SetupAIServiceReadiness::Ready)
    } else {
        Ok(SetupAIServiceReadiness::NeedsModel)
    }
}

fn setup_ai_service_base_url(service: &Individual) -> Option<String> {
    service
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:apiBaseUrl")
        .and_then(|(_, value)| value.as_literal())
        .filter(|url| !url.trim().is_empty())
}

fn has_setup_ai_service_base_url_property(service: &Individual) -> bool {
    service
        .properties
        .iter()
        .any(|(property, _)| property == "foundation:apiBaseUrl")
}

fn is_supported_setup_remote_route(base_url: &str) -> bool {
    let is_openai = url::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(|host| host == "api.openai.com"))
        .unwrap_or(false);
    base_url.contains("openrouter.ai") || base_url.contains("api.anthropic.com") || is_openai
}

fn has_setup_local_runtime_model(conn: &Connection, service: &Individual) -> Result<bool, String> {
    let model_iris =
        owl::find_entities_with_property(conn, "foundation:offeredBy", &service.iri)
            .map_err(|error| format!("Failed to inspect local AI service models: {}", error))?;
    for model_iri in model_iris {
        let Some(model) = Individual::get(conn, &model_iri).map_err(|error| {
            format!(
                "Failed to inspect local AI model '{}': {}",
                model_iri, error
            )
        })?
        else {
            continue;
        };
        let model_identifier = model
            .properties
            .iter()
            .find(|(property, _)| property == "foundation:modelIdentifier")
            .and_then(|(_, value)| value.as_literal());
        if model_identifier
            .as_deref()
            .is_some_and(|id| crate::ai::local::splash::backend(id).is_ok())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_setup_api_credentials(conn: &Connection, service: &Individual) -> Result<bool, String> {
    let Some(credential_iri) = service
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:apiKey")
        .and_then(|(_, value)| value.as_iri())
    else {
        return Ok(false);
    };
    let credential_value =
        owl::get_literal_property(conn, &credential_iri, "foundation:credentialValue")
            .map_err(|error| format!("Failed to load API key for '{}': {}", service.iri, error))?;
    Ok(credential_value.is_some_and(|value| !value.trim().is_empty()))
}

fn setup_ai_service_is_configured(conn: &Connection, service: &Individual) -> Result<bool, String> {
    if !has_setup_ai_service_base_url_property(service) {
        return Ok(true);
    }
    if setup_ai_service_base_url(service).is_none() {
        return Ok(false);
    }
    let authentication_mode = service
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:aiAuthenticationMode")
        .and_then(|(_, value)| value.as_literal())
        .ok_or_else(|| format!("AI service '{}' has no authentication mode", service.iri))?;
    match authentication_mode.as_str() {
        "chatgpt_plan" => {
            crate::ai::chatgpt_auth::service_has_plan_access_from_connection(conn, &service.iri)
        }
        "api_key" => has_setup_api_credentials(conn, service),
        _ => Err(format!(
            "AI service '{}' has unsupported authentication mode '{}'",
            service.iri, authentication_mode
        )),
    }
}

fn setup_ai_service_readiness(
    conn: &Connection,
    service: &Individual,
    local_model_installed: bool,
) -> Result<SetupAIServiceReadiness, String> {
    if has_setup_ai_service_base_url_property(service) {
        let Some(base_url) = setup_ai_service_base_url(service) else {
            return Ok(SetupAIServiceReadiness::NeedsEndpoint);
        };
        if !is_supported_setup_remote_route(&base_url) {
            return Ok(SetupAIServiceReadiness::UnsupportedRoute);
        }
        let Some(authentication_mode) = service
            .properties
            .iter()
            .find(|(property, _)| property == "foundation:aiAuthenticationMode")
            .and_then(|(_, value)| value.as_literal())
        else {
            return Ok(SetupAIServiceReadiness::AuthenticationError(
                "AI service has no authentication mode".to_string(),
            ));
        };
        if authentication_mode == "chatgpt_plan" {
            return match crate::ai::chatgpt_auth::service_has_plan_access_from_connection(
                conn,
                &service.iri,
            ) {
                Ok(true) => setup_ai_service_model_readiness(conn, service),
                Ok(false) => Ok(SetupAIServiceReadiness::NeedsCredentials),
                Err(error) => Ok(SetupAIServiceReadiness::AuthenticationError(error)),
            };
        }
        if authentication_mode != "api_key" {
            return Ok(SetupAIServiceReadiness::AuthenticationError(format!(
                "Unsupported AI authentication mode '{}'",
                authentication_mode
            )));
        }
        return if has_setup_api_credentials(conn, service)? {
            if is_openai_api_catalog_service(service)
                && !is_openai_model_catalog_current(conn, &service.iri)?
            {
                Ok(SetupAIServiceReadiness::NeedsModelCatalogSync)
            } else {
                if is_openai_api_catalog_service(service) {
                    if let Some(model_iri) = get_setup_ai_model_for_service(conn, &service.iri)? {
                        if owl::get_literal_property(conn, &model_iri, "foundation:isDeprecated")
                            .map_err(|error| {
                                format!("Unable to inspect selected model status: {error}")
                            })?
                            .as_deref()
                            == Some("true")
                        {
                            return Ok(SetupAIServiceReadiness::SelectedModelUnavailable);
                        }
                    }
                }
                setup_ai_service_model_readiness(conn, service)
            }
        } else {
            Ok(SetupAIServiceReadiness::NeedsCredentials)
        };
    }

    if has_setup_local_runtime_model(conn, service)? && local_model_installed {
        setup_ai_service_model_readiness(conn, service)
    } else {
        Ok(SetupAIServiceReadiness::NeedsLocalModel)
    }
}

fn is_openai_api_catalog_service(service: &Individual) -> bool {
    let is_api_key_route = service
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:aiAuthenticationMode")
        .and_then(|(_, value)| value.as_literal())
        .as_deref()
        .unwrap_or("api_key")
        == "api_key";
    is_api_key_route
        && service
            .properties
            .iter()
            .find(|(property, _)| property == "foundation:apiBaseUrl")
            .and_then(|(_, value)| value.as_literal())
            .and_then(|value| url::Url::parse(&value).ok())
            .is_some_and(|url| url.host_str() == Some("api.openai.com"))
}

fn is_openai_model_catalog_current(conn: &Connection, service_iri: &str) -> Result<bool, String> {
    Ok(
        owl::get_literal_property(conn, service_iri, "foundation:modelCatalogStatus")
            .map_err(|error| format!("Unable to read OpenAI model catalog state: {error}"))?
            .as_deref()
            == Some("current"),
    )
}

fn openai_catalog_freshness(service: &Individual) -> serde_json::Value {
    let property = |name: &str| {
        service
            .properties
            .iter()
            .find(|(predicate, _)| predicate == name)
            .map(|(_, value)| value)
    };
    let status = property("foundation:modelCatalogStatus")
        .and_then(Object::as_literal)
        .map(|status| match status.as_str() {
            "current" => "current",
            "syncing" => "syncing",
            _ => "stale",
        })
        .unwrap_or("stale");
    let datetime = |name: &str| match property(name) {
        Some(Object::DateTime(value)) => Some(value.clone()),
        _ => None,
    };
    let error = property("foundation:modelCatalogSyncError")
        .and_then(Object::as_literal)
        .map(|message| message.chars().take(500).collect::<String>());
    serde_json::json!({
        "status": status,
        "lastSuccessAt": datetime("foundation:modelCatalogLastSuccessAt"),
        "lastAttemptAt": datetime("foundation:modelCatalogLastAttemptAt"),
        "error": error,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupAIIntegrationMode {
    Chat,
    Mcp,
}

impl SetupAIIntegrationMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "chat" => Ok(Self::Chat),
            "mcp" => Ok(Self::Mcp),
            _ => Err(format!("Unsupported AI integration mode '{}'", value)),
        }
    }
}

pub fn validate_setup_ai_selection(
    conn: &Connection,
    mode: SetupAIIntegrationMode,
    service_iri: Option<&str>,
    model_iri: Option<&str>,
    app: &AppHandle,
) -> Result<(), String> {
    let identifier = model_iri
        .and_then(|iri| {
            owl::get_literal_property(conn, iri, "foundation:modelIdentifier")
                .ok()
                .flatten()
        })
        .unwrap_or_else(|| crate::commands::local_model::MODEL_IDENTIFIER.to_string());
    let availability = crate::commands::local_model::local_model_availability(app, &identifier)
        .unwrap_or(crate::commands::local_model::LocalModelAvailability::Missing);
    validate_setup_ai_selection_with_local_model(
        conn,
        mode,
        service_iri,
        model_iri,
        availability.is_ready(),
    )
    .map_err(|error| clarify_local_model_error(error, &availability))
}

fn validate_setup_ai_selection_with_local_model(
    conn: &Connection,
    mode: SetupAIIntegrationMode,
    service_iri: Option<&str>,
    model_iri: Option<&str>,
    local_model_installed: bool,
) -> Result<(), String> {
    match mode {
        SetupAIIntegrationMode::Chat => {
            let service_iri = service_iri
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| "Chat mode requires an explicit AI service".to_string())?;
            let model_iri = model_iri
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| "Chat mode requires an explicit AI model".to_string())?;
            validate_setup_ai_model(conn, model_iri, service_iri)?;
            validate_setup_ai_service_selection_with_local_model(
                conn,
                service_iri,
                local_model_installed,
            )
        }
        SetupAIIntegrationMode::Mcp => {
            if service_iri.is_some() || model_iri.is_some() {
                return Err("MCP mode must not include a Chat service or model".to_string());
            }
            Ok(())
        }
    }
}

fn resolve_setup_model_snapshot(
    offset: i64,
    requested_snapshot: Option<i64>,
    current_tx: i64,
) -> Result<i64, String> {
    if offset < 0 {
        return Err("Model page offset cannot be negative".to_string());
    }
    if offset > 0 && requested_snapshot.is_none() {
        return Err("A model catalog continuation requires its original snapshot_tx".to_string());
    }
    let snapshot = requested_snapshot.unwrap_or(current_tx);
    if snapshot < 0 {
        return Err("Model catalog snapshot_tx cannot be negative".to_string());
    }
    if snapshot > current_tx {
        return Err(format!(
            "Model catalog snapshot_tx {} is newer than the current database transaction {}",
            snapshot, current_tx
        ));
    }
    Ok(snapshot)
}

fn validate_setup_ai_service_credentials(
    conn: &Connection,
    service_iri: &str,
) -> Result<(), String> {
    let service = Individual::get(conn, service_iri)
        .map_err(|error| format!("Failed to load AI service '{}': {}", service_iri, error))?
        .ok_or_else(|| format!("AI service '{}' not found", service_iri))?;
    if !has_setup_ai_service_base_url_property(&service) {
        return Ok(());
    }
    if setup_ai_service_base_url(&service).is_none() {
        return Err(format!(
            "AI service '{}' has no configured API endpoint",
            service_iri
        ));
    }
    let authentication_mode = service
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:aiAuthenticationMode")
        .and_then(|(_, value)| value.as_literal())
        .ok_or_else(|| format!("AI service '{}' has no authentication mode", service_iri))?;
    if authentication_mode == "chatgpt_plan" {
        if crate::ai::chatgpt_auth::service_has_plan_access_from_connection(conn, service_iri)? {
            return Ok(());
        }
        return Err("A ChatGPT account with plan usage enabled must be connected".to_string());
    }
    if authentication_mode != "api_key" {
        return Err(format!(
            "AI service '{}' has unsupported authentication mode '{}'",
            service_iri, authentication_mode
        ));
    }
    if !has_setup_api_credentials(conn, &service)? {
        return Err(format!(
            "AI service '{}' requires a configured API key",
            service_iri
        ));
    }
    Ok(())
}

pub fn persist_setup_ai_mode(
    conn: &mut Connection,
    mode: SetupAIIntegrationMode,
) -> Result<(), String> {
    let setting_iris =
        owl::find_entities_with_property(conn, "rdf:type", "foundation:SoftwareSetting")
            .map_err(|error| format!("Failed to find setup mode settings: {}", error))?;
    let mut mode_setting = None;
    for iri in setting_iris {
        if let Some(setting) = Individual::get(conn, &iri)
            .map_err(|error| format!("Failed to load setting '{}': {}", iri, error))?
        {
            let key = setting
                .properties
                .iter()
                .find(|(property, _)| property == "foundation:settingKey")
                .and_then(|(_, value)| value.as_literal());
            if key.as_deref() == Some("aiIntegrationMode") {
                if mode_setting.replace(iri).is_some() {
                    return Err("Multiple AI integration mode settings exist".to_string());
                }
            }
        }
    }

    let setting_iri = match mode_setting {
        Some(iri) => iri,
        None => {
            let iri = format!(
                "foundation:AIIntegrationModeSetting_{}",
                chrono::Utc::now().timestamp_millis()
            );
            let setting = Individual::new(&iri);
            setting
                .assert(
                    conn,
                    "foundation:SoftwareSetting",
                    "AI Integration Mode",
                    "settings",
                    "setup",
                )
                .map_err(|error| {
                    format!("Failed to create AI integration mode setting: {}", error)
                })?;
            setting
                .add_property(
                    conn,
                    "foundation:settingKey",
                    vec![Object::Literal {
                        value: "aiIntegrationMode".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "setup",
                )
                .map_err(|error| format!("Failed to set AI integration mode key: {}", error))?;
            setting
                .add_property(
                    conn,
                    "foundation:origin",
                    vec![Object::Iri("foundation:ThisFoundationInstance".to_string())],
                    "setup",
                )
                .map_err(|error| format!("Failed to set AI integration mode origin: {}", error))?;
            iri
        }
    };

    let mode_value = match mode {
        SetupAIIntegrationMode::Chat => "chat",
        SetupAIIntegrationMode::Mcp => "mcp",
    };
    let setting = Individual::new(&setting_iri);
    setting
        .add_property(
            conn,
            "foundation:settingValue",
            vec![Object::Literal {
                value: mode_value.to_string(),
                datatype: Some("xsd:string".to_string()),
                language: None,
            }],
            "setup",
        )
        .map_err(|error| format!("Failed to save AI integration mode: {}", error))?;
    setting
        .add_property(
            conn,
            "foundation:hasStatus",
            vec![Object::Iri("foundation:Completed".to_string())],
            "setup",
        )
        .map_err(|error| format!("Failed to set AI integration mode status: {}", error))?;

    if mode == SetupAIIntegrationMode::Mcp {
        clear_setup_ai_service_setting(conn)?;
        clear_setup_ai_model_setting(conn)?;
    }
    Ok(())
}

pub fn persist_setup_ai_service(conn: &mut Connection, service_iri: &str) -> Result<(), String> {
    let setting_iris =
        owl::find_entities_with_property(conn, "rdf:type", "foundation:SoftwareSetting")
            .map_err(|error| format!("Failed to find AI service settings: {}", error))?;
    let mut setting_iri = None;
    for iri in setting_iris {
        let setting = Individual::get(conn, &iri)
            .map_err(|error| format!("Failed to load setting '{}': {}", iri, error))?;
        let key = setting
            .as_ref()
            .and_then(|item| {
                item.properties
                    .iter()
                    .find(|(p, _)| p == "foundation:settingKey")
            })
            .and_then(|(_, value)| value.as_literal());
        if key.as_deref() == Some("aiService") {
            if setting_iri.replace(iri).is_some() {
                return Err("Multiple AI service settings exist".to_string());
            }
        }
    }
    let setting_iri = setting_iri.ok_or_else(|| "AI service setting not found".to_string())?;
    owl::replace_all_property_literals(
        conn,
        &setting_iri,
        "foundation:settingValue",
        &[service_iri],
        "setup",
    )
    .map_err(|error| format!("Failed to persist selected AI service: {}", error))
}

pub fn get_setup_ai_mode(conn: &Connection) -> Result<Option<String>, String> {
    let setting_iris =
        owl::find_entities_with_property(conn, "rdf:type", "foundation:SoftwareSetting")
            .map_err(|error| format!("Failed to find AI integration mode: {}", error))?;
    let mut mode = None;
    for iri in setting_iris {
        let setting = Individual::get(conn, &iri)
            .map_err(|error| format!("Failed to load setting '{}': {}", iri, error))?;
        let Some(setting) = setting else {
            continue;
        };
        let key = setting
            .properties
            .iter()
            .find(|(property, _)| property == "foundation:settingKey")
            .and_then(|(_, value)| value.as_literal());
        if key.as_deref() == Some("aiIntegrationMode") {
            let value = setting
                .properties
                .iter()
                .find(|(property, _)| property == "foundation:settingValue")
                .and_then(|(_, value)| value.as_literal());
            if mode.replace(value.unwrap_or_default()).is_some() {
                return Err("Multiple AI integration mode settings exist".to_string());
            }
        }
    }
    Ok(mode)
}

fn clear_setup_ai_service_setting(conn: &mut Connection) -> Result<(), String> {
    let setting_iris =
        owl::find_entities_with_property(conn, "rdf:type", "foundation:SoftwareSetting")
            .map_err(|error| format!("Failed to find AI service settings: {}", error))?;
    for iri in setting_iris {
        let setting = Individual::get(conn, &iri)
            .map_err(|error| format!("Failed to load setting '{}': {}", iri, error))?;
        let key = setting
            .as_ref()
            .and_then(|item| {
                item.properties
                    .iter()
                    .find(|(p, _)| p == "foundation:settingKey")
            })
            .and_then(|(_, value)| value.as_literal());
        if key.as_deref() == Some("aiService") {
            owl::replace_all_property_literals(conn, &iri, "foundation:settingValue", &[], "setup")
                .map_err(|error| format!("Failed to clear AI service setting: {}", error))?;
        }
    }
    Ok(())
}

fn clear_setup_ai_model_setting(conn: &mut Connection) -> Result<(), String> {
    let setting = Individual::get(conn, "foundation:DefaultAIModelSetting")
        .map_err(|error| format!("Failed to load DefaultAIModelSetting: {}", error))?;
    if setting.is_some() {
        owl::replace_all_property_literals(
            conn,
            "foundation:DefaultAIModelSetting",
            "foundation:settingValue",
            &[],
            "setup",
        )
        .map_err(|error| format!("Failed to clear AI model setting: {}", error))?;
        owl::replace_all_property_iris(
            conn,
            "foundation:DefaultAIModelSetting",
            "foundation:appliedTo",
            &[],
            "setup",
        )
        .map_err(|error| format!("Failed to clear AI model service: {}", error))?;
    }
    Ok(())
}

pub fn validate_setup_ai_service_structure(
    conn: &Connection,
    service_iri: &str,
) -> Result<(), String> {
    if Individual::get(conn, service_iri)
        .map_err(|e| format!("Failed to load AI service '{}': {}", service_iri, e))?
        .is_none()
    {
        return Err(format!("AI service '{}' not found", service_iri));
    }
    let service_iris =
        owl::find_entities_with_property(conn, "rdf:type", "foundation:AIAPIService")
            .map_err(|e| format!("Failed to validate AI service '{}': {}", service_iri, e))?;
    if !service_iris.iter().any(|iri| iri == service_iri) {
        return Err(format!("Entity '{}' is not an AI API service", service_iri));
    }
    Ok(())
}

pub fn validate_setup_ai_service_runtime(
    conn: &Connection,
    service_iri: &str,
    model_iri: &str,
    app: &AppHandle,
) -> Result<(), String> {
    let identifier = owl::get_literal_property(conn, model_iri, "foundation:modelIdentifier")
        .map_err(|e| format!("Failed to load model identifier: {e}"))?
        .unwrap_or_default();
    let availability = crate::commands::local_model::local_model_availability(app, &identifier)
        .unwrap_or(crate::commands::local_model::LocalModelAvailability::Missing);
    validate_setup_ai_service_runtime_with_local_model(conn, service_iri, availability.is_ready())
        .map_err(|error| clarify_local_model_error(error, &availability))
}

fn clarify_local_model_error(
    error: String,
    availability: &crate::commands::local_model::LocalModelAvailability,
) -> String {
    const FILE_UNAVAILABLE: &str = "Local model file is unavailable";
    if !error.contains(FILE_UNAVAILABLE) {
        return error;
    }
    match availability {
        crate::commands::local_model::LocalModelAvailability::Missing =>
            "O arquivo do modelo local não foi encontrado. Baixe o modelo nas configurações.".into(),
        crate::commands::local_model::LocalModelAvailability::Incomplete { .. } =>
            "O arquivo do modelo local está incompleto ou inválido. Retome o download nas configurações.".into(),
        crate::commands::local_model::LocalModelAvailability::Ready { .. } => error,
    }
}

fn validate_setup_ai_service_runtime_with_local_model(
    conn: &Connection,
    service_iri: &str,
    local_model_installed: bool,
) -> Result<(), String> {
    validate_setup_ai_service_structure(conn, service_iri)?;
    let service = Individual::get(conn, service_iri)
        .map_err(|error| format!("Failed to load AI service '{}': {}", service_iri, error))?
        .ok_or_else(|| format!("AI service '{}' not found", service_iri))?;
    match setup_ai_service_readiness(conn, &service, local_model_installed)? {
        SetupAIServiceReadiness::Ready => Ok(()),
        SetupAIServiceReadiness::NeedsModel => Err(format!(
            "AI service '{}' has no selected model. Select a model in Settings before using this service.",
            service_iri
        )),
        SetupAIServiceReadiness::NeedsCredentials => {
            validate_setup_ai_service_credentials(conn, service_iri)
        }
        SetupAIServiceReadiness::NeedsModelCatalogSync => Err(format!(
            "OpenAI API model catalog for '{}' is stale. Refresh the model catalog before using this route.",
            service_iri
        )),
        SetupAIServiceReadiness::SelectedModelUnavailable => Err(format!(
            "The selected model for OpenAI API service '{}' is unavailable. Choose another model; the existing selection was preserved.",
            service_iri
        )),
        SetupAIServiceReadiness::AuthenticationError(error) => Err(format!(
            "Unable to verify authentication for AI service '{}': {}",
            service_iri, error
        )),
        SetupAIServiceReadiness::NeedsEndpoint => Err(format!(
            "AI service '{}' has no configured API endpoint",
            service_iri
        )),
        SetupAIServiceReadiness::NeedsLocalModel => {
            if has_setup_local_runtime_model(conn, &service)? {
                Err("Local model file is unavailable".into())
            } else {
                Err(format!("AI service '{}' has no configured local runtime model", service_iri))
            }
        },
        SetupAIServiceReadiness::UnsupportedRoute => Err(format!(
            "AI service '{}' has no configured runtime route",
            service_iri
        )),
    }
}

fn validate_setup_ai_service_selection_with_local_model(
    conn: &Connection,
    service_iri: &str,
    local_model_installed: bool,
) -> Result<(), String> {
    validate_setup_ai_service_structure(conn, service_iri)?;
    let service = Individual::get(conn, service_iri)
        .map_err(|error| format!("Failed to load AI service '{}': {}", service_iri, error))?
        .ok_or_else(|| format!("AI service '{}' not found", service_iri))?;
    match setup_ai_service_readiness(conn, &service, local_model_installed)? {
        SetupAIServiceReadiness::Ready | SetupAIServiceReadiness::NeedsModel => Ok(()),
        SetupAIServiceReadiness::NeedsCredentials => {
            validate_setup_ai_service_credentials(conn, service_iri)
        }
        SetupAIServiceReadiness::NeedsModelCatalogSync => Err(format!(
            "OpenAI API model catalog for '{}' is stale. Refresh the model catalog before selecting a model.",
            service_iri
        )),
        SetupAIServiceReadiness::SelectedModelUnavailable => Err(format!(
            "The selected model for OpenAI API service '{}' is unavailable. Choose another model; the existing selection was preserved.",
            service_iri
        )),
        SetupAIServiceReadiness::AuthenticationError(error) => Err(format!(
            "Unable to verify authentication for AI service '{}': {}",
            service_iri, error
        )),
        SetupAIServiceReadiness::NeedsEndpoint => Err(format!(
            "AI service '{}' has no configured API endpoint",
            service_iri
        )),
        SetupAIServiceReadiness::NeedsLocalModel => {
            if has_setup_local_runtime_model(conn, &service)? {
                Err("Local model file is unavailable".into())
            } else {
                Err(format!("AI service '{}' has no configured local runtime model", service_iri))
            }
        },
        SetupAIServiceReadiness::UnsupportedRoute => Err(format!(
            "AI service '{}' has no configured runtime route",
            service_iri
        )),
    }
}

// @ac foundation:AcceptanceCriterion_1798500192048
fn check_optional_package(
    conn: &Connection,
    service: &str,
    model: &str,
    ready: bool,
) -> Result<(), String> {
    let id = owl::get_literal_property(conn, model, "foundation:modelIdentifier")
        .map_err(|error| error.to_string())?;
    if id.as_deref() == Some(crate::ai::local::splash::QWEN)
        && (!ready
            || owl::get_literal_property(conn, service, "foundation:apiBaseUrl")
                .map_err(|error| error.to_string())?
                .is_some_and(|url| !url.trim().is_empty()))
    {
        return Err("This offline Qwen4 model needs a compatible local package and service. The previous model is still selected.".into());
    }
    Ok(())
}

pub fn validate_setup_ai_model(
    conn: &Connection,
    model_iri: &str,
    service_iri: &str,
) -> Result<(), String> {
    validate_setup_ai_service_structure(conn, service_iri)?;

    let model = Individual::get(conn, model_iri)
        .map_err(|e| format!("Failed to load AI model '{}': {}", model_iri, e))?
        .ok_or_else(|| format!("Selected AI model '{}' not found", model_iri))?;
    let model_iris = owl::find_entities_with_property(conn, "rdf:type", "foundation:AIModel")
        .map_err(|e| format!("Failed to validate AI model '{}': {}", model_iri, e))?;
    if !model_iris.iter().any(|iri| iri == model_iri) {
        return Err(format!("Entity '{}' is not an AI model", model_iri));
    }

    let model_service = model
        .properties
        .iter()
        .find(|(predicate, _)| predicate == "foundation:offeredBy")
        .and_then(|(_, value)| value.as_iri());
    if model_service != Some(service_iri) {
        return Err(format!(
            "Selected AI model '{}' is not offered by service '{}'",
            model_iri, service_iri
        ));
    }

    let service = Individual::get(conn, service_iri)
        .map_err(|error| format!("Failed to load AI service '{}': {}", service_iri, error))?
        .ok_or_else(|| format!("AI service '{}' not found", service_iri))?;
    if is_openai_api_catalog_service(&service) {
        if !is_openai_model_catalog_current(conn, service_iri)? {
            return Err(format!(
                "OpenAI API model catalog for '{}' is stale. Refresh it before selecting or using a model.",
                service_iri
            ));
        }
        if owl::get_literal_property(conn, model_iri, "foundation:isDeprecated")
            .map_err(|error| format!("Failed to inspect model availability: {error}"))?
            .as_deref()
            == Some("true")
        {
            return Err(format!(
                "Selected OpenAI model '{}' is unavailable",
                model_iri
            ));
        }
    }

    Ok(())
}

pub fn get_setup_ai_model_for_service(
    conn: &Connection,
    service_iri: &str,
) -> Result<Option<String>, String> {
    owl::get_iri_property(conn, service_iri, "foundation:configuredModel").map_err(|error| {
        format!(
            "Failed to load configured AI model for '{}': {}",
            service_iri, error
        )
    })
}

pub fn set_setup_ai_model_for_service(
    conn: &mut Connection,
    service_iri: &str,
    model_iri: &str,
) -> Result<(), String> {
    validate_setup_ai_model(conn, model_iri, service_iri)?;
    owl::replace_all_property_iris(
        conn,
        service_iri,
        "foundation:configuredModel",
        &[model_iri],
        "settings",
    )
    .map_err(|error| {
        format!(
            "Failed to save configured model for '{}': {}",
            service_iri, error
        )
    })
}

fn sync_active_ai_model_setting(
    conn: &mut Connection,
    service_iri: &str,
    model_iri: Option<&str>,
) -> Result<(), String> {
    let setting = Individual::get(conn, "foundation:DefaultAIModelSetting")
        .map_err(|error| format!("Failed to load DefaultAIModelSetting: {}", error))?
        .ok_or_else(|| "DefaultAIModelSetting not found".to_string())?;

    match model_iri {
        Some(model_iri) => {
            validate_setup_ai_model(conn, model_iri, service_iri)?;
            owl::replace_all_property_literals(
                conn,
                &setting.iri,
                "foundation:settingValue",
                &[model_iri],
                "settings",
            )
            .map_err(|error| format!("Failed to activate AI model: {}", error))?;
            owl::replace_all_property_iris(
                conn,
                &setting.iri,
                "foundation:appliedTo",
                &[service_iri],
                "settings",
            )
            .map_err(|error| {
                format!(
                    "Failed to associate active AI model with service: {}",
                    error
                )
            })?;
        }
        None => {
            owl::replace_all_property_literals(
                conn,
                &setting.iri,
                "foundation:settingValue",
                &[],
                "settings",
            )
            .map_err(|error| format!("Failed to clear active AI model: {}", error))?;
            owl::replace_all_property_iris(
                conn,
                &setting.iri,
                "foundation:appliedTo",
                &[],
                "settings",
            )
            .map_err(|error| format!("Failed to clear active AI model service: {}", error))?;
        }
    }
    Ok(())
}

pub fn migrate_legacy_active_ai_model(conn: &mut Connection) -> Result<(), String> {
    let Some(service_iri) = crate::commands::chat::settings::get_ai_service_iri(conn)? else {
        return Ok(());
    };
    migrate_legacy_ai_model_for_service(conn, &service_iri)?;
    let configured_model = get_setup_ai_model_for_service(conn, &service_iri)?;
    sync_active_ai_model_setting(conn, &service_iri, configured_model.as_deref())
}

fn migrate_legacy_ai_model_for_service(
    conn: &mut Connection,
    service_iri: &str,
) -> Result<(), String> {
    if get_setup_ai_model_for_service(conn, service_iri)?.is_some() {
        return Ok(());
    }

    let Some(model_iri) = crate::commands::chat::settings::get_ai_model_iri(conn)? else {
        return Ok(());
    };
    if validate_setup_ai_model(conn, &model_iri, service_iri).is_err() {
        return Ok(());
    }

    set_setup_ai_model_for_service(conn, service_iri, &model_iri)
}

fn activate_ai_service_model(conn: &mut Connection, service_iri: &str) -> Result<(), String> {
    migrate_legacy_ai_model_for_service(conn, service_iri)?;
    let model_iri = get_setup_ai_model_for_service(conn, service_iri)?;
    sync_active_ai_model_setting(conn, service_iri, model_iri.as_deref())
}

fn setup_ai_service_literal(service: &Individual, property: &str) -> Option<String> {
    service
        .properties
        .iter()
        .find(|(predicate, _)| predicate == property)
        .and_then(|(_, value)| value.as_literal())
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1775262448470
// @ac foundation:AcceptanceCriterion_1780780158869
pub async fn setup__list_ai_services(
    limit: Option<i64>,
    offset: Option<i64>,
    app: AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<Vec<serde_json::Value>, String> {
    executor
        .read(move |conn| {
            // bounded-por-natureza; keyset-tx não agrega (não é append-no-topo)
            let page_size = limit.unwrap_or(100).max(1).min(500);
            let page_offset = offset.unwrap_or(0).max(0);
            let service_iris = owl::find_entities_with_property_bounded(
                conn,
                "rdf:type",
                "foundation:AIAPIService",
                page_size,
                page_offset,
                Some("rdfs:label"),
            )
            .map_err(|e| format!("Failed to query services: {}", e))?;

            let mut result = Vec::new();
            for service_iri in service_iris {
                let service_iri = &service_iri;

                if validate_setup_ai_service_structure(conn, service_iri).is_err() {
                    continue;
                }

                if let Ok(Some(service_ind)) = Individual::get(conn, service_iri) {
                    let local_model_installed = get_setup_ai_model_for_service(conn, service_iri)?
                        .and_then(|iri| {
                            owl::get_literal_property(conn, &iri, "foundation:modelIdentifier")
                                .ok()
                                .flatten()
                        })
                        .and_then(|id| {
                            crate::commands::local_model::local_model_availability(&app, &id).ok()
                        })
                        .is_some_and(|availability| availability.is_ready());
                    let readiness =
                        setup_ai_service_readiness(conn, &service_ind, local_model_installed)?;
                    let comment =
                        setup_ai_service_literal(&service_ind, "rdfs:comment").unwrap_or_default();
                    let see_also_url =
                        setup_ai_service_literal(&service_ind, "foundation:seeAlsoUrl");
                    let api_documentation =
                        setup_ai_service_literal(&service_ind, "foundation:apiDocumentation");
                    let is_local = !has_setup_ai_service_base_url_property(&service_ind);
                    let label = service_ind.label;

                    result.push(serde_json::json!({
                        "iri": service_iri,
                        "label": label,
                        "description": comment,
                        "isLocal": is_local,
                        "seeAlsoUrl": see_also_url,
                        "apiDocumentation": api_documentation,
                        "runtimeReadiness": setup_ai_runtime_readiness_json(readiness),
                    }));
                }
            }

            Ok(result)
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1775262448470
// @ac foundation:AcceptanceCriterion_1780780158910
pub async fn setup__list_ai_models(
    app: AppHandle,
    service_iri: Option<String>,
    offset: Option<i64>,
    limit: Option<i64>,
    snapshot_tx: Option<i64>,
    executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    if let Some(service_iri) = service_iri.as_deref() {
        let _ = crate::commands::openai_model_catalog::ensure_fresh_for_service(
            app,
            executor.inner(),
            service_iri,
        )
        .await;
    }
    executor
        .read(move |conn| {
            let catalog = if let Some(service_iri) = service_iri.as_deref() {
                validate_setup_ai_service_structure(conn, service_iri)?;
                let service = Individual::get(conn, service_iri)
                    .map_err(|error| {
                        format!("Failed to load AI service '{}': {error}", service_iri)
                    })?
                    .ok_or_else(|| format!("AI service '{}' not found", service_iri))?;
                let is_openai_api = is_openai_api_catalog_service(&service);
                let catalog = is_openai_api.then(|| openai_catalog_freshness(&service));
                let catalog_current = !is_openai_api_catalog_service(&service)
                    || is_openai_model_catalog_current(conn, service_iri)?;
                if !catalog_current {
                    let current_tx = owl::current_snapshot_tx(conn)
                        .map_err(|e| format!("Failed to read model catalog snapshot: {e}"))?;
                    let pinned_tx =
                        resolve_setup_model_snapshot(offset.unwrap_or(0), snapshot_tx, current_tx)?;
                    return Ok(serde_json::json!({
                        "items": [],
                        "next_cursor": null,
                        "has_more": false,
                        "snapshot_tx": pinned_tx,
                        "catalog": catalog,
                    }));
                }
                catalog
            } else {
                None
            };
            let page_size = limit.unwrap_or(100).max(1).min(500);
            let page_offset = offset.unwrap_or(0).max(0);

            let current_tx = owl::current_snapshot_tx(conn)
                .map_err(|e| format!("Failed to read model catalog snapshot: {}", e))?;
            let pinned_tx =
                resolve_setup_model_snapshot(offset.unwrap_or(0), snapshot_tx, current_tx)?;

            let service_is_openai_api = service_iri
                .as_deref()
                .and_then(|iri| Individual::get(conn, iri).ok().flatten())
                .is_some_and(|service| is_openai_api_catalog_service(&service));
            let mut rows = Vec::new();
            let mut raw_offset = page_offset;
            let mut has_more = false;
            loop {
                let (batch, raw_has_more) = owl::list_ai_models_as_of(
                    conn,
                    service_iri.as_deref(),
                    "foundation:offeredBy",
                    "rdf:type",
                    "foundation:AIModel",
                    "foundation:isDefaultModel",
                    "rdfs:label",
                    "foundation:modelIdentifier",
                    "foundation:modelVersion",
                    "rdfs:comment",
                    pinned_tx,
                    if service_is_openai_api {
                        500
                    } else {
                        page_size
                    },
                    raw_offset,
                )
                .map_err(|error| format!("Failed to query models: {error}"))?;
                if service_is_openai_api {
                    for (index, row) in batch.iter().enumerate() {
                        let deprecated = owl::get_literal_property_as_of(
                            conn,
                            &row.subject,
                            "foundation:isDeprecated",
                            pinned_tx,
                        )
                        .map_err(|error| {
                            format!("Failed to inspect model availability: {error}")
                        })?;
                        if deprecated.as_deref() != Some("true") {
                            rows.push(row.clone());
                            if rows.len() > page_size as usize {
                                raw_offset += index as i64;
                                has_more = true;
                                break;
                            }
                        }
                    }
                    if has_more || !raw_has_more {
                        break;
                    }
                    raw_offset += batch.len() as i64;
                } else {
                    rows = batch;
                    has_more = raw_has_more;
                    break;
                }
            }
            if service_is_openai_api && rows.len() > page_size as usize {
                rows.truncate(page_size as usize);
            }

            let items: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|row| {
                    serde_json::json!({
                        "iri": row.subject,
                        "label": row.label,
                        "description": row.description,
                        "modelIdentifier": row.model_identifier,
                        "modelVersion": row.model_version,
                        "isDefault": row.is_default,
                    })
                })
                .collect();

            let next_cursor = if has_more {
                serde_json::Value::Number(
                    if service_is_openai_api {
                        raw_offset
                    } else {
                        page_offset + page_size
                    }
                    .into(),
                )
            } else {
                serde_json::Value::Null
            };

            Ok(serde_json::json!({
                "items": items,
                "next_cursor": next_cursor,
                "has_more": has_more,
                "snapshot_tx": pinned_tx,
                "catalog": catalog,
            }))
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__get_ai_model_catalog_status(
    service_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<Option<serde_json::Value>, String> {
    executor
        .read(move |conn| {
            validate_setup_ai_service_structure(conn, &service_iri)?;
            let service = Individual::get(conn, &service_iri)
                .map_err(|error| format!("Failed to load AI service '{service_iri}': {error}"))?
                .ok_or_else(|| format!("AI service '{service_iri}' not found"))?;
            if !is_openai_api_catalog_service(&service) {
                return Ok(None);
            }
            Ok(Some(openai_catalog_freshness(&service)))
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__get_current_ai_model(
    executor: State<'_, DbExecutor>,
) -> Result<Option<serde_json::Value>, String> {
    executor
        .read(|conn| {
            let model_iri = match crate::commands::chat::settings::get_ai_model_iri(conn)? {
                Some(iri) if !iri.is_empty() => iri,
                _ => return Ok(None),
            };

            if let Ok(Some(model_ind)) = Individual::get(conn, &model_iri) {
                let model_identifier = model_ind
                    .properties
                    .iter()
                    .find(|(k, _)| k == "foundation:modelIdentifier")
                    .and_then(|(_, v)| v.as_literal())
                    .unwrap_or_default();

                Ok(Some(serde_json::json!({
                    "iri": model_iri,
                    "label": model_ind.label,
                    "modelIdentifier": model_identifier,
                })))
            } else {
                Ok(None)
            }
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776020471035
// @ac foundation:AcceptanceCriterion_1780672137129
pub async fn setup__get_active_model_info(
    executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    executor
        .read(|conn| {
            let integration_mode = get_setup_ai_mode(conn)?.unwrap_or_default();
            let service_iri =
                crate::commands::chat::settings::get_ai_service_iri(conn)?.unwrap_or_default();
            let model_iri =
                crate::commands::chat::settings::get_ai_model_iri(conn)?.unwrap_or_default();

            let service_ind = if service_iri.is_empty() {
                None
            } else {
                Individual::get(conn, &service_iri).ok().flatten()
            };
            let model_ind = if model_iri.is_empty() {
                None
            } else {
                Individual::get(conn, &model_iri).ok().flatten()
            };

            let service_label = service_ind
                .as_ref()
                .and_then(|i| i.label.clone())
                .unwrap_or_else(|| match integration_mode.as_str() {
                    "mcp" => "MCP client".to_string(),
                    _ => "Not configured".to_string(),
                });
            let authentication_mode = service_ind
                .as_ref()
                .and_then(|service| {
                    service
                        .properties
                        .iter()
                        .find(|(property, _)| property == "foundation:aiAuthenticationMode")
                        .and_then(|(_, value)| value.as_literal())
                })
                .unwrap_or_else(|| "api_key".to_string());
            let model_label = model_ind
                .as_ref()
                .and_then(|i| i.label.clone())
                .unwrap_or_else(|| "Not configured".to_string());
            let model_iri = if model_iri.is_empty() {
                None
            } else {
                Some(model_iri)
            };
            let needs_model = service_ind.is_some() && model_iri.is_none();

            let is_local = service_ind
                .as_ref()
                .map(|i| {
                    !i.properties
                        .iter()
                        .any(|(k, _)| k == "foundation:apiBaseUrl")
                })
                .unwrap_or(false);

            Ok(serde_json::json!({
                "integrationMode": integration_mode,
                "modelLabel": model_label,
                "modelIri": model_iri,
                "needsModel": needs_model,
                "serviceLabel": service_label,
                "isLocal": is_local,
                "authenticationMode": authentication_mode,
                "usesChatGPTPlan": authentication_mode == "chatgpt_plan",
            }))
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__get_current_ai_service(
    executor: State<'_, DbExecutor>,
) -> Result<Option<serde_json::Value>, String> {
    executor
        .read(|conn| {
            let service_iri = match crate::commands::chat::settings::get_ai_service_iri(conn)? {
                Some(iri) => iri,
                None => return Ok(None),
            };

            if let Ok(Some(service_ind)) = Individual::get(conn, &service_iri) {
                let is_local = !service_ind
                    .properties
                    .iter()
                    .any(|(k, _)| k == "foundation:apiBaseUrl");
                Ok(Some(serde_json::json!({
                    "iri": service_iri,
                    "label": service_ind.label,
                    "isLocal": is_local,
                    "isConfigured": setup_ai_service_is_configured(conn, &service_ind)?,
                })))
            } else {
                Ok(None)
            }
        })
        .await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__save_ai_service(
    service_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            validate_setup_ai_service_structure(conn, &service_iri)?;
            if let Some(current_service_iri) =
                crate::commands::chat::settings::get_ai_service_iri(conn)?
            {
                migrate_legacy_ai_model_for_service(conn, &current_service_iri)?;
            }
            let setting_iris =
                owl::find_entities_with_property(conn, "rdf:type", "foundation:SoftwareSetting")
                    .map_err(|e| format!("Failed to query settings: {}", e))?;

            for iri in setting_iris {
                if let Ok(Some(setting)) = Individual::get(conn, &iri) {
                    let key = setting
                        .properties
                        .iter()
                        .find(|(k, _)| k == "foundation:settingKey")
                        .and_then(|(_, v)| v.as_literal());
                    if key.as_deref() == Some("aiService") {
                        setting
                            .add_property(
                                conn,
                                "foundation:settingValue",
                                vec![Object::Literal {
                                    value: service_iri.clone(),
                                    datatype: Some("xsd:string".to_string()),
                                    language: None,
                                }],
                                "settings",
                            )
                            .map_err(|e| format!("Failed to update settingValue: {}", e))?;
                        activate_ai_service_model(conn, &service_iri)?;
                        return Ok(String::new());
                    }
                }
            }
            Err("DefaultAIServiceSetting not found".to_string())
        })
        .await?;
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn setup__save_ai_model(
    app: AppHandle,
    model_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let splash_ready = crate::commands::local_model::installed_splash(&app);
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            let service_iri = crate::commands::chat::settings::get_ai_service_iri(conn)?
                .ok_or_else(|| "AI service must be selected before saving a model".to_string())?;
            check_optional_package(conn,&service_iri,&model_iri,splash_ready)?;
            set_setup_ai_model_for_service(conn, &service_iri, &model_iri)?;
            sync_active_ai_model_setting(conn, &service_iri, Some(&model_iri))?;

            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
// @story foundation:UserStory_1776021428165
// @ac foundation:AcceptanceCriterion_1780672137309
// @ac foundation:AcceptanceCriterion_1780672137392
pub async fn setup__save_ai_configuration(
    app: AppHandle,
    service_iri: String,
    model_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    let splash_ready = crate::commands::local_model::installed_splash(&app);
    let result = executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            validate_setup_ai_model(conn, &model_iri, &service_iri)?;
            check_optional_package(conn,&service_iri,&model_iri,splash_ready)?;

            if let Some(current_service_iri) =
                crate::commands::chat::settings::get_ai_service_iri(conn)?
            {
                migrate_legacy_ai_model_for_service(conn, &current_service_iri)?;
            }

            let setting_iris =
                owl::find_entities_with_property(conn, "rdf:type", "foundation:SoftwareSetting")
                    .map_err(|error| format!("Failed to query settings: {error}"))?;
            let mut service_setting_found = false;
            for iri in setting_iris {
                if let Some(setting) = Individual::get(conn, &iri)
                    .map_err(|error| format!("Failed to load AI service setting: {error}"))?
                {
                    let key = setting
                        .properties
                        .iter()
                        .find(|(property, _)| property == "foundation:settingKey")
                        .and_then(|(_, value)| value.as_literal());
                    if key.as_deref() == Some("aiService") {
                        owl::replace_all_property_literals(
                            conn,
                            &setting.iri,
                            "foundation:settingValue",
                            &[service_iri.as_str()],
                            "settings",
                        )
                        .map_err(|error| {
                            format!("Failed to save the selected AI service: {error}")
                        })?;
                        service_setting_found = true;
                        break;
                    }
                }
            }
            if !service_setting_found {
                return Err("DefaultAIServiceSetting not found".to_string());
            }

            set_setup_ai_model_for_service(conn, &service_iri, &model_iri)?;
            sync_active_ai_model_setting(conn, &service_iri, Some(&model_iri))?;

            Ok(serde_json::json!({
                "serviceIri": service_iri,
                "modelIri": model_iri,
            })
            .to_string())
        })
        .await?;
    serde_json::from_str(&result)
        .map_err(|error| format!("Unable to read saved AI configuration: {error}"))
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn agent__get_ai_config(
    agent_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<serde_json::Value, String> {
    executor.read(move |conn| {
        let own_service = owl::get_iri_property(conn, &agent_iri, "foundation:usesService")
            .map_err(|e| format!("Failed to get usesService: {}", e))?;
        let own_model = owl::get_iri_property(conn, &agent_iri, "foundation:usesModel")
            .map_err(|e| format!("Failed to get usesModel: {}", e))?;

        let (service_iri, service_overridden) = if let Some(iri) = own_service {
            (iri, true)
        } else {
            let fallback = crate::commands::chat::settings::get_ai_service_iri(conn)?
                .filter(|iri| !iri.trim().is_empty())
                .ok_or_else(|| "No Chat AI service is configured. Choose Chat mode and select a service.".to_string())?;
            (fallback, false)
        };

        let (model_iri, model_overridden) = if let Some(iri) = own_model {
            (iri, true)
        } else {
            let fallback = get_setup_ai_model_for_service(conn, &service_iri)?
                .filter(|iri| !iri.trim().is_empty())
                .ok_or_else(|| format!("No AI model is configured for service '{}'. Choose a model before starting the agent.", service_iri))?;
            (fallback, false)
        };

        let service_individual = Individual::get(conn, &service_iri).ok().flatten();
        let service_label = service_individual.as_ref()
            .and_then(|i| i.label.clone()).unwrap_or_else(|| service_iri.clone());
        let authentication_mode = service_individual.as_ref()
            .and_then(|service| service.properties.iter()
                .find(|(property, _)| property == "foundation:aiAuthenticationMode")
                .and_then(|(_, value)| value.as_literal()))
            .unwrap_or_else(|| "api_key".to_string());

        let (model_label, supports_tool_calling) = if model_iri.is_empty() {
            (String::new(), false)
        } else {
            let model_ind = Individual::get(conn, &model_iri).ok().flatten();
            let label = model_ind.as_ref().and_then(|i| i.label.clone())
                .unwrap_or_else(|| model_iri.clone());
            let has_tools = model_ind.map(|i| i.properties.iter().any(|(k, v)| {
                k == "foundation:modelCapability"
                    && matches!(v, crate::owl::Object::Literal { value, .. } if value == "tool_calling")
            })).unwrap_or(false);
            (label, has_tools)
        };

        Ok(serde_json::json!({
            "serviceIri": service_iri,
            "serviceLabel": service_label,
            "serviceOverridden": service_overridden,
            "modelIri": model_iri,
            "modelLabel": model_label,
            "modelOverridden": model_overridden,
            "supportsToolCalling": supports_tool_calling,
            "authenticationMode": authentication_mode,
            "usesChatGPTPlan": authentication_mode == "chatgpt_plan",
        }))
    }).await
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn agent__set_ai_config(
    agent_iri: String,
    service_iri: Option<String>,
    model_iri: Option<String>,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    executor
        .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
            if let Some(ref svc) = service_iri {
                if svc.is_empty() {
                    owl::replace_all_property_iris(
                        conn,
                        &agent_iri,
                        "foundation:usesService",
                        &[],
                        "agent_config",
                    )
                    .map_err(|e| format!("Failed to clear usesService: {}", e))?;
                } else {
                    owl::replace_all_property_iris(
                        conn,
                        &agent_iri,
                        "foundation:usesService",
                        &[svc.as_str()],
                        "agent_config",
                    )
                    .map_err(|e| format!("Failed to set usesService: {}", e))?;
                }
            }
            if let Some(ref mdl) = model_iri {
                if mdl.is_empty() {
                    owl::replace_all_property_iris(
                        conn,
                        &agent_iri,
                        "foundation:usesModel",
                        &[],
                        "agent_config",
                    )
                    .map_err(|e| format!("Failed to clear usesModel: {}", e))?;
                } else {
                    owl::replace_all_property_iris(
                        conn,
                        &agent_iri,
                        "foundation:usesModel",
                        &[mdl.as_str()],
                        "agent_config",
                    )
                    .map_err(|e| format!("Failed to set usesModel: {}", e))?;
                }
            }
            Ok(String::new())
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod setup_ai_mode_tests {
    use super::{
        activate_ai_service_model, get_setup_ai_model_for_service,
        migrate_legacy_ai_model_for_service, resolve_setup_model_snapshot,
        set_setup_ai_model_for_service, setup_ai_runtime_readiness_json,
        setup_ai_service_is_configured, setup_ai_service_literal, setup_ai_service_readiness,
        validate_setup_ai_model, validate_setup_ai_selection_with_local_model,
        validate_setup_ai_service_runtime_with_local_model, validate_setup_ai_service_structure,
        SetupAIIntegrationMode, SetupAIServiceReadiness,
    };
    use crate::owl::{Class, ClassType, Individual, Object, Property, PropertyType, Triple};

    fn setup_ai_test_db() -> crate::owl::Connection {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        Class::new("foundation:AIAPIService")
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "AI API service",
                "https://example.com/icon.svg",
                None,
                "test",
            )
            .unwrap();
        Class::new("foundation:AIModel")
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "AI model",
                "https://example.com/icon.svg",
                None,
                "test",
            )
            .unwrap();
        Class::new("foundation:SoftwareSetting")
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "Software setting",
                "https://example.com/icon.svg",
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:configuredModel")
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Configured model",
                None,
                &["foundation:AIAPIService"],
                Some("foundation:AIModel"),
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:offeredBy")
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Offered by",
                None,
                &["foundation:AIModel"],
                Some("foundation:AIAPIService"),
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:settingKey")
            .assert(
                &mut conn,
                PropertyType::DatatypeProperty,
                "Setting key",
                None,
                &["foundation:SoftwareSetting"],
                Some("xsd:string"),
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:settingValue")
            .assert(
                &mut conn,
                PropertyType::DatatypeProperty,
                "Setting value",
                None,
                &["foundation:SoftwareSetting"],
                Some("xsd:string"),
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:appliedTo")
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Applied to",
                None,
                &["foundation:SoftwareSetting"],
                Some("foundation:AIAPIService"),
                None,
                "test",
            )
            .unwrap();
        conn
    }

    fn add_test_software_setting(
        conn: &mut crate::owl::Connection,
        iri: &str,
        key: &str,
        value: &str,
        applied_to: Option<&str>,
    ) {
        Individual::new(iri)
            .assert_without_icon(conn, "foundation:SoftwareSetting", "Test setting", "test")
            .unwrap();
        let setting = Individual::new(iri);
        setting
            .add_property(
                conn,
                "foundation:settingKey",
                vec![Object::Literal {
                    value: key.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                }],
                "test",
            )
            .unwrap();
        setting
            .add_property(
                conn,
                "foundation:settingValue",
                vec![Object::Literal {
                    value: value.to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                }],
                "test",
            )
            .unwrap();
        if let Some(service_iri) = applied_to {
            setting
                .add_property(
                    conn,
                    "foundation:appliedTo",
                    vec![Object::Iri(service_iri.to_string())],
                    "test",
                )
                .unwrap();
        }
    }

    fn add_test_service(conn: &mut crate::owl::Connection, iri: &str, endpoint: Option<&str>) {
        let service = Individual::new(iri);
        service
            .assert_without_icon(conn, "foundation:AIAPIService", "Test service", "test")
            .unwrap();
        crate::eavto::store::assert_triples(
            conn,
            &[Triple::new(
                iri,
                "foundation:aiAuthenticationMode",
                Object::Literal {
                    value: "api_key".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )],
            "test",
        )
        .unwrap();
        if let Some(endpoint) = endpoint {
            crate::eavto::store::assert_triples(
                conn,
                &[
                    Triple::new(
                        iri,
                        "foundation:apiKey",
                        Object::Iri("test:Credential".to_string()),
                    ),
                    Triple::new(
                        iri,
                        "foundation:apiBaseUrl",
                        Object::Literal {
                            value: endpoint.to_string(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        },
                    ),
                    Triple::new(
                        "test:Credential",
                        "foundation:credentialValue",
                        Object::Literal {
                            value: "test-api-key".to_string(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        },
                    ),
                ],
                "test",
            )
            .unwrap();
        }
    }

    fn add_test_remote_service_without_credentials(
        conn: &mut crate::owl::Connection,
        iri: &str,
        endpoint: &str,
    ) {
        Individual::new(iri)
            .assert_without_icon(conn, "foundation:AIAPIService", "Test service", "test")
            .unwrap();
        crate::eavto::store::assert_triples(
            conn,
            &[Triple::new(
                iri,
                "foundation:aiAuthenticationMode",
                Object::Literal {
                    value: "api_key".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )],
            "test",
        )
        .unwrap();
        crate::eavto::store::assert_triples(
            conn,
            &[Triple::new(
                iri,
                "foundation:apiBaseUrl",
                Object::Literal {
                    value: endpoint.to_string(),
                    datatype: Some("xsd:anyURI".to_string()),
                    language: None,
                },
            )],
            "test",
        )
        .unwrap();
    }

    fn add_test_model(conn: &mut crate::owl::Connection, iri: &str, service_iri: &str) {
        Individual::new(iri)
            .assert_without_icon(conn, "foundation:AIModel", "Test model", "test")
            .unwrap();
        crate::eavto::store::assert_triples(
            conn,
            &[Triple::new(
                iri,
                "foundation:offeredBy",
                Object::Iri(service_iri.to_string()),
            )],
            "test",
        )
        .unwrap();
    }

    #[test]
    fn context_budget_installed_ai_model_limits_reach_request_admission() {
        use crate::ai::{
            context_budget::{admit, profile, Budget},
            openai_responses::OpenAIResponsesProvider,
            AiProvider, ChatMessage, GenerateRequest,
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("budget.db");
        let open = || {
            crate::eavto::connection::initialize_db_with_emit_deferred(
                &path,
                None::<fn(&str, serde_json::Value)>,
            )
            .unwrap()
        };
        let mut conn = open();
        crate::owl::seed_icon_library(&mut conn);
        let schema_iris = [
            "foundation:modelSharedContextTokens",
            "foundation:modelMaxInputTokens",
            "foundation:modelMaxOutputTokens",
        ];
        // Simulate an installed database from before these three declarations.
        for iri in schema_iris {
            conn.execute("DELETE FROM triples WHERE subject = ?1", [iri])
                .unwrap();
        }
        let service = "test:Service";
        let luna = "test:Luna";
        let astra = "test:Astra";
        let unknown = "test:Unknown";
        let agent = "test:Agent";
        add_test_service(&mut conn, service, None);
        for (model, id) in [
            (luna, "fixture-luna"),
            (astra, "fixture-astra"),
            (unknown, "fixture-unknown"),
        ] {
            add_test_model(&mut conn, model, service);
            crate::owl::assert_raw_triples(
                &mut conn,
                &[Triple::new(
                    model,
                    "foundation:modelIdentifier",
                    Object::Literal {
                        value: id.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                )],
                "test",
            )
            .unwrap();
        }
        let schema_sync = crate::core_ontology::ai_services::sync_model_token_limits;
        schema_sync(&mut conn).unwrap();
        for iri in schema_iris {
            let property = crate::owl::Property::get(&conn, iri)
                .unwrap()
                .unwrap_or_else(|| panic!("startup did not install {iri}"));
            assert_eq!(
                property.property_type,
                crate::owl::PropertyType::DatatypeProperty
            );
            assert_eq!(property.domains, ["foundation:AIModel"]);
            assert_eq!(property.ranges, ["xsd:integer"]);
        }
        let load = |conn: &crate::owl::Connection, model| Budget {
            limits: profile::profile(conn, service, model).unwrap().effective(),
            preference: None,
        };
        let unknown_budget = load(&conn, unknown);
        assert_eq!(unknown_budget.input(64_000).unwrap(), (30_000, None));
        crate::owl::assert_raw_triples(
            &mut conn,
            &[
                Triple::new(
                    agent,
                    "rdf:type",
                    Object::Iri("foundation:SoftwareAgent".into()),
                ),
                Triple::new(agent, "foundation:maxOutputTokens", Object::Integer(64_000)),
            ],
            "test",
        )
        .unwrap();
        for (model, property, tokens) in [
            (luna, "foundation:modelSharedContextTokens", 1_050_000),
            (luna, "foundation:modelMaxOutputTokens", 128_000),
            (astra, "foundation:modelSharedContextTokens", 1_050_000),
            (astra, "foundation:modelMaxInputTokens", 922_000),
            (astra, "foundation:modelMaxOutputTokens", 128_000),
            (unknown, "foundation:contextWindow", 85_000),
        ] {
            Individual::new(model)
                .add_property(&mut conn, property, vec![Object::Integer(tokens)], "test")
                .unwrap();
        }
        let tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        schema_sync(&mut conn).unwrap();
        assert_eq!(crate::owl::current_snapshot_tx(&conn).unwrap(), tx);
        drop(conn);

        let mut conn = open();
        let (luna_budget, reserve) = crate::commands::chat::settings::load_context_budget(
            &conn,
            service,
            luna,
            agent,
            crate::owl::current_snapshot_tx(&conn).unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(reserve, 64_000);
        assert_eq!(
            luna_budget.input(reserve).unwrap(),
            (986_000, Some(986_000))
        );
        let provider = AiProvider::OpenAIResponses(OpenAIResponsesProvider::new(
            String::new(),
            "fixture-luna".into(),
            30,
        ));
        let mut request = GenerateRequest {
            messages: vec![ChatMessage::text("user", "Synthetic context test")],
            max_tokens: Some(reserve),
            temperature: None,
            system: None,
            blackboard_context: None,
            tools: None,
            supports_web_tools: false,
            thinking: None,
            tool_choice: None,
        };
        assert!(admit(&provider, &mut request, unknown_budget, true).is_ok());
        assert!(admit(&provider, &mut request, luna_budget, true).is_ok());
        request.max_tokens = Some(128_001);
        assert!(admit(&provider, &mut request, luna_budget, true).is_err());
        assert_eq!(
            load(&conn, astra).input(64_000).unwrap(),
            (922_000, Some(922_000))
        );
        let legacy = profile::profile(&conn, service, unknown).unwrap();
        assert_eq!(legacy.legacy_window, Some(85_000));
        assert_eq!(legacy.effective().shared, None);
        assert_eq!(
            load(&conn, unknown).input(64_000).unwrap(),
            (85_000, Some(85_000))
        );

        let p = profile::profile(&conn, service, luna).unwrap();
        profile::save(
            &mut conn,
            service,
            luna,
            &p.route,
            profile::Limits {
                input: Some(900_000),
                output: Some(200_000),
                shared: Some(2_000_000),
            },
        )
        .unwrap();
        let budget = load(&conn, luna);
        assert_eq!(budget.input(64_000).unwrap(), (900_000, Some(900_000)));
        assert!(budget.input(128_001).is_err());

        let endpoint = |value: &str| Object::Literal {
            value: value.into(),
            datatype: Some("xsd:anyURI".into()),
            language: None,
        };
        let service_record = Individual::new(service);
        let first_url = "https://example.invalid/limited";
        let other_url = "https://example.invalid/standard";
        let set_route = |conn: &mut crate::owl::Connection, url| {
            service_record
                .replace_property_literals(
                    conn,
                    "foundation:apiBaseUrl",
                    vec![endpoint(url)],
                    "test",
                )
                .unwrap();
        };
        set_route(&mut conn, first_url);
        let first_route = profile::profile(&conn, service, luna).unwrap().route;
        profile::save(
            &mut conn,
            service,
            luna,
            &first_route,
            profile::Limits {
                shared: Some(800_000),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            load(&conn, luna).input(64_000).unwrap(),
            (736_000, Some(736_000))
        );
        set_route(&mut conn, other_url);
        assert_eq!(
            load(&conn, luna).input(64_000).unwrap(),
            (986_000, Some(986_000))
        );
        set_route(&mut conn, first_url);
        assert_eq!(
            load(&conn, luna).input(64_000).unwrap(),
            (736_000, Some(736_000))
        );
    }

    #[test]
    fn context_budget_per_route_roundtrip_keeps_ambiguous_legacy_values() {
        use crate::ai::context_budget::profile::{profile, record_catalog_window, save, Limits};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("budget.db");
        let open = || {
            crate::eavto::connection::initialize_db_with_emit_deferred(
                &path,
                None::<fn(&str, serde_json::Value)>,
            )
            .unwrap()
        };
        let mut conn = open();
        crate::owl::seed_icon_library(&mut conn);
        let svc = "test:OpenRouterService";
        let model = "test:OpenRouterModel";
        add_test_remote_service_without_credentials(&mut conn, svc, "https://openrouter.ai/api/v1");
        add_test_model(&mut conn, model, svc);
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    model,
                    "foundation:modelIdentifier",
                    Object::Literal {
                        value: "fixture/v1".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                Triple::new(model, "foundation:maxInputTokens", Object::Integer(120000)),
            ],
            "test",
        )
        .unwrap();
        let p = profile(&conn, svc, model).unwrap();
        assert_eq!(p.declared.input, Some(120000));
        assert_eq!(p.declared.shared, None);
        let settings = Limits {
            input: None,
            output: Some(10000),
            shared: Some(150000),
        };
        assert!(save(&mut conn, svc, model, "stale", settings).is_err());
        save(&mut conn, svc, model, &p.route, settings).unwrap();
        drop(conn);
        let mut conn = open();
        assert_eq!(profile(&conn, svc, model).unwrap().configured, settings);
        assert_eq!(
            crate::owl::get_iri_property(&conn, &p.route, "foundation:hasStatus")
                .unwrap()
                .as_deref(),
            Some("foundation:Completed")
        );
        assert!(save(&mut conn, svc, "test:missing", &p.route, settings).is_err());
        let legacy_catalog = "foundation:ContextSetting_b7035150ca4ed6bd2325803f14ecdfbb7beb47e031a30312a09edd9ba6a16ca9";
        add_test_software_setting(
            &mut conn,
            legacy_catalog,
            &format!("context.v1.{legacy_catalog}"),
            r#"{"input":null,"output":null,"shared":128000}"#,
            Some(svc),
        );
        record_catalog_window(&mut conn, model, 140000).unwrap();
        record_catalog_window(&mut conn, model, 130000).unwrap();
        assert_eq!(
            crate::owl::get_literal_property(&conn, model, "foundation:modelSharedContextTokens",)
                .unwrap()
                .as_deref(),
            Some("140000")
        );
        let loaded = profile(&conn, svc, model).unwrap();
        assert_eq!(loaded.effective().shared, Some(128000));
        assert_eq!(loaded.legacy_input, Some(120000));
        save(&mut conn, svc, model, &p.route, Limits::default()).unwrap();
        assert_eq!(
            profile(&conn, svc, model).unwrap().configured,
            Limits::default()
        );

        let fallback_model = "test:FallbackModel";
        add_test_model(&mut conn, fallback_model, svc);
        crate::owl::assert_raw_triples(
            &mut conn,
            &[
                Triple::new(
                    svc,
                    "foundation:fallbackModelIdentifiers",
                    Object::Literal {
                        value: r#"["fixture/fallback","fixture/unregistered"]"#.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                Triple::new(
                    fallback_model,
                    "foundation:modelIdentifier",
                    Object::Literal {
                        value: "fixture/fallback".into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                Triple::new(
                    fallback_model,
                    "foundation:modelMaxInputTokens",
                    Object::Integer(80_000),
                ),
                Triple::new(
                    fallback_model,
                    "foundation:modelMaxOutputTokens",
                    Object::Integer(8_000),
                ),
            ],
            "test",
        )
        .unwrap();
        let constrained = profile(&conn, svc, model).unwrap();
        assert_eq!(constrained.effective().input, Some(80_000));
        assert_eq!(constrained.effective().output, Some(8_000));
        assert_eq!(constrained.effective().shared, Some(128_000));
        assert_eq!(constrained.legacy_input, Some(120_000));
        assert_ne!(constrained.route, p.route);
        assert!(save(&mut conn, svc, model, &p.route, settings).is_err());
    }

    #[test]
    fn configured_models_migrate_and_switch_independently_by_service() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        add_test_service(
            &mut conn,
            "test:ClaudeService",
            Some("https://api.anthropic.com/v1"),
        );
        add_test_model(&mut conn, "test:OpenRouterModel", "test:OpenRouterService");
        add_test_model(&mut conn, "test:ClaudeModel", "test:ClaudeService");
        add_test_software_setting(
            &mut conn,
            "foundation:DefaultAIModelSetting",
            "aiModel",
            "test:OpenRouterModel",
            Some("test:OpenRouterService"),
        );

        migrate_legacy_ai_model_for_service(&mut conn, "test:OpenRouterService").unwrap();
        assert_eq!(
            get_setup_ai_model_for_service(&conn, "test:OpenRouterService").unwrap(),
            Some("test:OpenRouterModel".to_string())
        );

        activate_ai_service_model(&mut conn, "test:ClaudeService").unwrap();
        assert_eq!(
            crate::commands::chat::settings::get_ai_model_iri(&conn).unwrap(),
            None,
            "a service without a configured model must not inherit the previous service's model"
        );

        set_setup_ai_model_for_service(&mut conn, "test:ClaudeService", "test:ClaudeModel")
            .unwrap();
        activate_ai_service_model(&mut conn, "test:ClaudeService").unwrap();
        assert_eq!(
            crate::commands::chat::settings::get_ai_model_iri(&conn).unwrap(),
            Some("test:ClaudeModel".to_string())
        );

        activate_ai_service_model(&mut conn, "test:OpenRouterService").unwrap();
        assert_eq!(
            crate::commands::chat::settings::get_ai_model_iri(&conn).unwrap(),
            Some("test:OpenRouterModel".to_string())
        );
        assert_eq!(
            get_setup_ai_model_for_service(&conn, "test:ClaudeService").unwrap(),
            Some("test:ClaudeModel".to_string()),
            "switching the active service must preserve the other service's model"
        );
    }

    #[test]
    fn legacy_model_migration_does_not_overwrite_a_service_selection() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        add_test_model(&mut conn, "test:OpenRouterModelA", "test:OpenRouterService");
        add_test_model(&mut conn, "test:OpenRouterModelB", "test:OpenRouterService");
        add_test_software_setting(
            &mut conn,
            "foundation:DefaultAIModelSetting",
            "aiModel",
            "test:OpenRouterModelA",
            Some("test:OpenRouterService"),
        );
        set_setup_ai_model_for_service(
            &mut conn,
            "test:OpenRouterService",
            "test:OpenRouterModelB",
        )
        .unwrap();

        migrate_legacy_ai_model_for_service(&mut conn, "test:OpenRouterService").unwrap();

        assert_eq!(
            get_setup_ai_model_for_service(&conn, "test:OpenRouterService").unwrap(),
            Some("test:OpenRouterModelB".to_string())
        );
    }

    #[test]
    fn configured_model_rejects_models_offered_by_another_service() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        add_test_service(
            &mut conn,
            "test:ClaudeService",
            Some("https://api.anthropic.com/v1"),
        );
        add_test_model(&mut conn, "test:ClaudeModel", "test:ClaudeService");

        let error =
            set_setup_ai_model_for_service(&mut conn, "test:OpenRouterService", "test:ClaudeModel")
                .unwrap_err();

        assert!(error.contains("not offered by service"));
        assert_eq!(
            get_setup_ai_model_for_service(&conn, "test:OpenRouterService").unwrap(),
            None
        );
    }

    #[test]
    fn setup_service_exposes_official_site_and_api_documentation_literals() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:OpenRouterService",
                    "foundation:seeAlsoUrl",
                    Object::Literal {
                        value: "https://openrouter.ai".to_string(),
                        datatype: Some("xsd:anyURI".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "test:OpenRouterService",
                    "foundation:apiDocumentation",
                    Object::Literal {
                        value: "https://openrouter.ai/docs".to_string(),
                        datatype: Some("xsd:anyURI".to_string()),
                        language: None,
                    },
                ),
            ],
            "test",
        )
        .unwrap();

        let service = Individual::get(&conn, "test:OpenRouterService")
            .unwrap()
            .unwrap();

        assert_eq!(
            setup_ai_service_literal(&service, "foundation:seeAlsoUrl"),
            Some("https://openrouter.ai".to_string())
        );
        assert_eq!(
            setup_ai_service_literal(&service, "foundation:apiDocumentation"),
            Some("https://openrouter.ai/docs".to_string())
        );
        assert_eq!(
            setup_ai_service_literal(&service, "foundation:unknown"),
            None
        );
    }

    #[test]
    fn setup_service_exposes_runtime_readiness_for_the_frontend() {
        let mut conn = setup_ai_test_db();
        add_test_remote_service_without_credentials(
            &mut conn,
            "test:ClaudeService",
            "https://api.anthropic.com/v1",
        );
        let service = Individual::get(&conn, "test:ClaudeService")
            .unwrap()
            .unwrap();
        let readiness = setup_ai_service_readiness(&conn, &service, false).unwrap();

        assert_eq!(readiness, SetupAIServiceReadiness::NeedsCredentials);
        assert_eq!(
            setup_ai_runtime_readiness_json(readiness),
            serde_json::json!({
                "status": "needs_credentials",
                "isReady": false,
                "error": null,
            })
        );
    }

    #[test]
    fn setup_service_configuration_uses_authentication_mode_and_linked_credential() {
        let mut conn = setup_ai_test_db();
        add_test_remote_service_without_credentials(
            &mut conn,
            "test:ChatGPTService",
            "https://chatgpt.com/backend-api/codex",
        );
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:ChatGPTService",
                    "foundation:aiAuthenticationMode",
                    Object::Literal {
                        value: "chatgpt_plan".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "test:ChatGPTService",
                    "foundation:hasCredential",
                    Object::Iri("test:OAuthCredential".to_string()),
                ),
                Triple::new(
                    "test:OAuthCredential",
                    "foundation:credentialValue",
                    Object::Literal {
                        value: serde_json::json!({
                            "clientId": "test-client",
                            "extAgentHostId": "test-host",
                            "subject": "test-subject",
                            "email": null,
                            "issuer": "https://auth.openai.com",
                            "idToken": "masked-test-token",
                            "accessToken": "masked-test-token",
                            "refreshToken": "masked-test-token",
                            "scopes": ["chatgpt.tokens.use.direct"],
                            "expiresAtUnix": 4_102_444_800_i64,
                            "planUsageAcknowledged": true
                        })
                        .to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
            ],
            "test",
        )
        .unwrap();

        let service = Individual::get(&conn, "test:ChatGPTService")
            .unwrap()
            .unwrap();
        assert!(setup_ai_service_is_configured(&conn, &service).unwrap());

        add_test_remote_service_without_credentials(
            &mut conn,
            "test:UnconfiguredChatGPTService",
            "https://chatgpt.com/backend-api/codex",
        );
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:UnconfiguredChatGPTService",
                    "foundation:aiAuthenticationMode",
                    Object::Literal {
                        value: "chatgpt_plan".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "test:UnconfiguredChatGPTService",
                    "foundation:hasCredential",
                    Object::Iri("test:UnlinkedCredential".to_string()),
                ),
            ],
            "test",
        )
        .unwrap();
        let service = Individual::get(&conn, "test:UnconfiguredChatGPTService")
            .unwrap()
            .unwrap();
        assert!(!setup_ai_service_is_configured(&conn, &service).unwrap());
    }

    #[test]
    fn setup_service_configuration_checks_api_key_and_rejects_unknown_auth_mode() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:OpenRouterService",
                "foundation:aiAuthenticationMode",
                Object::Literal {
                    value: "api_key".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )],
            "test",
        )
        .unwrap();
        let service = Individual::get(&conn, "test:OpenRouterService")
            .unwrap()
            .unwrap();
        assert!(setup_ai_service_is_configured(&conn, &service).unwrap());

        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:OpenRouterService",
                "foundation:aiAuthenticationMode",
                Object::Literal {
                    value: "unknown".to_string(),
                    datatype: Some("xsd:string".to_string()),
                    language: None,
                },
            )],
            "test",
        )
        .unwrap();
        let service = Individual::get(&conn, "test:OpenRouterService")
            .unwrap()
            .unwrap();
        assert!(setup_ai_service_is_configured(&conn, &service).is_err());
    }

    #[test]
    fn setup_service_reports_missing_model_without_blocking_model_configuration() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        let service = Individual::get(&conn, "test:OpenRouterService")
            .unwrap()
            .unwrap();

        let readiness = setup_ai_service_readiness(&conn, &service, false).unwrap();
        assert_eq!(readiness, SetupAIServiceReadiness::NeedsModel);
        assert_eq!(
            setup_ai_runtime_readiness_json(readiness),
            serde_json::json!({
                "status": "needs_model",
                "isReady": false,
                "error": null,
            })
        );

        add_test_model(&mut conn, "test:OpenRouterModel", "test:OpenRouterService");
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Chat,
            Some("test:OpenRouterService"),
            Some("test:OpenRouterModel"),
            false,
        )
        .is_ok());
    }

    #[test]
    fn setup_service_requires_selected_model_before_runtime_use() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );

        assert!(validate_setup_ai_service_runtime_with_local_model(
            &conn,
            "test:OpenRouterService",
            false,
        )
        .unwrap_err()
        .contains("no selected model"));
    }

    #[test]
    fn setup_service_runtime_readiness_preserves_authentication_errors() {
        let readiness = SetupAIServiceReadiness::AuthenticationError(
            "Credential store is unavailable".to_string(),
        );

        assert_eq!(
            setup_ai_runtime_readiness_json(readiness),
            serde_json::json!({
                "status": "authentication_error",
                "isReady": false,
                "error": "Credential store is unavailable",
            })
        );
    }

    #[test]
    fn parses_only_supported_integration_modes() {
        assert_eq!(
            SetupAIIntegrationMode::parse("chat").unwrap(),
            SetupAIIntegrationMode::Chat
        );
        assert_eq!(
            SetupAIIntegrationMode::parse("mcp").unwrap(),
            SetupAIIntegrationMode::Mcp
        );
        assert!(SetupAIIntegrationMode::parse("claude").is_err());
    }

    #[test]
    fn chat_requires_explicit_service_and_model() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:ClaudeService",
            Some("https://api.anthropic.com/v1"),
        );
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Chat,
            None,
            None,
            false,
        )
        .unwrap_err()
        .contains("requires an explicit AI service"));
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Chat,
            Some("test:ClaudeService"),
            None,
            false,
        )
        .unwrap_err()
        .contains("requires an explicit AI model"));
    }

    #[test]
    fn chat_rejects_an_unrouted_service_and_model_pair() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:UnsupportedService",
            Some("https://example.com/v1"),
        );
        add_test_model(
            &mut conn,
            "test:UnsupportedModel",
            "test:UnsupportedService",
        );
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Chat,
            Some("test:UnsupportedService"),
            Some("test:UnsupportedModel"),
            false,
        )
        .unwrap_err()
        .contains("no configured runtime route"));
    }

    #[test]
    fn api_service_without_a_key_remains_configurable_but_cannot_be_selected_for_chat() {
        let mut conn = setup_ai_test_db();
        add_test_remote_service_without_credentials(
            &mut conn,
            "test:ClaudeService",
            "https://api.anthropic.com/v1",
        );
        add_test_model(&mut conn, "test:ClaudeModel", "test:ClaudeService");

        assert!(validate_setup_ai_service_structure(&conn, "test:ClaudeService").is_ok());
        assert!(validate_setup_ai_service_runtime_with_local_model(
            &conn,
            "test:ClaudeService",
            false
        )
        .unwrap_err()
        .contains("requires a configured API key"));
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Chat,
            Some("test:ClaudeService"),
            Some("test:ClaudeModel"),
            false,
        )
        .unwrap_err()
        .contains("requires a configured API key"));
    }

    #[test]
    fn model_cannot_be_associated_with_a_different_service() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        add_test_service(
            &mut conn,
            "test:ClaudeService",
            Some("https://api.anthropic.com/v1"),
        );
        add_test_model(&mut conn, "test:OpenRouterModel", "test:OpenRouterService");

        assert!(
            validate_setup_ai_model(&conn, "test:OpenRouterModel", "test:ClaudeService",)
                .unwrap_err()
                .contains("is not offered by service")
        );
    }

    #[test]
    fn setup_accepts_a_configured_ontology_service_for_runtime() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:OpenRouterService",
            Some("https://openrouter.ai/api/v1"),
        );
        add_test_model(&mut conn, "test:OpenRouterModel", "test:OpenRouterService");
        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                "test:OpenRouterService",
                "foundation:configuredModel",
                Object::Iri("test:OpenRouterModel".to_string()),
            )],
            "test",
        )
        .unwrap();

        assert!(validate_setup_ai_service_runtime_with_local_model(
            &conn,
            "test:OpenRouterService",
            false
        )
        .is_ok());
    }

    #[test]
    fn setup_rejects_an_ontology_service_without_a_runtime_route() {
        let mut conn = setup_ai_test_db();
        add_test_service(
            &mut conn,
            "test:UnsupportedService",
            Some("https://example.com/v1"),
        );

        assert!(validate_setup_ai_service_structure(&conn, "test:UnsupportedService").is_ok());
        assert!(validate_setup_ai_service_runtime_with_local_model(
            &conn,
            "test:UnsupportedService",
            false
        )
        .unwrap_err()
        .contains("no configured runtime route"));
    }

    #[test]
    fn setup_rejects_a_credentialless_service_without_a_local_runtime_model() {
        let mut conn = setup_ai_test_db();
        add_test_service(&mut conn, "test:UnconfiguredLocalService", None);

        assert!(
            validate_setup_ai_service_structure(&conn, "test:UnconfiguredLocalService").is_ok()
        );
        assert!(validate_setup_ai_service_runtime_with_local_model(
            &conn,
            "test:UnconfiguredLocalService",
            false
        )
        .unwrap_err()
        .contains("no configured local runtime model"));
    }

    #[test]
    fn packaged_splash_is_optional_idempotent_and_never_becomes_the_default() {
        use crate::ai::local::splash::QWEN;
        use crate::core_ontology::ai_services::{offer_installed_splash, LOCAL_GEMMA_E4B};
        let mut conn = setup_ai_test_db();
        let service = "test:LocalService";
        let old = "test:LocalModel";
        Class::new("foundation:Status")
            .assert(
                &mut conn,
                ClassType::OwlClass,
                "Status",
                "https://example.com/icon.svg",
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:hasStatus")
            .assert(
                &mut conn,
                PropertyType::ObjectProperty,
                "Status",
                None,
                &["foundation:AIModel"],
                Some("foundation:Status"),
                None,
                "test",
            )
            .unwrap();
        Property::new("foundation:modelIdentifier")
            .assert(
                &mut conn,
                PropertyType::DatatypeProperty,
                "Identifier",
                None,
                &["foundation:AIModel"],
                Some("xsd:string"),
                None,
                "test",
            )
            .unwrap();
        Individual::new("foundation:Completed")
            .assert_without_icon(&mut conn, "foundation:Status", "Completed", "test")
            .unwrap();
        add_test_service(&mut conn, service, None);
        Individual::new(old)
            .assert_without_icon(&mut conn, "foundation:AIModel", "Gemma", "test")
            .unwrap();
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(old, "foundation:offeredBy", Object::Iri(service.into())),
                Triple::new(
                    old,
                    "foundation:modelIdentifier",
                    Object::Literal {
                        value: LOCAL_GEMMA_E4B.into(),
                        datatype: Some("xsd:string".into()),
                        language: None,
                    },
                ),
                Triple::new(
                    service,
                    "foundation:configuredModel",
                    Object::Iri(old.into()),
                ),
            ],
            "test",
        )
        .unwrap();
        let offered = |conn: &crate::owl::Connection| {
            Individual::find_by_class_and_properties(
                conn,
                "foundation:AIModel",
                &[("foundation:modelIdentifier", QWEN)],
            )
            .unwrap()
        };
        offer_installed_splash(&mut conn, false).unwrap();
        assert!(offered(&conn).is_empty());
        offer_installed_splash(&mut conn, true).unwrap();
        offer_installed_splash(&mut conn, true).unwrap();
        let ids = offered(&conn);
        assert_eq!(ids.len(), 1);
        let choice = &ids[0];
        assert_eq!(
            get_setup_ai_model_for_service(&conn, service)
                .unwrap()
                .as_deref(),
            Some(old)
        );
        validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Chat,
            Some(service),
            Some(choice),
            true,
        )
        .unwrap();
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Chat,
            Some(service),
            Some(choice),
            false
        )
        .is_err());
        assert_eq!(
            get_setup_ai_model_for_service(&conn, service)
                .unwrap()
                .as_deref(),
            Some(old)
        );
        assert!(super::check_optional_package(&conn, service, choice, false).is_err());
        assert!(super::check_optional_package(&conn, service, old, false).is_ok());
        assert!(super::check_optional_package(&conn, service, choice, true).is_ok());
        add_test_service(&mut conn, "test:Remote", Some("https://example.com/v1"));
        assert!(super::check_optional_package(&conn, "test:Remote", choice, true).is_err());
        assert_eq!(
            get_setup_ai_model_for_service(&conn, service)
                .unwrap()
                .as_deref(),
            Some(old)
        );
        super::set_setup_ai_model_for_service(&mut conn, service, choice).unwrap();
        assert_eq!(
            get_setup_ai_model_for_service(&conn, service)
                .unwrap()
                .as_ref(),
            Some(choice)
        );
        offer_installed_splash(&mut conn, false).unwrap();
        assert_eq!(
            get_setup_ai_model_for_service(&conn, service)
                .unwrap()
                .as_ref(),
            Some(choice)
        );
        assert_eq!(offered(&conn), ids);
    }

    #[test]
    fn setup_accepts_a_local_service_offering_the_runtime_model() {
        let mut conn = setup_ai_test_db();
        add_test_service(&mut conn, "test:LocalService", None);
        Individual::new("test:LocalModel")
            .assert_without_icon(&mut conn, "foundation:AIModel", "Local model", "test")
            .unwrap();
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:LocalModel",
                    "foundation:offeredBy",
                    Object::Iri("test:LocalService".to_string()),
                ),
                Triple::new(
                    "test:LocalModel",
                    "foundation:modelIdentifier",
                    Object::Literal {
                        value: crate::commands::local_model::MODEL_IDENTIFIER.to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
                Triple::new(
                    "test:LocalService",
                    "foundation:configuredModel",
                    Object::Iri("test:LocalModel".to_string()),
                ),
            ],
            "test",
        )
        .unwrap();

        assert_eq!(
            setup_ai_service_readiness(
                &conn,
                &Individual::get(&conn, "test:LocalService")
                    .unwrap()
                    .unwrap(),
                false,
            )
            .unwrap(),
            SetupAIServiceReadiness::NeedsLocalModel
        );
        assert!(validate_setup_ai_service_runtime_with_local_model(
            &conn,
            "test:LocalService",
            false
        )
        .unwrap_err()
        .contains("Local model file is unavailable"));
        assert!(validate_setup_ai_service_runtime_with_local_model(
            &conn,
            "test:LocalService",
            true
        )
        .is_ok());
    }

    #[test]
    fn setup_reports_an_unknown_service_as_not_found() {
        let conn = setup_ai_test_db();

        assert!(
            validate_setup_ai_service_structure(&conn, "test:MissingService")
                .unwrap_err()
                .contains("not found")
        );
    }

    #[test]
    fn mcp_rejects_chat_service_or_model() {
        let conn = crate::eavto::test_helpers::setup_test_db();
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Mcp,
            Some("test:ClaudeService"),
            None,
            false,
        )
        .unwrap_err()
        .contains("must not include a Chat service or model"));
        assert!(validate_setup_ai_selection_with_local_model(
            &conn,
            SetupAIIntegrationMode::Mcp,
            None,
            None,
            false,
        )
        .is_ok());
    }

    #[test]
    fn model_catalog_continuations_keep_the_original_snapshot() {
        assert_eq!(resolve_setup_model_snapshot(0, None, 12).unwrap(), 12);
        assert_eq!(resolve_setup_model_snapshot(50, Some(12), 18).unwrap(), 12);
        assert!(resolve_setup_model_snapshot(50, None, 18).is_err());
        assert!(resolve_setup_model_snapshot(-1, Some(12), 18).is_err());
        assert!(resolve_setup_model_snapshot(50, Some(19), 18).is_err());
    }

    #[test]
    fn model_catalog_pages_remain_stable_when_new_models_are_added() {
        let mut conn = setup_ai_test_db();
        add_test_service(&mut conn, "test:LocalService", None);
        let initial_models = [("test:ModelA", "Alpha"), ("test:ModelB", "Bravo")]
            .map(|(iri, label)| {
                [
                    Triple::new(
                        iri,
                        "foundation:offeredBy",
                        Object::Iri("test:LocalService".to_string()),
                    ),
                    Triple::new(
                        iri,
                        "rdfs:label",
                        Object::Literal {
                            value: label.to_string(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        },
                    ),
                ]
            })
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        crate::eavto::store::assert_triples(&mut conn, &initial_models, "test").unwrap();

        let snapshot_tx = crate::owl::current_snapshot_tx(&conn).unwrap();
        let first_page = crate::owl::list_ai_models_as_of(
            &conn,
            Some("test:LocalService"),
            "foundation:offeredBy",
            "rdf:type",
            "foundation:AIModel",
            "foundation:isDefaultModel",
            "rdfs:label",
            "foundation:modelIdentifier",
            "foundation:modelVersion",
            "rdfs:comment",
            snapshot_tx,
            1,
            0,
        )
        .unwrap();
        assert!(first_page.1);
        assert_eq!(first_page.0[0].subject, "test:ModelA");

        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    "test:Model0",
                    "foundation:offeredBy",
                    Object::Iri("test:LocalService".to_string()),
                ),
                Triple::new(
                    "test:Model0",
                    "rdfs:label",
                    Object::Literal {
                        value: "0 New model".to_string(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    },
                ),
            ],
            "test",
        )
        .unwrap();

        let second_page = crate::owl::list_ai_models_as_of(
            &conn,
            Some("test:LocalService"),
            "foundation:offeredBy",
            "rdf:type",
            "foundation:AIModel",
            "foundation:isDefaultModel",
            "rdfs:label",
            "foundation:modelIdentifier",
            "foundation:modelVersion",
            "rdfs:comment",
            snapshot_tx,
            1,
            1,
        )
        .unwrap();
        assert!(!second_page.1);
        assert_eq!(second_page.0[0].subject, "test:ModelB");
    }
}
