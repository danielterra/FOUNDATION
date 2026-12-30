use super::super::log_backend;
use super::trace::{make_step, TraceStep};
use crate::ai::functions::{
    execute_async_tool, execute_read_only_tool, is_async_tool, is_read_only_tool, ToolCall,
};
use crate::commands::chat_storage::{create_message, create_message_with_result_refs, AIConversationMessage, ContentBlock};
use crate::owl::DbExecutor;
use tauri::Emitter;

// @ac foundation:AcceptanceCriterion_1798555052541
// Both normal and recovered batches check the actual scope. An earlier tool
// result (including an old exploration refusal) cannot change permissions.
pub(super) fn chat_tool_allowed(scope: &crate::ai::tool_scope::Scope, name: &str) -> bool {
    scope.chat_allows(name)
        && (matches!(name, "ask_question" | "delegate_task") || scope.catalog_allows(name))
}


// @story foundation:UserStory_1780070472153
// @ac foundation:AcceptanceCriterion_1780782291101
// Only a short, public action may cross the status event boundary. Never use
// arguments, return values or reasoning as a fallback for a missing label.
pub(crate) fn safe_action_label(reason: &str) -> Option<String> {
    if reason.len() > 160 || reason.chars().any(char::is_control) {
        return None;
    }
    let mut words = reason.split_whitespace();
    let verb = words.next()?.to_lowercase();
    let action = match verb.as_str() {
        "buscar" | "buscando" => "Buscando",
        "consultar" | "consultando" => "Consultando",
        "detalhar" | "detalhando" => "Detalhando",
        "listar" | "listando" => "Listando",
        "inspecionar" | "inspecionando" => "Inspecionando",
        "ler" | "lendo" => "Lendo",
        "localizar" | "localizando" => "Localizando",
        "pesquisar" | "pesquisando" => "Pesquisando",
        "verificar" | "verificando" => "Verificando",
        "confirmar" | "confirmando" => "Confirmando",
        "conferir" | "conferindo" => "Conferindo",
        "analisar" | "analisando" => "Analisando",
        "abrir" | "abrindo" => "Abrindo",
        "atualizar" | "atualizando" => "Atualizando",
        "criar" | "criando" => "Criando",
        "organizar" | "organizando" => "Organizando",
        "executar" | "executando" => "Executando",
        "registrar" | "registrando" => "Registrando",
        "delegar" | "delegando" => "Delegando",
        "encaminhar" | "encaminhando" => "Encaminhando",
        "preparar" | "preparando" => "Preparando",
        "comparar" | "comparando" => "Comparando",
        _ => return None,
    };
    // Unknown free-form fragments may be names or identifiers. Use the human
    // operation fallback in that case. A project version is the one numeric form.
    const PUBLIC_WORDS: &str = concat!(
        "a o os as um uma uns umas ao aos à às na no nas nos para com em por pelo pela das dos da do ",
        "de e seus suas seu sua meu minha meus minhas atual atuais anterior anteriores ativo ativa ",
        "ativos ativas recente recentes pendente pendentes último últimos última últimas mais novo ",
        "nova novos novas resumo andamento situação estado progresso detalhes informações vínculos ",
        "relações resultados dados itens lista tarefa tarefas registro registros objetivo objetivos ",
        "projeto projetos versão lançamento organização entregas entrega etapa etapas planejamento ",
        "plano planos ação ações execução trabalho trabalhos histórico contexto conversa conversas ",
        "mensagens mensagem documento documentos arquivo arquivos conteúdo anexo anexos texto trecho ",
        "trechos página páginas estrutura campos campo esquema classe classes propriedades propriedade ",
        "referência referências cadastro cadastros duplicados duplicatas pessoas contatos datas data ",
        "período relatório relatórios valores totais despesas obrigações pagamentos orçamento ",
        "orçamentos saldo contas extrato retorno resposta solicitação pedido agente especialista ",
        "especialistas responsável equipe agenda calendário disponibilidade automação automações ",
        "importação sincronização lousa painel painéis visualização quadro gráficos widget widgets ",
        "medição requisitos critérios prioridade prioridades prazos prazo configuração validação ",
        "origem destino candidatura candidaturas vagas inscrição inscrições respostas ",
    );
    let mut parts = Vec::<String>::new();
    for word in words {
        if parts.len() == 5 {
            return None;
        }
        let lower = word.to_lowercase();
        if PUBLIC_WORDS
            .split_ascii_whitespace()
            .any(|item| item == lower)
        {
            parts.push(lower);
        } else if matches!(
            parts.last().map(String::as_str),
            Some("projeto" | "versão" | "entregas" | "planejamento")
        ) && lower
            .strip_prefix('v')
            .is_some_and(|v| (1..=3).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
        {
            parts.push(lower.to_ascii_uppercase());
        } else {
            return None;
        }
    }
    let article = match parts.first()?.as_str() {
        "projeto" | "arquivo" | "objetivo" | "pedido" | "relatório" | "planejamento"
        | "andamento" => "o ",
        "objetivos" | "registros" | "dados" | "resultados" => "os ",
        "organização" | "estrutura" | "tarefa" | "lousa" | "situação" => "a ",
        "tarefas" | "entregas" | "informações" => "as ",
        _ => "",
    };
    let caption = format!("{action} {article}{}", parts.join(" "));
    (caption.chars().count() <= 48).then_some(caption)
}
pub(super) fn initiating_user_message(history: &[AIConversationMessage]) -> Option<&str> {
    history.iter().rev().find(|message| {
        message.role == "user" && message.content.iter().any(|block| {
            matches!(block, ContentBlock::Text { .. } | ContentBlock::Image { .. })
        })
    }).map(|message| message.iri.as_str())
}

/// Returns `(tool_result_msg_iri, tool_result_msg, steps)`.
/// `tool_result_msg` is the in-memory message built from tool results — callers can
/// append it to their history cache without an additional DB read.
pub(super) async fn execute_tools_from_message(
    executor: &DbExecutor,
    app: &tauri::AppHandle,
    cancellation: &super::AiCancellationState,
    conversation_id: &str,
    assistant_message: &AIConversationMessage,
    user_message_iri: Option<&str>,
    collect_result_refs: bool,
    scope: &crate::ai::tool_scope::Scope,
) -> Result<(String, AIConversationMessage, Vec<TraceStep>), String> {
    // @story foundation:UserStory_1776116364666
    // @ac foundation:AcceptanceCriterion_1780780684036
    let has_any_tool_use = assistant_message
        .content
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolUse { .. }));

    if !has_any_tool_use {
        return Err("No tool use blocks found in message".to_string());
    }

    let tool_use_ids: Vec<String> = assistant_message
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();

    // Guard against storing duplicate tool_results for the same tool_use_id.
    // This can happen when the recovery path re-executes tools that already ran.
    // Single JOIN query per tool_use_id avoids loading all conversation messages (N+1).
    let conv_id_check = conversation_id.to_string();
    let single = tool_use_ids.len() == 1;
    let ids_to_check = tool_use_ids;
    let existing_iri = executor
        .read(move |conn| {
            let found = ids_to_check.iter().find_map(|id| {
                crate::core_ontology::chat::find_tool_result_message_iri(conn, id, &conv_id_check)
            });
            Ok(found)
        })
        .await?;

    if let Some(iri) = existing_iri {
        log_backend(
            "warn",
            &format!(
                "[CHAT] Skipping duplicate tool_result — results already stored in: {}",
                iri
            ),
        );
        let empty_msg = AIConversationMessage {
            tool_result_refs: Vec::new(),
            iri: iri.clone(),
            role: "user".to_string(),
            content: Vec::new(),
            timestamp: chrono::Utc::now().timestamp_millis(),
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
        };
        return Ok((iri, empty_msg, Vec::new()));
    }

    let mut tool_results = Vec::new();
    let mut trace_steps = Vec::new();

    for block in &assistant_message.content {
        if let ContentBlock::ToolUse {
            id,
            name,
            input,
            reason,
        } = block
        {
            if !chat_tool_allowed(scope, name) {
                let error = "Tool is not available in this scope.";
                trace_steps.push(make_step(0, name, input, error, true, 0));
                tool_results.push(ContentBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content: error.to_string(),
                    is_error: Some(true),
                    duration_ms: Some(0),
                });
                continue;
            }
            if name == "ask_question" {
                if let Err(error) = super::structured_question::validate(input) {
                    trace_steps.push(make_step(0, name, input, error, true, 0));
                    tool_results.push(ContentBlock::ToolResult {
                        tool_use_id: id.clone(),
                        content: error.into(),
                        is_error: Some(true),
                        duration_ms: Some(0),
                    });
                }
                continue; // a valid question is answered via UI
            }
            if reason.is_none() && name != "delegate_task" {
                let err_msg = "Missing required 'reason' field. Every tool call MUST include a 'reason' field with a ≤6 word PT-BR description of your intent. Retry the same tool call but include the 'reason' field this time.";
                log_backend(
                    "warn",
                    &format!(
                        "[ENGINE] tool '{}' rejected: missing 'reason' (id={})",
                        name, id
                    ),
                );
                trace_steps.push(make_step(0, name, input, err_msg, true, 0));
                tool_results.push(ContentBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content: err_msg.to_string(),
                    is_error: Some(true),
                    duration_ms: Some(0),
                });
                continue;
            }
            if let Some(event) = cancellation.activity(
                conversation_id, "tool", name, reason.as_deref(), None,
            ) {
                app.emit("ai-status", event).ok();
            }
            let start = std::time::Instant::now();
            log_backend(
                "info",
                &format!("[ENGINE] tool '{}' started (id={})", name, id),
            );
            let (content, is_error) = if name == "delegate_task" {
                execute_delegation(executor, app, conversation_id, &assistant_message.iri, user_message_iri, input, single, reason.is_some()).await
            } else {
                execute_tool(executor, app, conversation_id, name, input,
                    scope.chat_allows("describe_individual") && scope.catalog_allows("describe_individual")).await
            };
            if name == "assert_individual" && !is_error {
                if let Ok(result) = serde_json::from_str::<serde_json::Value>(&content) {
                    for task in created_iris(&result) {
                        if let Err(error) = super::focus::bind_task_origin(
                            executor, conversation_id, task, &assistant_message.iri
                        ).await {
                            // The tool already ran. Never retry its effect for a metadata error.
                            log_backend("warn", &format!("[CHAT] Could not link task focus: {error}"));
                        }
                    }
                }
            }
            let duration_ms = start.elapsed().as_millis() as u64;
            log_backend(
                "info",
                &format!(
                    "[ENGINE] tool '{}' finished in {}ms (error={}, result_len={})",
                    name,
                    duration_ms,
                    is_error,
                    content.len()
                ),
            );

            trace_steps.push(make_step(0, name, input, &content, is_error, duration_ms));

            tool_results.push(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content,
                is_error: Some(is_error),
                duration_ms: Some(duration_ms),
            });
        }
    }

    if tool_results.is_empty() {
        let empty_msg = AIConversationMessage {
            tool_result_refs: Vec::new(),
            iri: assistant_message.iri.clone(),
            role: "user".to_string(),
            content: Vec::new(),
            timestamp: chrono::Utc::now().timestamp_millis(),
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
        };
        return Ok((assistant_message.iri.clone(), empty_msg, trace_steps));
    }

    // Validation failures also produce tool results, even when nothing was executed.
    if tool_results.iter().any(|block| matches!(block,
        ContentBlock::ToolResult { is_error: Some(true), .. }
    )) {
        app.emit("chat-avatar-feedback", serde_json::json!({
            "conversationId": conversation_id, "type": "tool-error",
        })).ok();
    }

    let (iri, tool_result_refs) = if collect_result_refs {
        create_message_with_result_refs(executor, conversation_id, "user", tool_results.clone()).await?
    } else {
        let iri = create_message(executor, conversation_id, "user", tool_results.clone(), None, None, None).await?;
        (iri, Vec::new())
    };

    let tool_result_msg = AIConversationMessage {
        tool_result_refs,
        iri: iri.clone(),
        role: "user".to_string(),
        content: tool_results,
        timestamp: chrono::Utc::now().timestamp_millis(),
        token_count: None,
        model: None,
        stop_reason: None,
        input_tokens: None,
        output_tokens: None,
    };

    app.emit(
        "chat-message-added",
        serde_json::json!({"conversationId": conversation_id}),
    )
    .ok();
    Ok((iri, tool_result_msg, trace_steps))
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798410424454
fn created_iris(result: &serde_json::Value) -> Vec<&str> {
    if let Some(iri) = result.get("iri").and_then(|v| v.as_str()) {
        return vec![iri];
    }
    result.get("results").and_then(|v| v.as_array()).into_iter().flatten()
        .flat_map(created_iris).collect()
}

