use crate::ai::{functions::ToolResult, ToolCall};
use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};
use crate::owl::{get_iri_property, get_literal_property, is_instance_of, Connection};
use serde_json::json;

pub(super) const ROUTING_MODEL: &str = "foundation-routing";

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798424593827
pub(super) fn plan(
    conn: &Connection,
    agent: &str,
    text: &str,
) -> Result<Option<ToolCall>, String> {
    if !is_direct_widget_request(text) {
        return Ok(None);
    }

    let key = format!("widgetDesignDelegate:{agent}");
    let settings = crate::eavto::query::get_by_predicate_literal_value(
        conn, "foundation:settingKey", &key,
    ).map_err(|error| error.to_string())?;
    let mut matching = settings.triples.iter().filter(|triple| {
        is_instance_of(conn, &triple.subject, "foundation:SoftwareSetting")
    });
    let Some(setting) = matching.next() else {
        return Ok(None);
    };
    if matching.next().is_some() {
        return Err("Há mais de um especialista de widgets configurado para este agente.".into());
    }
    if get_iri_property(conn, &setting.subject, "foundation:hasStatus")
        .map_err(|error| error.to_string())?.as_deref() != Some("foundation:Completed")
    {
        return Ok(None);
    }
    let target = get_literal_property(conn, &setting.subject, "foundation:settingValue")
        .map_err(|error| error.to_string())?
        .filter(|value| !value.trim().is_empty())
        .ok_or("A configuração do especialista de widgets não tem um IRI.")?;
    let request = super::focus::explicit_new_topic(text).unwrap_or(text).trim();
    let title = request.lines().next().unwrap_or(request);

    Ok(Some(ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: "delegate_task".into(),
        input: json!({
            "agent_iri": target,
            "objective_iri": null,
            "reason": "Delegar revisão do widget",
            "instruction": text.trim(),
            "expected_result": format!("{title}\n\nApresente evidência para cada entrega solicitada e preserve quantidade, agrupamento, autorização e dados existentes.")
        }),
    }))
}

fn is_direct_widget_request(text: &str) -> bool {
    let request = super::focus::explicit_new_topic(text).unwrap_or(text).trim();
    let lower = request.to_lowercase();
    let mut tokens = lower.split(|character: char| !character.is_alphanumeric()).filter(|word| !word.is_empty());
    let Some(action) = tokens.next() else { return false; };
    if !matches!(action, "ajusta" | "ajuste" | "aplica" | "aplique" | "atualiza" | "atualize"
        | "cria" | "crie" | "muda" | "mude" | "reorganiza" | "reorganize" | "revisa" | "revise"
        | "troca" | "troque")
    {
        return false;
    }
    // Keep requests with an implicit target or advisory wording in the normal chat path.
    !request.contains('?')
        && !["sem delegar", "não delegue", "não delegar"].iter().any(|phrase| lower.contains(phrase))
        && tokens.take(4).any(|word| matches!(word, "widget" | "widgets"))
        && request.split_whitespace().any(|word| {
            let candidate = word.trim_matches(|character: char| {
                !character.is_alphanumeric() && character != '_' && character != '-'
            });
            candidate.split_once(':').is_some_and(|(prefix, suffix)| {
                !prefix.is_empty() && suffix.starts_with(char::is_alphanumeric)
            })
        })
}

pub(super) fn latest_receipt(history: &[AIConversationMessage]) -> Option<String> {
    let [.., sender, result] = history else { return None; };
    if sender.role != "assistant" || sender.model.as_deref() != Some(ROUTING_MODEL) || result.role != "user" {
        return None;
    }
    let [ContentBlock::ToolUse { id, name, .. }] = sender.content.as_slice() else { return None; };
    if name != "delegate_task" {
        return None;
    }
    result.content.iter().any(|block| {
        matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == id)
    }).then(|| receipt(&result.content, id))
}

