// @solution foundation:Solution_1798564647382
//! Limits declared on AIModel and optional tighter limits for a provider route.
use crate::core_ontology::ai_services::{
    MODEL_MAX_INPUT_TOKENS, MODEL_MAX_OUTPUT_TOKENS, MODEL_SHARED_CONTEXT_TOKENS,
};
use crate::owl::{self, Connection, Individual, Object};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Limits {
    pub input: Option<u32>,
    pub output: Option<u32>,
    pub shared: Option<u32>,
}
fn minimum(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    a.into_iter().chain(b).min()
}
impl Limits {
    pub fn constrain(self, other: Self) -> Self {
        Self {
            input: minimum(self.input, other.input),
            output: minimum(self.output, other.output),
            shared: minimum(self.shared, other.shared),
        }
    }
    fn validate(self) -> Result<Self, String> {
        if [self.input, self.output, self.shared].contains(&Some(0)) {
            return Err(
                "Informe um número positivo de tokens ou deixe o limite desconhecido.".into(),
            );
        }
        Ok(self)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    pub route: String,
    pub configured: Limits,
    pub declared: Limits,
    pub legacy_input: Option<u32>,
    pub legacy_window: Option<u32>,
}
impl Profile {
    pub(crate) fn effective(&self) -> Limits {
        self.declared.constrain(self.configured)
    }
}

fn key(service: &str, model: &str, identifier: &str, route: Option<(&str, &str)>) -> String {
    let bytes = serde_json::json!(["context-v1", service, model, identifier, route]).to_string();
    format!(
        "foundation:ContextSetting_{}",
        hex::encode(Sha256::digest(bytes))
    )
}
fn read(conn: &Connection, iri: &str) -> Result<Limits, String> {
    match owl::get_literal_property(conn, iri, "foundation:settingValue")
        .map_err(|e| e.to_string())?
    {
        None => Ok(Limits::default()),
        Some(x) => serde_json::from_str::<Limits>(&x)
            .map_err(|_| "Configuração de contexto inválida.".to_owned())?
            .validate(),
    }
}
pub(crate) fn profile(conn: &Connection, service: &str, model: &str) -> Result<Profile, String> {
    let property =
        |id: &str, p: &str| owl::get_literal_property(conn, id, p).map_err(|e| e.to_string());
    let id = property(model, "foundation:modelIdentifier")?.ok_or("Modelo sem identificador.")?;
    let endpoint = property(service, "foundation:apiBaseUrl")?.unwrap_or_default();
    let fallback = property(service, "foundation:fallbackModelIdentifiers")?.unwrap_or_default();
    let route = key(
        service,
        model,
        &id,
        Some((endpoint.trim_end_matches('/'), &fallback)),
    );
    let snapshot = owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?;
    let (mut declared, legacy_input, legacy_window) =
        model_limits(conn, service, model, &id, snapshot)?;
    // OpenRouter can dispatch this request to any of its configured models.
    // Unregistered identifiers do not supply a new bound.
    if endpoint.contains("openrouter.ai") {
        let fallback_models: Vec<String> = serde_json::from_str(&fallback).unwrap_or_default();
        for identifier in fallback_models
            .iter()
            .filter(|identifier| *identifier != &id)
        {
            let candidates = Individual::find_by_class_and_properties(
                conn,
                "foundation:AIModel",
                &[
                    ("foundation:modelIdentifier", identifier),
                    ("foundation:offeredBy", service),
                ],
            )
            .map_err(|error| error.to_string())?;
            for candidate in candidates {
                let (limits, _, _) = model_limits(conn, service, &candidate, identifier, snapshot)?;
                declared = declared.constrain(limits);
            }
        }
    }
    Ok(Profile {
        configured: read(conn, &route)?,
        declared,
        route,
        legacy_input,
        legacy_window,
    })
}

fn model_limits(
    conn: &Connection,
    service: &str,
    model: &str,
    identifier: &str,
    snapshot: i64,
) -> Result<(Limits, Option<u32>, Option<u32>), String> {
    let typed = |iri| {
        owl::entity_predicate_values_as_of(conn, model, iri, snapshot)
            .map_err(|error| error.to_string())
            .map(|values| {
                values
                    .into_iter()
                    .filter_map(|fact| match fact.object {
                        Object::Integer(n) => u32::try_from(n).ok().filter(|&n| n > 0),
                        _ => None,
                    })
                    .min()
            })
    };
    let legacy = |iri| {
        Individual::first_property_value_as_of(conn, model, iri, snapshot)
            .map_err(|error| error.to_string())
            .map(|value| {
                value
                    .and_then(|object| match object {
                        Object::Integer(n) => u32::try_from(n).ok(),
                        Object::Literal { value, .. } => value.parse().ok(),
                        _ => None,
                    })
                    .filter(|&n| n > 0)
            })
    };
    // The old model properties kept an input ceiling of mixed provenance.
    // Only the exact model-scoped catalog profile has shared-window provenance.
    let legacy_input = legacy("foundation:maxInputTokens")?;
    let legacy_window = legacy("foundation:contextWindow")?;
    let declared = Limits {
        input: minimum(
            typed(MODEL_MAX_INPUT_TOKENS)?,
            minimum(legacy_input, legacy_window),
        ),
        output: typed(MODEL_MAX_OUTPUT_TOKENS)?,
        shared: typed(MODEL_SHARED_CONTEXT_TOKENS)?,
    }
    .constrain(read(conn, &key(service, model, identifier, None))?);
    Ok((declared, legacy_input, legacy_window))
}

fn write(conn: &mut Connection, service: &str, key: &str, limits: Limits) -> Result<(), String> {
    let lit = |value: String| Object::Literal {
        value,
        datatype: Some("xsd:string".into()),
        language: None,
    };
    let value = serde_json::to_string(&limits.validate()?).map_err(|e| e.to_string())?;
    let setting = Individual::new(key);
    if !Individual::exists(conn, key).map_err(|e| e.to_string())? {
        let created = crate::ai::functions::individual::assert_individual_at(
            conn,
            &serde_json::json!({
                "class_iri":"foundation:SoftwareSetting","label":"Limites de contexto",
                "properties":[
                    {"property_iri":"foundation:settingKey","values":[format!("context.v1.{key}")]},
                    {"property_iri":"foundation:settingValue","values":[value]},
                    {"property_iri":"foundation:appliedTo","values":[service]},
                    {"property_iri":"foundation:hasStatus","values":["foundation:Completed"]}
                ]
            }),
            Some(key),
        );
        if !created.success {
            return Err(created
                .error
                .unwrap_or_else(|| "Não foi possível criar os limites.".into()));
        }
    } else {
        if !crate::owl::is_instance_of(conn, key, "foundation:SoftwareSetting") {
            return Err("Conflito na identidade da configuração de contexto.".into());
        }
        setting
            .replace_property_literals(
                conn,
                "foundation:settingValue",
                vec![lit(value)],
                "settings",
            )
            .map_err(|e| e.to_string())?;
    }
    if read(conn, key)? != limits {
        return Err("Não foi possível confirmar os limites de contexto.".into());
    }
    Ok(())
}

pub(crate) fn record_catalog_window(
    conn: &mut Connection,
    model: &str,
    total: u32,
) -> Result<(), String> {
    if total == 0 {
        return Ok(());
    }
    let snapshot = owl::current_snapshot_tx(conn).map_err(|error| error.to_string())?;
    if Individual::first_property_value_as_of(conn, model, MODEL_SHARED_CONTEXT_TOKENS, snapshot)
        .map_err(|error| error.to_string())?
        .is_none()
    {
        Individual::new(model)
            .add_property(
                conn,
                MODEL_SHARED_CONTEXT_TOKENS,
                vec![Object::Integer(i64::from(total))],
                "openrouter_catalog",
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub(crate) fn save(
    conn: &mut Connection,
    service: &str,
    model: &str,
    route: &str,
    limits: Limits,
) -> Result<Profile, String> {
    crate::commands::validate_setup_ai_model(conn, model, service)?;
    let before = profile(conn, service, model)?;
    if before.route != route {
        return Err("A rota mudou. Recarregue os limites do modelo.".into());
    }
    if before.configured != limits {
        write(conn, service, &before.route, limits)?;
    }
    profile(conn, service, model)
}
