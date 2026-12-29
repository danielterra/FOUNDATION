// @solution foundation:Solution_1798564647382
//! Versioned per-service/model limits. A route may tighten its model's limits.
//! Existing model values and agent preferences are never written by this module.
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
    let model_key = key(service, model, &id, None);
    let get = |p| -> Result<Option<u32>, String> {
        let obj = Individual::first_property_value_as_of(
            conn,
            model,
            p,
            owl::current_snapshot_tx(conn).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Ok(obj
            .and_then(|x| match x {
                Object::Integer(n) => u32::try_from(n).ok(),
                Object::Literal { value, .. } => value.parse().ok(),
                _ => None,
            })
            .filter(|&n| n > 0))
    };
    // The seed describes contextWindow as INPUT. Older OpenRouter imports
    // stored context_length under maxInputTokens. Do not infer a shared cap.
    let legacy_input = get("foundation:maxInputTokens")?;
    let legacy_window = get("foundation:contextWindow")?;
    let declared = read(conn, &model_key)?.constrain(Limits {
        input: minimum(legacy_input, legacy_window),
        ..Default::default()
    });
    Ok(Profile {
        configured: read(conn, &route)?,
        declared,
        route,
        legacy_input,
        legacy_window,
    })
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
    service: &str,
    model: &str,
    id: &str,
    total: u32,
) -> Result<(), String> {
    write(
        conn,
        service,
        &key(service, model, id, None),
        Limits {
            shared: Some(total),
            ..Default::default()
        },
    )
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