#[cfg(test)]
mod created_iris_tests {
    #[test]
    fn batch_and_single_results_return_only_created_ids() {
        let result = serde_json::json!({"operationsCompleted": 3, "results": [
            {"iri": "test:one"}, null, {"results": [{"iri": "test:two"}]}
        ]});
        assert_eq!(super::created_iris(&result), ["test:one", "test:two"]);
        assert!(super::created_iris(&serde_json::json!({"other": "test:unrelated"})).is_empty());
    }
}

async fn execute_delegation(
    executor: &DbExecutor,
    app: &tauri::AppHandle,
    conversation: &str,
    assistant_message: &str,
    user_message: Option<&str>,
    input: &serde_json::Value,
    single: bool,
    has_reason: bool,
) -> (String, bool) {
    let Some(user_message) = user_message else {
        return ("Delegation requires an originating user message.".into(), true);
    };
    let (conversation, assistant_message, user_message, input, app) =
        (conversation.to_owned(), assistant_message.to_owned(), user_message.to_owned(), input.clone(), app.clone());
    let manual = super::retry_trace::current_dispatch();
    match executor.write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
        use tauri::Manager;
        if manual.is_some() && app.state::<super::AiCancellationState>().is_cancelled(&conversation) {
            return Err("Retry cancelled before dispatch.".into());
        }
        let result = crate::ai::functions::delegation::retry::dispatch_with_manual(
            conn, &conversation, &assistant_message, &user_message, &input, single, has_reason, Some(&app),
            manual.as_ref(),
        );
        serde_json::to_string(&result).map_err(|error| error.to_string())
    }).await {
        Ok(json) => {
            let is_error = serde_json::from_str::<crate::ai::functions::ToolResult>(&json)
                .map_or(true, |result| !result.success);
            (json, is_error)
        }
        Err(error) => (error, true),
    }
}