fn receipt(blocks: &[ContentBlock], call_id: &str) -> String {
    for block in blocks {
        let ContentBlock::ToolResult { tool_use_id, content, is_error, .. } = block else { continue; };
        if tool_use_id != call_id {
            continue;
        }
        if let Ok(result) = serde_json::from_str::<ToolResult>(content) {
            if result.success && *is_error == Some(false) {
                if let Some(task) = result.result.as_ref()
                    .and_then(|value| value["results"][0]["iri"].as_str())
                    .filter(|iri| !iri.is_empty())
                {
                    return format!("Encaminhei a tarefa `{task}` ao especialista de widgets. O resultado volta nesta conversa.");
                }
            }
        }
        break;
    }
    "A ferramenta não confirmou o envio da tarefa ao especialista de widgets. Consulte o resultado da chamada para verificar o motivo.".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{Object, Triple};

    const REQUEST: &str = "mudando de assunto… aplica kanban no widget do foundation:Project ao invés destas listas, vai ficar mais claro. Um kanban para cada classe";

    #[test]
    fn opted_in_widget_request_creates_one_task_and_preserves_each_class() {
        let mut conn = crate::ai::functions::delegation::fixture();
        assert!(plan(&conn, "test:nova", REQUEST).unwrap().is_none());
        let iri = |s, p, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let literal = |s, p, value: &str| Triple::new(s, p, Object::Literal {
            value: value.into(), datatype: Some("xsd:string".into()), language: None,
        });
        crate::owl::assert_raw_triples_with_tx(&mut conn, &[
            iri("test:widget-route", "rdf:type", "foundation:SoftwareSetting"),
            iri("test:widget-route", "foundation:hasStatus", "foundation:Completed"),
            literal("test:widget-route", "foundation:settingKey", "widgetDesignDelegate:test:nova"),
            literal("test:widget-route", "foundation:settingValue", "test:widget-designer"),
        ], "test").unwrap();

        for ignored in [
            "O widget tem Kanban?",
            "Não aplique Kanban no widget.",
            "Aplique Kanban no widget sem delegar.",
            "Revise a feature do projeto.",
            "Aplique Kanban no widget aberto.",
            "Revise a resposta que falava sobre o widget de foundation:Project.",
        ] {
            assert!(plan(&conn, "test:nova", ignored).unwrap().is_none(), "{ignored}");
        }
        let started = std::time::Instant::now();
        let call = plan(&conn, "test:nova", REQUEST).unwrap().unwrap();
        let planned = started.elapsed();
        assert_eq!(call.input["instruction"], REQUEST);
        assert_eq!(call.input["agent_iri"], "test:widget-designer");
        assert!(call.input["objective_iri"].is_null());
        let id = call.id.clone();
        let blocks = crate::commands::chat::response_content_to_blocks("", &[call], &[]).unwrap();
        let [ContentBlock::ToolUse { input, reason, .. }] = blocks.as_slice() else {
            panic!("expected one delegation");
        };
        assert!(reason.is_some());
        let invoke = |conn: &mut Connection| crate::ai::functions::delegation::create(
            conn, "test:conversation", "test:assistant", "test:user", input, None,
        );
        let result = invoke(&mut conn);
        let delegated = started.elapsed();
        assert!(result.success, "{:?}", result.error);
        let task = result.result.as_ref().unwrap()["results"][0]["iri"].as_str().unwrap();
        let repeated = invoke(&mut conn);
        let repeated = &repeated.result.as_ref().unwrap()["results"][0];
        assert_eq!(repeated["iri"], task);
        assert_eq!(repeated["reused"], true);

        let result_block = |content, is_error| ContentBlock::ToolResult {
            tool_use_id: id.clone(), content, is_error: Some(is_error), duration_ms: None,
        };
        let message = |role: &str, model: Option<&str>, content| AIConversationMessage {
            iri: format!("test:{role}"), role: role.into(), content, timestamp: 0,
            token_count: None, model: model.map(str::to_owned), stop_reason: None,
            input_tokens: None, output_tokens: None, tool_result_refs: Vec::new(),
        };
        let sender = message("assistant", Some(ROUTING_MODEL), blocks);
        let success = message("user", None, vec![result_block(serde_json::to_string(&result).unwrap(), false)]);
        let failed = message("user", None, vec![result_block("tool rejected".into(), true)]);
        assert!(latest_receipt(&[sender.clone(), success]).unwrap().contains(task));
        eprintln!("widget fixture: plan_ms={:.2} task_ms={:.2} receipt_ms={:.2}",
            planned.as_secs_f64() * 1000.0, delegated.as_secs_f64() * 1000.0,
            started.elapsed().as_secs_f64() * 1000.0);
        assert!(latest_receipt(&[sender, failed]).unwrap().contains("não confirmou"));
    }
}
