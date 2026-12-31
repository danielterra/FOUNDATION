// @story foundation:UserStory_1798645844507
//! Responses settings are scoped to a service, catalog entry and exact model ID.
use crate::owl::{self, Connection, Individual, Object};
use serde_json::{json, Value};

pub(crate) fn options(id: &str) -> &'static [&'static str] {
    // Only expose confirmed model capabilities. Unknown models retain provider defaults.
    match id {
        "gpt-6-luna" => &["none", "low", "medium", "high", "xhigh", "max"],
        "gpt-5.6-luna" | "gpt-6-sol" | "gpt-6-astra" | "gpt-6.1-sol" | "gpt-6.1-terra"
        | "gpt-6.2-sol" | "gpt-6.2-astra" | "gpt-6.3-astra" => {
            &["low", "medium", "high", "xhigh", "max"]
        }
        _ => &[],
    }
}

fn key(service: &str, model: &str, id: &str) -> String {
    format!("openai.effort.v1.{service}.{model}.{id}")
}

fn setting(conn: &Connection, service: &str, key: &str) -> Result<Option<String>, String> {
    let mut found = None;
    for iri in owl::find_entities_with_property(conn, "foundation:appliedTo", service)
        .map_err(|e| e.to_string())?
    {
        if owl::is_instance_of(conn, &iri, "foundation:SoftwareSetting")
            && owl::get_literal_property(conn, &iri, "foundation:settingKey")
                .map_err(|e| e.to_string())?
                .as_deref()
                == Some(key)
            && owl::get_iri_property(conn, &iri, "foundation:hasStatus")
                .map_err(|e| e.to_string())?
                .as_deref()
                == Some("foundation:Completed")
        {
            if found.replace(iri).is_some() {
                return Err("Configurações de esforço duplicadas para este modelo.".into());
            }
        }
    }
    Ok(found)
}

pub(crate) fn resolve(
    conn: &Connection,
    service: &str,
    model: &str,
    id: &str,
    url: &str,
) -> Result<Option<String>, String> {
    if options(id).is_empty()
        || !url::Url::parse(url).is_ok_and(|u| u.host_str() == Some("api.openai.com"))
    {
        return Ok(None);
    }
    let Some(iri) = setting(conn, service, &key(service, model, id))? else {
        return Ok(None);
    };
    let value = owl::get_literal_property(conn, &iri, "foundation:settingValue")
        .map_err(|e| e.to_string())?;
    Ok(value.filter(|v| options(id).contains(&v.as_str())))
}

pub(crate) fn read(conn: &Connection, service: &str, model: &str) -> Result<Value, String> {
    let id = identifier(conn, service, model)?;
    let url = owl::get_literal_property(conn, service, "foundation:apiBaseUrl")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let effort = resolve(conn, service, model, &id, &url)?;
    Ok(json!({"effort":effort.as_deref().unwrap_or("auto"),"options":options(&id)}))
}

fn identifier(conn: &Connection, service: &str, model: &str) -> Result<String, String> {
    crate::commands::validate_setup_ai_model(conn, model, service)?;
    owl::get_literal_property(conn, model, "foundation:modelIdentifier")
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Modelo sem identificador.".into())
}