async fn execute_tool(
    executor: &DbExecutor,
    app: &tauri::AppHandle,
    conversation_id: &str,
    name: &str,
    input: &serde_json::Value,
    can_describe: bool,
) -> (String, bool) {
    let call = ToolCall {
        name: name.to_string(),
        arguments: input.clone(),
    };

    let app_clone = app.clone();
    let conv_id = conversation_id.to_string();
    let result_json = if is_async_tool(name) {
        match serde_json::to_string(&execute_async_tool(&call, Some(&app_clone)).await) {
            Ok(json) => json,
            Err(e) => return (format!("{{\"success\":false,\"error\":\"{}\"}}", e), true),
        }
    } else if is_read_only_tool(name) {
        // Chat tool calls used to send every synchronous tool through the
        // serialized writer, including searches and other read-only tools.
        // A slow read could then block a user-priority write such as Retry.
        // Match the MCP path: prepare global search candidates outside the DB
        // read closure, then execute the read tool on the concurrent read pool.
        let candidates = if name == "search" {
            crate::ai::functions::individual::prepare_search_candidates(&call.arguments).await
        } else {
            None
        };
        let tool_name = name.to_string();
        match executor
            .read(move |conn| -> Result<String, String> {
                let result = if tool_name == "search" {
                    match candidates {
                        Some(candidates) => {
                            crate::ai::functions::individual::search_with_candidates(
                                conn,
                                &call.arguments,
                                Some(candidates),
                            )
                        }
                        None => execute_read_only_tool(conn, &call),
                    }
                } else {
                    crate::ai::functions::execute_agent_read(conn, &call, can_describe)
                };
                serde_json::to_string(&result).map_err(|e| e.to_string())
            })
            .await
        {
            Ok(json) => json,
            Err(e) => return (format!("{{\"success\":false,\"error\":\"{}\"}}", e), true),
        }
    } else {
        match executor
            .write(move |conn| {
                let result = crate::ai::functions::execute_tool(
                    conn,
                    &call,
                    Some(&app_clone),
                    Some(&conv_id),
                );
                serde_json::to_string(&result).map_err(|e| e.to_string())
            })
            .await
        {
            Ok(json) => json,
            Err(e) => return (format!("{{\"success\":false,\"error\":\"{}\"}}", e), true),
        }
    };

    let tool_result: crate::ai::functions::ToolResult = match serde_json::from_str(&result_json) {
        Ok(r) => r,
        Err(e) => return (format!("{{\"success\":false,\"error\":\"{}\"}}", e), true),
    };

    if tool_result.success {
        // For read_binary_file / read_pdf_page, convert image/PDF results to a content-block
        // array so Claude receives a proper vision/document block instead of raw base64 text.
        // read_binary_file inlines the bytes as `data`; read_pdf_page persists to disk and
        // returns `page_path` — load lazily from disk so the JSON tool result stays small.
        if name == "read_binary_file" || name == "read_pdf_page" {
            if let Some(ref result) = tool_result.result {
                let media_type = result["media_type"].as_str().unwrap_or("");
                let inline = result["data"].as_str().unwrap_or("");
                let from_path = result["page_path"].as_str().unwrap_or("");
                let data: String = if !inline.is_empty() {
                    inline.to_string()
                } else if !from_path.is_empty() {
                    use base64::Engine;
                    match std::fs::read(from_path) {
                        Ok(bytes) => base64::engine::general_purpose::STANDARD.encode(&bytes),
                        Err(e) => {
                            crate::commands::log_backend(
                                "warn",
                                &format!("{name}: could not read the generated media ({e})"),
                            );
                            return (serde_json::json!({
                                "success": false, "error": "The generated media could not be read."
                            }).to_string(), true);
                        }
                    }
                } else {
                    String::new()
                };
                if data.is_empty() && media_type == "application/pdf" {
                    return (serde_json::json!({
                        "success": false, "error": "The PDF tool returned no document data."
                    }).to_string(), true);
                }
                if !data.is_empty() {
                    if media_type.starts_with("image/") {
                        let blocks = serde_json::json!([
                            {"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}
                        ]);
                        return (serde_json::to_string(&blocks).unwrap_or_default(), false);
                    } else if media_type == "application/pdf" {
                        let blocks = serde_json::json!([
                            {"type": "document", "source": {"type": "base64", "media_type": media_type, "data": data}}
                        ]);
                        return (serde_json::to_string(&blocks).unwrap_or_default(), false);
                    }
                }
            }
        }
        let content = tool_result
            .result
            .map(|v| serde_json::to_string(&v).unwrap_or_else(|_| v.to_string()))
            .unwrap_or_default();
        (content, false)
    } else {
        (result_json, true)
    }
}