pub(crate) fn save(
    conn: &mut Connection,
    service: &str,
    model: &str,
    value: &str,
) -> Result<Value, String> {
    let id = identifier(conn, service, model)?;
    let levels = options(&id);
    if levels.is_empty() || (value != "auto" && !levels.contains(&value)) {
        return Err("Esforço não suportado por este modelo.".into());
    }
    let config = read(conn, service, model)?;
    if config["effort"] == value {
        return Ok(config);
    }
    let key = key(service, model, &id);
    if let Some(iri) = setting(conn, service, &key)? {
        Individual::new(&iri)
            .replace_property_literals(
                conn,
                "foundation:settingValue",
                vec![Object::Literal {
                    value: value.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "settings",
            )
            .map_err(|e| e.to_string())?;
    } else {
        let created = crate::ai::functions::individual::assert_individual_at(
            conn,
            &json!({
                "class_iri":"foundation:SoftwareSetting","label":format!("Esforço OpenAI · {id}"),
                "properties":[
                    {"property_iri":"foundation:settingKey","values":[key]},
                    {"property_iri":"foundation:settingValue","values":[value]},
                    {"property_iri":"foundation:appliedTo","values":[service]},
                    {"property_iri":"foundation:hasStatus","values":["foundation:Completed"]}
                ]
            }),
            None,
        );
        if !created.success {
            return Err(created
                .error
                .unwrap_or_else(|| "Erro ao salvar o esforço.".into()));
        }
    }
    let saved = read(conn, service, model)?;
    if saved["effort"] != value {
        return Err("Não foi possível confirmar o esforço salvo.".into());
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{openai_responses::OpenAIResponsesProvider, GenerateRequest};
    use crate::owl::Triple;

    #[tokio::test]
    async fn per_model_setting_survives_restart_and_reaches_chat_and_task_responses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("effort.db");
        let open = || {
            crate::eavto::connection::initialize_db_with_emit_deferred(
                &path,
                None::<fn(&str, Value)>,
            )
            .unwrap()
        };
        let mut conn = open();
        owl::seed_icon_library(&mut conn);
        let (service, model, id, url) = (
            "test:service",
            "test:model",
            "gpt-6-luna",
            "https://api.openai.com/v1",
        );
        let literal = |s: &str| Object::Literal {
            value: s.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        };
        owl::assert_raw_triples(
            &mut conn,
            &[
                Triple::new(
                    service,
                    "rdf:type",
                    Object::Iri("foundation:AIAPIService".into()),
                ),
                Triple::new(service, "foundation:apiBaseUrl", literal(url)),
                Triple::new(
                    service,
                    "foundation:apiKey",
                    Object::Iri("test:mock".into()),
                ),
                Triple::new(
                    "test:mock",
                    "foundation:credentialValue",
                    literal("synthetic-only"),
                ),
                Triple::new(
                    service,
                    "foundation:configuredModel",
                    Object::Iri(model.into()),
                ),
                Triple::new(
                    "test:specialist",
                    "rdf:type",
                    Object::Iri("foundation:SoftwareAgent".into()),
                ),
                Triple::new(
                    "test:specialist",
                    "foundation:usesService",
                    Object::Iri(service.into()),
                ),
                Triple::new(service, "foundation:modelCatalogStatus", literal("current")),
                Triple::new(model, "rdf:type", Object::Iri("foundation:AIModel".into())),
                Triple::new(model, "foundation:offeredBy", Object::Iri(service.into())),
                Triple::new(model, "foundation:modelIdentifier", literal(id)),
            ],
            "test",
        )
        .unwrap();
        assert_eq!(read(&conn, service, model).unwrap()["effort"], "auto");
        assert!(save(&mut conn, "test:other", model, "high").is_err());
        assert!(save(&mut conn, service, model, "unsupported").is_err());
        for _ in 0..2 {
            assert_eq!(
                save(&mut conn, service, model, "high").unwrap()["effort"],
                "high"
            );
        }
        drop(conn);
        let conn = open();
        for (s, m, i, u) in [
            ("test:else", model, id, url),
            (service, "test:else", id, url),
            (service, model, "gpt-6-sol", url),
            (service, model, id, "https://api.openai.com.invalid/v1"),
        ] {
            assert_eq!(resolve(&conn, s, m, i, u).unwrap(), None);
        }
        let effort = resolve(&conn, service, model, id, url).unwrap();
        let request = GenerateRequest {
            messages: vec![],
            max_tokens: Some(256),
            temperature: None,
            system: None,
            blackboard_context: None,
            tools: None,
            supports_web_tools: false,
            thinking: None,
            tool_choice: None,
        };
        for provider in [
            OpenAIResponsesProvider::new("test".into(), id.into(), 30),
            OpenAIResponsesProvider::new_without_request_deadline("test".into(), id.into()),
        ] {
            assert!(provider
                .request_body(&request)
                .unwrap()
                .get("reasoning")
                .is_none());
            let provider = provider.with_effort(effort.clone());
            assert_eq!(
                provider.request_body(&request).unwrap()["reasoning"]["effort"],
                "high"
            );
        }
        let db = owl::DbExecutor::new(conn, path.clone());
        let task = crate::process_automation::agent_runner::resolve_task_agent_config(
            &db,
            "test:specialist",
            None,
            |_| panic!("OpenAI model resolved as local"),
        )
        .await
        .unwrap();
        let crate::ai::AiProvider::OpenAIResponses(provider) = task.provider else {
            panic!("wrong specialist route")
        };
        let body = provider.request_body(&request).unwrap();
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["model"], id);
        db.write(move |conn| {
            assert_eq!(save(conn, service, model, "auto")?["effort"], "auto");
            assert_eq!(resolve(conn, service, model, id, url)?, None);
            Ok(String::new())
        })
        .await
        .unwrap();
        assert!(options("not-a-model").is_empty());
    }
}
