mod cancellation;
pub mod compaction;
pub mod conversation;
mod avatar;
mod engine;
pub(crate) mod task_return;
pub(crate) mod history_reset;
pub(crate) mod focus;
pub(crate) mod focus_identity;
mod foundation_context;
pub(crate) mod loop_tools;
mod message_utils;
mod recovery;
pub mod retention;
mod retry_trace;
pub mod settings;
pub(crate) mod step_intent;
mod stopwords;
mod structured_question;
mod subconscious;
pub(crate) use tool_execution::safe_action_label;
mod tool_execution;
mod trace;
mod delegation_routing;
mod coordination;

pub use cancellation::{AiCancellationState, ConversationProcessingState};
pub use message_utils::message_to_api_format;
#[cfg(test)]
pub(crate) use message_utils::response_content_to_blocks;
pub use recovery::{process_conversation_queue, run_conversation_from_current_state};
use tool_execution::execute_tools_from_message;

use super::chat_attachments::PENDING_ATTACHMENTS;
use crate::owl::{DbExecutor, Individual, Object};
use base64::Engine as _;
use tauri::{Emitter, Manager, State};

use super::chat_storage::create_user_message_with_blocks;
pub use super::chat_storage::{create_user_message, load_conversation_history, ContentBlock};

use cancellation::AiCancellationState as CancellationState;
use recovery::delete_messages_from_timestamp;
use settings::{get_max_input_tokens, load_agent_config};

pub const MAX_OUTPUT_TOKENS: u32 = 64000;

/// Older local assistant messages may have stored the model's private channel in a text block.
fn filter_stored_gemma_channels(model: Option<&str>, blocks: &mut [ContentBlock]) {
    use crate::ai::local::GemmaChannels;
    use crate::commands::local_model::{MODEL_12B_IDENTIFIER, MODEL_IDENTIFIER};
    if !matches!(model, Some(MODEL_IDENTIFIER | MODEL_12B_IDENTIFIER)) {
        return;
    }
    let mut channels = GemmaChannels::default();
    let mut last_text = None;
    for block in blocks {
        if let ContentBlock::Text { text } = block {
            *text = channels.feed(text);
            last_text = Some(text);
        }
    }
    if let Some(text) = last_text {
        text.push_str(&channels.finish());
    }
}

#[test]
fn stored_gemma_text_uses_the_same_filter_across_blocks() {
    let mut blocks = vec![
        ContentBlock::Text {
            text: "<|channel>thought\nprivate".into(),
        },
        ContentBlock::Text {
            text: "<channel|>Brasília.".into(),
        },
    ];
    filter_stored_gemma_channels(
        Some(crate::commands::local_model::MODEL_12B_IDENTIFIER),
        &mut blocks,
    );
    assert!(matches!(&blocks[0], ContentBlock::Text { text } if text.is_empty()));
    assert!(matches!(&blocks[1], ContentBlock::Text { text } if text == "Brasília."));
}

pub async fn build_blackboard_context(
    executor: &crate::owl::DbExecutor,
    conversation_id: &str,
) -> Option<String> {
    let conv_id = conversation_id.to_string();
    let bb_iri = executor
        .write(move |conn| crate::commands::widget::resolve_blackboard_iri(conn, Some(&conv_id)))
        .await
        .ok()?;

    executor
        .read(move |conn| {
            let widgets = crate::commands::widget::owl_get_widgets_for_blackboard(conn, &bb_iri)
                .unwrap_or_default();

            if widgets.is_empty() {
                return Ok(None);
            }

            use std::collections::HashSet;

            let entity_iris: Vec<String> = widgets.iter().map(|w| w.entity_id.clone()).collect();

            let entity_things = crate::owl::Thing::get_batch(conn, &entity_iris);

            let entity_types =
                crate::owl::get_first_iri_property_batch(conn, &entity_iris, "rdf:type")
                    .unwrap_or_default();

            let class_iris: Vec<String> = entity_types
                .values()
                .cloned()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();

            let class_things = crate::owl::Thing::get_batch(conn, &class_iris);

            let mut lines = Vec::new();
            for w in &widgets {
                let entity_label = entity_things
                    .get(&w.entity_id)
                    .map(|t| t.label.as_str())
                    .unwrap_or_default();
                let class_iri = entity_types.get(&w.entity_id).cloned().unwrap_or_default();
                let class_label = class_things
                    .get(&class_iri)
                    .map(|t| t.label.as_str())
                    .unwrap_or_default();

                lines.push(format!(
                "- widget_type={}, class_iri={}, class_name={}, instance_iri={}, instance_name={}",
                w.widget_type, class_iri, class_label, w.entity_id, entity_label
            ));
            }

            Ok(Some(format!(
                "## Blackboard\nThe user is currently viewing the following widgets:\n{}",
                lines.join("\n")
            )))
        })
        .await
        .ok()
        .flatten()
}

pub(super) fn parse_timestamp(obj: &Object) -> Option<i64> {
    match obj {
        Object::DateTime(rfc3339) => chrono::DateTime::parse_from_rfc3339(rfc3339)
            .ok()
            .map(|dt| dt.timestamp_millis()),
        _ => None,
    }
}

#[tauri::command]
// @story foundation:UserStory_1796701884929
// @ac foundation:AcceptanceCriterion_1796701856234
pub async fn chat__cancel(
    conversation_id: String,
    compaction_execution_id: Option<u64>,
    cancellation: State<'_, CancellationState>,
) -> Result<(), String> {
    if let Some(id) = compaction_execution_id {
        compaction::cancel_compaction_execution(&conversation_id, id);
    } else {
        cancellation.cancel(&conversation_id);
    }
    Ok(())
}

/// Send a message and get AI response (with automatic tool execution loop)
#[tauri::command]
pub async fn chat__send_and_reply(
    content: String,
    latitude: Option<f64>,
    longitude: Option<f64>,
    attachment_iris: Option<Vec<String>>,
    conversation_id: String,
    camera_images: Option<Vec<String>>,
    thinking_enabled: Option<bool>,
    focus_ids: Option<Vec<String>>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
    cancellation: State<'_, CancellationState>,
) -> Result<Vec<serde_json::Value>, String> {
    let _action = history_reset::reserve(&conversation_id, false)?;
    let accepted_at = std::time::Instant::now();
    crate::commands::openai_model_catalog::ensure_fresh_for_conversation(
        app.clone(),
        executor.inner(),
        &conversation_id,
    )
    .await?;
    let conv_id = conversation_id.clone();
    let app_for_config = app.clone();
    let agent_config = executor
        .read(move |conn| load_agent_config(conn, &conv_id, &app_for_config))
        .await?;

    // @story foundation:UserStory_1798410400966
    // @ac foundation:AcceptanceCriterion_1798410424377
    // @ac foundation:AcceptanceCriterion_1798410424482
    let allow_delegation = agent_config.tool_scope.chat_allows("delegate_task")
        && attachment_iris.as_ref().is_none_or(Vec::is_empty)
        && camera_images.as_ref().is_none_or(Vec::is_empty);
    let (scoped, selected_focus, new_objective, routed_delegation, status_reply) = executor.read({
        let conversation = conversation_id.clone();
        let agent = agent_config.agent_iri.clone();
        let text = content.clone();
        move |conn| {
            let state = focus::load(conn, &conversation)?;
            let plan = delegation_routing::plan_conversation_turn(
                conn, &conversation, &agent, &text, focus_ids.as_deref(), allow_delegation, &state,
            )?;
            let scoped = state.has_objective_context() || focus_ids.is_some() || plan.new_objective.is_some()
                || !plan.focus_ids.is_empty() || plan.status_reply.is_some();
            Ok((scoped, plan.focus_ids, plan.new_objective, plan.delegation, plan.status_reply))
        }
    }).await?;

    if latitude.is_some() || longitude.is_some() {
        super::log_backend(
            "info",
            &format!("[CHAT] Location: lat={:?}, lon={:?}", latitude, longitude),
        );
    }
    if let Some(ref attachments) = attachment_iris {
        super::log_backend("info", &format!("[CHAT] Attachments: {:?}", attachments));
    }

    // (mime_type, base64_data) — injected into API for current turn only, never stored in DB
    let mut attachment_binaries: Vec<(String, String)> = Vec::new();
    // (file_iri, file_name) — files without a foundation:aiSummary, AI is asked to save one
    let mut files_needing_summary: Vec<(String, String)> = Vec::new();
    // (file_iri, file_name, file_path) — camera frames pending File entity creation
    let mut camera_file_data: Vec<(String, String, String)> = Vec::new();
    // IRIs of existing File entities to link via hasAttachment (regular attachments)
    let mut existing_file_iris: Vec<String> = Vec::new();

    app.emit(
        "ai-status",
        serde_json::json!({
            "status": "Salvando mensagem...", "phase": "prep", "conversationId": conversation_id
        }),
    )
    .ok();

    let user_msg_iri = if attachment_iris.is_some() || camera_images.is_some() {
        let mut blocks: Vec<ContentBlock> = Vec::new();

        if let Some(ref frames) = camera_images {
            app.emit("ai-status", serde_json::json!({
                "status": "Processando imagens...", "phase": "prep", "conversationId": conversation_id
            })).ok();
            let capture_ts = chrono::Utc::now().timestamp_millis();
            for (i, frame_data) in frames.iter().enumerate() {
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(frame_data)
                    .unwrap_or_default();
                let token_estimate = super::chat_attachments::estimate_image_tokens(&raw);
                let file_path = super::chat_attachments::save_camera_frame(frame_data, i)
                    .await
                    .unwrap_or_default();
                let file_iri = format!("foundation:File_{}", capture_ts + i as i64);
                let file_name = format!("camera_frame_{}.jpg", i + 1);
                files_needing_summary.push((file_iri.clone(), file_name.clone()));
                camera_file_data.push((file_iri, file_name, file_path.clone()));
                blocks.push(ContentBlock::CameraRef {
                    file_path,
                    token_estimate,
                });
            }
        }

        if let Some(ref iris) = attachment_iris {
            app.emit("ai-status", serde_json::json!({
                "status": "Processando anexos...", "phase": "prep", "conversationId": conversation_id
            })).ok();
            let mut store = PENDING_ATTACHMENTS.lock().await;
            for iri in iris {
                if let Some(att) = store.remove(iri) {
                    existing_file_iris.push(att.file_iri.clone());
                    if att.mime_type.starts_with("image/")
                        || att.mime_type == "application/pdf"
                        || att.mime_type.starts_with("text/")
                    {
                        attachment_binaries.push((att.mime_type.clone(), att.data.clone()));
                    }
                    let file_iri = att.file_iri.clone();
                    let file_name = att.file_name.clone();
                    blocks.push(ContentBlock::FileRef {
                        file_iri: att.file_iri,
                        file_name: att.file_name,
                        token_estimate: att.token_estimate,
                        ai_summary: None,
                    });
                    let iri_for_check = file_iri.clone();
                    let has_summary = executor
                        .read(move |conn| {
                            crate::owl::get_literal_property(
                                conn,
                                &iri_for_check,
                                "foundation:aiSummary",
                            )
                            .map(|v| v.is_some())
                            .map_err(|e| e.to_string())
                        })
                        .await
                        .unwrap_or(false);
                    if !has_summary {
                        files_needing_summary.push((file_iri, file_name));
                    }
                } else {
                    super::log_backend("warn", &format!("[CHAT] Attachment not found: {}", iri));
                }
            }
        }

        if !content.is_empty() {
            blocks.push(ContentBlock::Text {
                text: content.clone(),
            });
        }
        create_user_message_with_blocks(&executor, &conversation_id, blocks).await?
    } else {
        create_user_message(&executor, &conversation_id, &content).await?
    };
    focus::link_message(
        &executor,
        &conversation_id,
        &user_msg_iri,
        &selected_focus,
        true,
        new_objective,
    )
    .await?;
    super::log_backend(
        "info",
        &format!("[CHAT] Created user message: {}", user_msg_iri),
    );

    if !camera_file_data.is_empty() || !existing_file_iris.is_empty() {
        let msg_iri = user_msg_iri.clone();
        executor
            .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
                let mut all_attachment_iris: Vec<String> = existing_file_iris;
                for (file_iri, file_name, file_path) in camera_file_data {
                    let ind = Individual::new(&file_iri);
                    ind.assert(conn, "foundation:File", &file_name, "photo_camera", "chat")
                        .map_err(|e| format!("Failed to create camera File entity: {}", e))?;
                    ind.add_property(
                        conn,
                        "foundation:fileName",
                        vec![Object::Literal {
                            value: file_name,
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        }],
                        "chat",
                    )
                    .map_err(|e| format!("Failed to set fileName: {}", e))?;
                    if !file_path.is_empty() {
                        // file_path is already in portable form (relative to foundation_dir
                        // when possible) — see save_camera_frame() / to_portable_path().
                        ind.add_property(
                            conn,
                            "foundation:filePath",
                            vec![Object::Literal {
                                value: file_path,
                                datatype: Some("xsd:anyURI".to_string()),
                                language: None,
                            }],
                            "chat",
                        )
                        .map_err(|e| format!("Failed to set filePath: {}", e))?;
                    }
                    all_attachment_iris.push(file_iri);
                }
                let msg = Individual::new(&msg_iri);
                msg.add_property(
                    conn,
                    "foundation:hasAttachment",
                    all_attachment_iris.into_iter().map(Object::Iri).collect(),
                    "chat",
                )
                .map_err(|e| format!("Failed to set hasAttachment: {}", e))?;
                Ok(String::new())
            })
            .await?;
    }

    app.emit(
        "chat-message-added",
        serde_json::json!({"conversationId": conversation_id}),
    )
    .ok();

    let subconscious_entities = if !subconscious::should_retrieve(&content, scoped, routed_delegation.is_some()) {
        Vec::new()
    } else {
        app.emit("ai-status", serde_json::json!({
            "status": "Consultando subconsciente...", "phase": "prep", "conversationId": conversation_id
        })).ok();

        let content_for_subconscious = content.clone();
        let exclude_iri = user_msg_iri.clone();
        executor
            .read(move |conn| {
                Ok(subconscious::run_subconscious(
                    &content_for_subconscious,
                    Some(&exclude_iri),
                    conn,
                ))
            })
            .await
            .unwrap_or_default()
    };

    if !subconscious_entities.is_empty() {
        let msg_iri_sc = user_msg_iri.clone();
        let entities_json =
            serde_json::to_string(&subconscious_entities).unwrap_or_else(|_| "[]".to_string());
        executor
            .write(move |conn| {
                let msg = Individual::new(&msg_iri_sc);
                msg.add_property(
                    conn,
                    "foundation:subconsciousContext",
                    vec![Object::Literal {
                        value: entities_json,
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "chat",
                )
                .map_err(|e| format!("Failed to set subconsciousContext: {}", e))?;
                Ok(String::new())
            })
            .await
            .ok();
        app.emit(
            "chat-message-added",
            serde_json::json!({"conversationId": conversation_id}),
        )
        .ok();
    }

    let subconscious_context = subconscious::format_context(&subconscious_entities);
    let blackboard_context = if scoped || routed_delegation.is_some() {
        None
    } else {
        build_blackboard_context(&executor, &conversation_id).await
    };

    let first_turn_ctx = engine::FirstTurnContext {
        focus_ids: scoped.then_some(selected_focus),
        confirmed_delegation: status_reply,
        routed_delegation: routed_delegation.map(|call| (call, user_msg_iri.clone())),
        camera_images,
        attachment_binaries,
        files_needing_summary,
        subconscious_context,
        blackboard_context,
    };

    engine::run_conversation_loop(
        &app,
        executor.inner(),
        &conversation_id,
        &agent_config,
        Some(first_turn_ctx),
        false,
        thinking_enabled.unwrap_or(false),
        Some(accepted_at),
        &cancellation,
        None,
    )
    .await?;

    Ok(vec![])
}

// @ac foundation:AcceptanceCriterion_1798553181044
// The message list and its event cursor must be read from the same SQLite snapshot.
fn recent_message_page(
    conn: &crate::owl::Connection,
    conv_id: &str,
    limit: usize,
) -> Result<serde_json::Value, String> {
    crate::owl::with_read_snapshot(conn, |conn, snapshot_tx| {
        // Over-fetch raw messages to account for intermediate tool_result / tool_use messages
        // that will be folded into display units and not counted toward `limit`.
        let fetch_count = limit * 5 + 10;
        let after = history_reset::boundary(conn, conv_id)?;
        let message_iris = crate::core_ontology::chat::recent_in_window(conn, conv_id, after, fetch_count, 0)?;
        // The query returns newest first. Display units are chronological.
        let message_iris: Vec<String> = message_iris.into_iter().rev().collect();

        // --- batch load all data (4 queries instead of O(messages × blocks × 10)) ---
        let t_batch_start = std::time::Instant::now();

        // Batch 1: all message-level triples
        let t1 = std::time::Instant::now();
        let msg_triples_map = Individual::batch_load_triples(conn, &message_iris)
            .map_err(|e| format!("Failed to batch-load message triples: {}", e))?;
        let ms1 = t1.elapsed().as_millis();

        // Batch 2: all content block triples
        let all_block_iris: Vec<String> = message_iris.iter()
            .filter_map(|iri| msg_triples_map.get(iri))
            .flat_map(|triples| super::chat_storage::triple_iris(triples, "foundation:hasContentBlock"))
            .collect();

        let t2 = std::time::Instant::now();
        let block_triples_map = Individual::batch_load_triples(conn, &all_block_iris)
            .map_err(|e| format!("Failed to batch-load block triples: {}", e))?;
        let ms2 = t2.elapsed().as_millis();

        // Batch 3: ToolUseBlocks referenced by ToolResultBlocks (for tool_use_id resolution)
        let tool_use_iris: Vec<String> = block_triples_map.values()
            .flat_map(|triples| {
                triples.iter()
                    .filter(|t| t.predicate == "anthropic:resultOf")
                    .filter_map(|t| t.object.as_iri().map(|s| s.to_string()))
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let t3 = std::time::Instant::now();
        let tool_use_triples_map = Individual::batch_load_triples(conn, &tool_use_iris)
            .map_err(|e| format!("Failed to batch-load tool-use block triples: {}", e))?;
        let ms3 = t3.elapsed().as_millis();

        // Batch 4: file entity triples for FileRef attachment resolution
        let file_iris: Vec<String> = block_triples_map.values()
            .flat_map(|triples| {
                triples.iter()
                    .filter(|t| t.predicate == "rdf:type" && t.object.as_iri() == Some("foundation:FileRefBlock"))
                    .flat_map(|_| triples.iter()
                        .filter(|t| t.predicate == "foundation:fileRef")
                        .filter_map(|t| t.object.as_iri().map(|s| s.to_string())))
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let t4 = std::time::Instant::now();
        let file_triples_map = Individual::batch_load_triples(conn, &file_iris)
            .map_err(|e| format!("Failed to batch-load file triples: {}", e))?;

        // Collect all file type IRIs for mime-type resolution
        let file_type_iris: Vec<String> = file_triples_map.values()
            .flat_map(|triples| {
                triples.iter()
                    .filter(|t| t.predicate == "foundation:hasFileType")
                    .filter_map(|t| t.object.as_iri().map(|s| s.to_string()))
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let file_type_triples_map = Individual::batch_load_triples(conn, &file_type_iris)
            .map_err(|e| format!("Failed to batch-load file type triples: {}", e))?;
        let ms4 = t4.elapsed().as_millis();

        let total_batch_ms = t_batch_start.elapsed().as_millis();
        super::log_backend("debug", &format!(
            "[CMD] chat_messages({}msgs {}blocks {}tool_uses) batch1={}ms batch2={}ms batch3={}ms batch4={}ms total={}ms",
            message_iris.len(), all_block_iris.len(), tool_use_iris.len(),
            ms1, ms2, ms3, ms4, total_batch_ms
        ));

        // --- helpers (all work from in-memory maps, zero additional DB queries) ---

        let get_blocks_for = |iri: &str| -> Vec<ContentBlock> {
            let block_iris = msg_triples_map.get(iri)
                .map(|t| super::chat_storage::triple_iris(t, "foundation:hasContentBlock"))
                .unwrap_or_default();
            let mut indexed: Vec<(i64, ContentBlock)> = block_iris.iter()
                .filter_map(|block_iri| {
                    block_triples_map.get(block_iri)
                        .and_then(|bt| super::chat_storage::parse_content_block_from_batch(bt, &tool_use_triples_map))
                })
                .collect();
            indexed.sort_by_key(|(idx, _)| *idx);
            indexed.into_iter().map(|(_, b)| b).collect()
        };

        let resolve_attachments = |msg_iri: &str, blocks: &[ContentBlock]| -> Vec<serde_json::Value> {
            blocks.iter().filter_map(|block| {
                let ContentBlock::FileRef { file_iri, file_name, .. } = block else { return None; };
                let file_triples = file_triples_map.get(file_iri.as_str())?;

                let file_path = super::chat_storage::triple_str(file_triples, "foundation:filePath")
                    .map(|p| crate::paths::resolve_path(&p).to_string_lossy().into_owned())?;

                let file_size = super::chat_storage::triple_int(file_triples, "foundation:fileSize")
                    .unwrap_or(0);

                let mime_type = file_triples.iter()
                    .find(|t| t.predicate == "foundation:hasFileType")
                    .and_then(|t| t.object.as_iri())
                    .and_then(|ft_iri| file_type_triples_map.get(ft_iri))
                    .and_then(|ft_triples| super::chat_storage::triple_str(ft_triples, "foundation:mimeType"))
                    .unwrap_or_else(|| "application/octet-stream".to_string());

                super::log_backend("debug", &format!("[CHAT] Message {} FileRef resolved", msg_iri));
                Some(serde_json::json!({
                    "fileName": file_name,
                    "filePath": file_path,
                    "fileSize": file_size,
                    "mimeType": mime_type,
                }))
            }).collect()
        };

        // --- walk messages and assemble display units ---

        // Pre-build map: tool_use_id → (content, is_error, duration_ms)
        let mut all_tool_results: std::collections::HashMap<String, (String, bool, Option<u64>)> = std::collections::HashMap::new();
        for iri in &message_iris {
            for block in get_blocks_for(iri) {
                if let ContentBlock::ToolResult { tool_use_id, content, is_error, duration_ms } = block {
                    all_tool_results.insert(tool_use_id, (content, is_error.unwrap_or(false), duration_ms));
                }
            }
        }

        let mut units: Vec<serde_json::Value> = Vec::new();

        for iri in &message_iris {
            let msg_triples = match msg_triples_map.get(iri) {
                Some(t) => t,
                None => continue,
            };

            let role = super::chat_storage::triple_str(msg_triples, "foundation:role").unwrap_or_default();
            let mut blocks = get_blocks_for(iri);
            if role == "assistant" {
                let model = super::chat_storage::triple_str(msg_triples, "foundation:model");
                filter_stored_gemma_channels(model.as_deref(), &mut blocks);
            }
            let timestamp = msg_triples.iter()
                .find(|t| t.predicate == "foundation:sentAt")
                .and_then(|t| if let Object::DateTime(rfc) = &t.object {
                    chrono::DateTime::parse_from_rfc3339(rfc).ok().map(|dt| dt.timestamp_millis())
                } else { None })
                .unwrap_or(0);

            if blocks.is_empty() {
                continue;
            }

            let has_text = blocks.iter().any(|b| matches!(b, ContentBlock::Text { .. }));
            let has_question = blocks.iter().any(structured_question::is_question);
            let has_tool_use = blocks.iter().any(|b| {
                matches!(b, ContentBlock::ToolUse { .. }) && !structured_question::is_question(b)
            });
            let has_thinking = blocks.iter().any(|b| matches!(b, ContentBlock::Thinking { .. }));
            let only_tool_results = blocks.iter().all(|b| matches!(b, ContentBlock::ToolResult { .. }));

            match role.as_str() {
                "user" => {
                    if only_tool_results {
                        // Pure tool_result message — skip display; results already indexed in all_tool_results
                        continue;
                    }
                    if !has_text {
                        continue;
                    }

                    let text = blocks.iter().filter_map(|b| {
                        if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }
                    }).collect::<Vec<_>>().join(" ");

                    let attachments = resolve_attachments(iri, &blocks);
                    if !attachments.is_empty() {
                        super::log_backend("debug", &format!("[CHAT] Message {} has {} attachment(s)", iri, attachments.len()));
                    }

                    let subconscious_entities: Vec<subconscious::SubconsciousEntity> =
                        super::chat_storage::triple_str(msg_triples, "foundation:subconsciousContext")
                            .and_then(|v| serde_json::from_str(&v).ok())
                            .unwrap_or_default();

                    units.push(serde_json::json!({
                        "type": "user",
                        "iri": iri,
                        "text": text,
                        "attachments": attachments,
                        "timestamp": timestamp,
                        "subconscious_entities": subconscious_entities,
                    }));
                }

                "assistant" => {
                    if has_question {
                        let question_block = blocks.iter().find_map(|b| match b {
                            ContentBlock::ToolUse { id, name, input, .. } if name == "ask_question" && structured_question::valid(input) => {
                                let question = input.get("question").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let qtype = input.get("type").and_then(|v| v.as_str()).unwrap_or("text").to_string();
                                let options: Vec<String> = input.get("options")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                                    .unwrap_or_default();
                                Some((id.clone(), question, qtype, options))
                            }
                            ContentBlock::QuestionOutput { id, question, question_type, options } => {
                                Some((id.clone(), question.clone(), question_type.clone(), options.clone()))
                            }
                            _ => None,
                        });

                        if let Some((q_id, question, question_type, options)) = question_block {
                            let answer: Option<String> = all_tool_results.get(&q_id).map(|(content, _, _)| content.clone());
                            units.push(serde_json::json!({
                                "type": "question",
                                "iri": iri,
                                "id": q_id,
                                "question": question,
                                "question_type": question_type,
                                "options": options,
                                "answer": answer,
                                "timestamp": timestamp,
                            }));
                        }

                    } else if has_tool_use {
                        let tool_calls: Vec<serde_json::Value> = blocks.iter().filter_map(|b| {
                            let ContentBlock::ToolUse { id, name, input, reason } = b else { return None; };
                            if structured_question::is_question(b) { return None; }
                            let (result, is_error, duration_ms) = all_tool_results.get(id)
                                .map(|(c, e, d)| (Some(c.clone()), *e, *d))
                                .unwrap_or((None, false, None));
                            Some(serde_json::json!({
                                "name": name,
                                "input": input,
                                "result": result,
                                "is_error": is_error,
                                "reason": reason,
                                "duration_ms": duration_ms,
                            }))
                        }).collect();

                        let reasoning: Option<String> = {
                            let parts: Vec<String> = blocks.iter().filter_map(|b| match b {
                                ContentBlock::Thinking { thinking, .. } => Some(thinking.clone()),
                                _ => None,
                            }).collect();
                            if parts.is_empty() { None } else { Some(parts.join("\n\n")) }
                        };

                        if !tool_calls.is_empty() {
                            units.push(serde_json::json!({
                                "type": "tool_use",
                                "is_routing": super::chat_storage::triple_str(msg_triples, "foundation:model").as_deref() == Some(delegation_routing::ROUTING_MODEL),
                                "input_tokens": super::chat_storage::triple_int(msg_triples, "foundation:inputTokens"),
                                "output_tokens": super::chat_storage::triple_int(msg_triples, "foundation:outputTokens"),
                                "iri": iri,
                                "tool_calls": tool_calls,
                                "reasoning": reasoning,
                                "timestamp": timestamp,
                            }));
                        }

                    } else if has_text || has_thinking {
                        let text = blocks.iter().filter_map(|b| {
                            if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }
                        }).collect::<Vec<_>>().join("\n\n");

                        let reasoning: Option<String> = {
                            let parts: Vec<String> = blocks.iter().filter_map(|b| {
                                if let ContentBlock::Thinking { thinking, .. } = b { Some(thinking.clone()) } else { None }
                            }).collect();
                            if parts.is_empty() { None } else { Some(parts.join("\n\n")) }
                        };

                        let input_tokens = super::chat_storage::triple_int(msg_triples, "foundation:inputTokens");
                        let output_tokens = super::chat_storage::triple_int(msg_triples, "foundation:outputTokens");
                        let estimated_cost = msg_triples.iter()
                            .find(|t| t.predicate == "foundation:estimatedCost")
                            .and_then(|t| match &t.object {
                                Object::Number(n) => Some(*n),
                                Object::Literal { value, .. } => value.parse::<f64>().ok(),
                                _ => None,
                            });

                        if !text.is_empty() || reasoning.is_some() {
                            units.push(serde_json::json!({
                                "type": "text",
                                "is_routing": super::chat_storage::triple_str(msg_triples, "foundation:model").as_deref() == Some(delegation_routing::ROUTING_MODEL),
                                "iri": iri,
                                "text": text,
                                "reasoning": reasoning,
                                "timestamp": timestamp,
                                "is_task_receipt": super::chat_storage::triple_str(msg_triples, "foundation:stopReason")
                                    .as_deref() == Some(super::chat_storage::TASK_RECEIPT_STOP_REASON),
                                "input_tokens": input_tokens,
                                "output_tokens": output_tokens,
                                "generation_duration_ms": super::chat_storage::response_generation_duration_ms(msg_triples),
                                "estimated_cost": estimated_cost,
                            }));
                        }
                    }
                }

                "compaction" => {
                    let text = blocks.iter().find_map(|b| {
                        if let ContentBlock::CompactionSummary { text } = b { Some(text.clone()) } else { None }
                    }).unwrap_or_default();
                    if !text.is_empty() {
                        units.push(serde_json::json!({
                            "type": "compaction",
                            "iri": iri,
                            "text": text,
                            "timestamp": timestamp,
                        }));
                    }
                }

                _ => {}
            }
        }

        // Return the last `limit` units.
        let total = units.len();
        let result = if total > limit {
            units.split_off(total - limit)
        } else {
            units
        };

        Ok(serde_json::json!({
            "messages": result,
            "snapshot_tx": snapshot_tx,
            "has_more": total > limit,
        }))
    })
}

#[tauri::command]
pub async fn chat__get_recent_messages(
    limit: usize,
    conversation_id: String,
    executor: State<'_, DbExecutor>,
    processing: State<'_, ConversationProcessingState>,
    cancellation: State<'_, CancellationState>,
) -> Result<serde_json::Value, String> {
    let conv_id = conversation_id.clone();

    let display_units = executor.read(move |conn| recent_message_page(conn, &conv_id, limit)).await?;

    // @ac foundation:AcceptanceCriterion_1798507219817
    // Sample after the potentially slow history read, including direct / resumed turns.
    let actually_processing = processing.is_processing(&cancellation, &conversation_id);
    // is_processing comes from in-memory state, not DB inference.
    // DB-based heuristics (e.g. "last message is user text") incorrectly return true after
    // app restart when nothing is actually running, blocking retry and edit buttons.
    let result = display_units
        .as_object()
        .map(|o| {
            let mut m = o.clone();
            if let Some(activity) = cancellation.current_activity(&conversation_id) {
                m.insert("activity".to_owned(), activity);
            }
            m.insert(
                "is_processing".to_string(),
                serde_json::Value::Bool(actually_processing),
            );
            m.insert(
                "compaction_execution_id".to_owned(),
                serde_json::json!(compaction::current_execution(&conversation_id)),
            );
            serde_json::Value::Object(m)
        })
        .unwrap_or(display_units);

    Ok(result)
}

fn recompute_subconscious_for_message(
    conn: &mut rusqlite::Connection,
    message_iri: &str,
    content: &str,
    scoped: bool,
) -> Result<(), String> {
    let entities = if subconscious::should_retrieve(content, scoped, false) {
        subconscious::run_subconscious(content, Some(message_iri), conn)
    } else {
        Vec::new()
    };
    let values = if entities.is_empty() {
        Vec::new()
    } else {
        vec![Object::Literal {
            value: serde_json::to_string(&entities).map_err(|e| e.to_string())?,
            datatype: Some("xsd:string".into()),
            language: None,
        }]
    };
    // Editing replaces the retrieval result even when the new text needs
    // no lookup or the lookup found nothing.
    Individual::new(message_iri)
        .replace_property_literals(conn, "foundation:subconsciousContext", values, "chat")
        .map_err(|e| e.to_string())
}

/// Edit a user message and re-run the conversation from that point.
/// All messages after the edited message are deleted before re-running.
#[tauri::command]
pub async fn chat__edit_and_retry(
    message_iri: String,
    new_content: String,
    conversation_id: String,
    thinking_enabled: Option<bool>,
    focus_ids: Option<Vec<String>>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
    cancellation: State<'_, CancellationState>,
) -> Result<Vec<serde_json::Value>, String> {
    let _action = history_reset::reserve(&conversation_id, false)?;
    let accepted_at = std::time::Instant::now();
    if cancellation.has_running_turn(&conversation_id) {
        return Err("A NOVA ainda está respondendo nesta conversa.".into());
    }
    let _cancel_rx = cancellation.begin(&conversation_id);

    app.emit(
        "ai-status",
        serde_json::json!({
            "status": "Editando mensagem...", "phase": "prep", "conversationId": conversation_id
        }),
    )
    .ok();

    let selected_conversation = conversation_id.clone();
    let msg_timestamp = executor
        .read(move |conn| {
            let ind = Individual::get(conn, &message_iri)
                .map_err(|e| format!("Failed to load message: {}", e))?
                .ok_or_else(|| format!("Message {} not found", message_iri))?;

            if crate::owl::get_iri_property(conn, &message_iri, "foundation:partOfConversation")
                .map_err(|error| error.to_string())?.as_deref() != Some(selected_conversation.as_str())
            {
                return Err("A mensagem não pertence a esta conversa.".into());
            }
            history_reset::load_window(conn, &selected_conversation)?.require(&message_iri)?;
            let focus_state = focus::load(conn, &selected_conversation)?;
            if recovery::is_task_receipt(conn, &focus_state, &message_iri) {
                return Err("Um recibo de tarefa não é um pedido para repetir.".into());
            }
            let role = ind
                .properties
                .iter()
                .find(|(k, _)| k == "foundation:role")
                .and_then(|(_, v)| match v {
                    Object::Literal { value, .. } => Some(value.clone()),
                    _ => None,
                })
                .ok_or("Missing role")?;

            if role != "user" {
                return Err(format!("Message {} is not a user message", message_iri));
            }

            let timestamp = ind
                .properties
                .iter()
                .find(|(k, _)| k == "foundation:sentAt")
                .and_then(|(_, v)| parse_timestamp(v))
                .ok_or("Missing timestamp")?;

            Ok((message_iri.clone(), timestamp))
        })
        .await?;

    let (iri, timestamp) = msg_timestamp;

    let iri_clone = iri.clone();
    let conv_id_for_write = conversation_id.clone();
    let revision = executor
        .write(move |conn| {
            delete_messages_from_timestamp(conn, &conv_id_for_write, timestamp, true)?;

            let ind = Individual::get(conn, &iri_clone)
                .map_err(|e| format!("Failed to reload message: {}", e))?
                .ok_or_else(|| format!("Message {} not found after delete", iri_clone))?;

            let old_block_iris: Vec<String> = ind
                .properties
                .iter()
                .filter(|(k, _)| k == "foundation:hasContentBlock")
                .filter_map(|(_, v)| {
                    if let Object::Iri(iri) = v {
                        Some(iri.clone())
                    } else {
                        None
                    }
                })
                .collect();

            for block_iri in &old_block_iris {
                let _ = Individual::remove_property_value(
                    conn,
                    &iri_clone,
                    "foundation:hasContentBlock",
                    block_iri,
                    "chat",
                );
            }

            let new_blocks = vec![ContentBlock::Text {
                text: new_content.clone(),
            }];
            let new_ts = chrono::Utc::now().timestamp_millis();
            super::chat_storage::save_content_blocks(conn, &iri_clone, new_ts, &new_blocks)?;

            crate::owl::current_snapshot_tx(conn).map(|tx| tx.to_string()).map_err(|e| e.to_string())
        })
        .await?;

    app.emit(
        "chat-message-added",
        serde_json::json!({"conversationId": conversation_id, "historyRevision": revision}),
    )
    .ok();

    let app_clone = app.clone();
    let executor_clone = executor.inner().clone();
    let mut response_messages = Vec::new();
    recovery::run_conversation_after_replay(
        app_clone,
        executor_clone,
        conversation_id.clone(),
        &cancellation,
        accepted_at,
        recovery::ReplayOptions { editing: true, thinking: thinking_enabled.unwrap_or(false), focus_ids },
    )
    .await?;

    let max_tokens = get_max_input_tokens(&executor).await?;
    let (history, _) = load_conversation_history(&executor, &conversation_id, max_tokens).await?;
    for msg in history.iter().rev() {
        if msg.role == "assistant" && msg.timestamp > timestamp {
            response_messages.push(serde_json::json!({
                "iri": msg.iri,
                "role": "assistant",
                "content": msg.content,
            }));
        }
    }
    response_messages.reverse();

    Ok(response_messages)
}

/// Retry from an assistant message: delete it and all subsequent messages, then re-run.
#[tauri::command]
pub async fn chat__retry_from_message(
    message_iri: String,
    conversation_id: String,
    attempt_id: Option<String>,
    thinking_enabled: Option<bool>,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
    cancellation: State<'_, CancellationState>,
) -> Result<Vec<serde_json::Value>, String> {
    let _action = history_reset::reserve(&conversation_id, false)?;
    let accepted_at = std::time::Instant::now();
    let trace = retry_trace::RetryTrace::new(
        attempt_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
    );
    retry_trace::RETRY_TRACE
        .scope(trace.clone(), async move {
            trace.mark("backend_start", std::time::Instant::now());
            if cancellation.has_running_turn(&conversation_id) {
                return Err("A NOVA ainda está respondendo nesta conversa.".into());
            }
            let _cancel_rx = cancellation.begin(&conversation_id);

            app.emit(
        "ai-status",
        serde_json::json!({
            "status": "Preparando retry...", "phase": "prep", "conversationId": conversation_id
        }),
    )
    .ok();

            let read_started = std::time::Instant::now();
            let selected_conversation = conversation_id.clone();
            let (msg_timestamp, is_user_message) = executor
                .read(move |conn| {
                    let ind = Individual::get(conn, &message_iri)
                        .map_err(|e| format!("Failed to load message: {}", e))?
                        .ok_or_else(|| format!("Message {} not found", message_iri))?;

                    if crate::owl::get_iri_property(conn, &message_iri, "foundation:partOfConversation")
                        .map_err(|error| error.to_string())?.as_deref() != Some(selected_conversation.as_str())
                    {
                        return Err("A mensagem não pertence a esta conversa.".into());
                    }
                    history_reset::load_window(conn, &selected_conversation)?.require(&message_iri)?;
                    let focus_state = focus::load(conn, &selected_conversation)?;
                    if recovery::is_task_receipt(conn, &focus_state, &message_iri) {
                        return Err("Um recibo de tarefa não é um pedido para repetir.".into());
                    }
                    let role = ind
                        .properties
                        .iter()
                        .find(|(k, _)| k == "foundation:role")
                        .and_then(|(_, v)| match v {
                            Object::Literal { value, .. } => Some(value.clone()),
                            _ => None,
                        })
                        .ok_or("Missing role")?;

                    if role != "assistant" && role != "user" {
                        return Err(format!(
                            "Message {} has unexpected role: {}",
                            message_iri, role
                        ));
                    }

                    let timestamp = ind
                        .properties
                        .iter()
                        .find(|(k, _)| k == "foundation:sentAt")
                        .and_then(|(_, v)| parse_timestamp(v))
                        .ok_or("Missing timestamp")?;

                    Ok((timestamp, role == "user"))
                })
                .await?;
            trace.mark("read_message", read_started);

            let conv_id_for_write = conversation_id.clone();
            let writer_started = std::time::Instant::now();
            let writer_trace = trace.clone();
            let revision = executor
                .write_with_priority(crate::write_priority::USER_ACTION, move |conn| {
                    writer_trace.mark("writer_wait", writer_started);
                    // For user messages: keep the message, delete everything after it.
                    // For assistant messages: delete from that message onward.
                    recovery::delete_messages_from_timestamp_traced(
                        conn,
                        &conv_id_for_write,
                        msg_timestamp,
                        is_user_message,
                        Some(&writer_trace),
                    )?;

                    crate::owl::current_snapshot_tx(conn).map(|tx| tx.to_string()).map_err(|e| e.to_string())
                })
                .await?;
            trace.mark("writer_total", writer_started);

            // A retry repeats the original user input, so use the subconscious snapshot already
            // persisted on that message. Re-running semantic search here adds a full ontology
            // scan to the critical path and can make the retry miss its dispatch latency target.

            app.emit(
                "chat-message-added",
                serde_json::json!({"conversationId": conversation_id, "historyRevision": revision}),
            )
            .ok();

            let app_clone = app.clone();
            let executor_clone = executor.inner().clone();
            recovery::run_conversation_after_replay(
                app_clone,
                executor_clone,
                conversation_id.clone(),
                &cancellation,
                accepted_at,
                recovery::ReplayOptions { editing: false, thinking: thinking_enabled.unwrap_or(false), focus_ids: None },
            )
            .await?;

            let max_tokens = get_max_input_tokens(&executor).await?;
            let (history, _) =
                load_conversation_history(&executor, &conversation_id, max_tokens).await?;
            let mut response_messages = Vec::new();
            for msg in history.iter().rev() {
                if msg.role == "assistant" && msg.timestamp > msg_timestamp {
                    response_messages.push(serde_json::json!({
                        "iri": msg.iri,
                        "role": "assistant",
                        "content": msg.content,
                    }));
                }
            }
            response_messages.reverse();

            Ok(response_messages)
        })
        .await
}

pub async fn chat__recover_pending_tools(
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
    cancellation: State<'_, CancellationState>,
) -> Result<usize, String> {
    super::log_backend("info", "[RECOVERY] Checking for pending tool executions...");
    let max_tokens = get_max_input_tokens(&executor).await?;

    let most_recent_conv = executor
        .read(|conn| {
            crate::core_ontology::conversation::find_most_recent_active_conversation(conn)
                .map_err(|e| format!("Failed to find most recent active conversation: {}", e))
        })
        .await?;

    let Some(conv_id) = most_recent_conv else {
        super::log_backend("info", "[RECOVERY] No conversations found, skipping");
        return Ok(0);
    };

    super::log_backend(
        "info",
        &format!("[RECOVERY] Most recent conversation: {}", conv_id),
    );

    let processing = app.state::<ConversationProcessingState>();
    if !processing.can_recover(&cancellation, &conv_id) || history_reset::is_reserved(&conv_id) {
        return Ok(0);
    }
    let _action = history_reset::reserve(&conv_id, false)?;
    let (history, _) = load_conversation_history(&executor, &conv_id, max_tokens).await?;

    super::log_backend(
        "info",
        &format!("[RECOVERY] Loaded {} messages from history", history.len()),
    );

    if history.is_empty() {
        super::log_backend("info", "[RECOVERY] History is empty, skipping");
        return Ok(0);
    }

    let receipt_state = executor.read({
        let conv_id = conv_id.clone();
        move |conn| focus::load(conn, &conv_id)
    }).await?;
    let Some(batch_index) = history.iter().rposition(|message| {
        message.stop_reason.as_deref() != Some(super::chat_storage::TASK_RECEIPT_STOP_REASON)
            && !receipt_state.is_task_receipt(&message.iri)
    }) else {
        return Ok(0);
    };

    let last_msg = &history[batch_index];
    let has_tool_use = last_msg
        .content
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolUse { name, .. } if name != "ask_question"));

    let has_truncated_tool = has_tool_use
        && last_msg.content.iter().any(|b| {
            matches!(b,
                ContentBlock::ToolUse { input, name, .. }
                if name != "ask_question" && input.as_object().map_or(false, |o| o.is_empty())
            )
        });
    let last_msg_timestamp = last_msg.timestamp;

    super::log_backend("info", &format!(
        "[RECOVERY] Last message: role={}, has_tool_use={}, has_truncated_tool={}, content_blocks={}",
        last_msg.role, has_tool_use, has_truncated_tool, last_msg.content.len()
    ));

    let has_tool_results = last_msg.role == "user"
        && last_msg
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult { .. }));

    let all_delivered = has_tool_results
        && last_msg.content.iter().all(|b| {
            matches!(
                b,
                ContentBlock::ToolResult { content, is_error, .. }
                if (content == "Delivered." || content == "[Question dismissed by user]")
                    && !matches!(is_error, Some(true))
            )
        });

    let needs_recovery =
        (last_msg.role == "assistant" && has_tool_use) || (has_tool_results && !all_delivered);

    if !needs_recovery {
        super::log_backend(
            "info",
            &format!(
                "[RECOVERY] No recovery needed (role={}, has_tool_use={}, all_delivered={})",
                last_msg.role, has_tool_use, all_delivered
            ),
        );
        return Ok(0);
    }

    super::log_backend(
        "info",
        &format!(
            "[RECOVERY] Conversation {} needs recovery (last role: {})",
            conv_id, last_msg.role
        ),
    );

    // @ac foundation:AcceptanceCriterion_1798508734202
    // Manual retry is a separate path. Reopening must not submit a terminal
    // turn a second time simply because its last block is a tool result.
    let trace_conv = conv_id.clone();
    if executor.read(move |conn| {
        recovery::terminal_trace_covers(conn, &trace_conv, last_msg_timestamp)
    }).await? {
        super::log_backend("info", "[RECOVERY] Terminal exchange. Awaiting an explicit retry.");
        return Ok(0);
    }

    let conv_id_for_validation = conv_id.clone();
    let is_active = executor
        .read(move |conn| {
            Ok(crate::core_ontology::conversation::is_active_conversation(
                conn,
                &conv_id_for_validation,
            ))
        })
        .await?;
    if !is_active {
        super::log_backend(
            "info",
            &format!(
                "[RECOVERY] Conversation {} was retracted before recovery; skipping",
                conv_id,
            ),
        );
        return Ok(0);
    }

    if !processing.can_recover(&cancellation, &conv_id) {
        return Ok(0);
    }

    // @ac foundation:AcceptanceCriterion_1798507219817
    // Subscribe observers to the same phases as a direct turn, including
    // a scoped terminal event if tool recovery fails before entering the engine.
    let _resume = RecoveryStatus(&app, &conv_id);
    let mut cancel_rx = cancellation.begin(&conv_id);
    app.emit("ai-status", serde_json::json!({
        "status": "Retomando...", "phase": "prep", "conversationId": conv_id
    })).ok();
    if last_msg.role == "assistant" && has_tool_use {
        if has_truncated_tool {
            super::log_backend(
                "warn",
                &format!(
                    "[RECOVERY] Tool call truncado detectado em {} — excluindo mensagem incompleta",
                    conv_id
                ),
            );
            let conv_id_del = conv_id.clone();
            executor
                .write(move |conn| {
                    delete_messages_from_timestamp(conn, &conv_id_del, last_msg_timestamp, false)?;
                    Ok(String::new())
                })
                .await?;
            app.emit(
                "chat-message-added",
                serde_json::json!({"conversationId": conv_id}),
            )
            .ok();
        } else {
            let scope_conv = conv_id.clone();
            let (scope, coordinator) = executor.read(move |conn| {
                let agent = crate::owl::get_iri_property(conn, &scope_conv, "foundation:handledBy")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "Conversation has no agent".to_string())?;
                let scope = crate::ai::tool_scope::load_scope(conn, &agent)?;
                let human = crate::core_ontology::conversation::is_human_conversation(conn, &scope_conv)
                    .map_err(|error| error.to_string())?;
                let policy = coordination::Coordinator::load(conn, &agent, human, &scope)?;
                Ok((scope, policy))
            }).await?;
            let (tool_result_msg_iri, _, _) =
                execute_tools_from_message(&executor, &app, &cancellation, &conv_id, last_msg,
                    tool_execution::initiating_user_message(&history), false, &scope,
                    coordinator.for_turn(&history[..batch_index])).await?;
            super::log_backend(
                "info",
                &format!(
                    "[RECOVERY] Executed tools, created message: {}",
                    tool_result_msg_iri
                ),
            );
            app.emit(
                "chat-message-added",
                serde_json::json!({"conversationId": conv_id}),
            )
            .ok();
        }
    }

    if cancel_rx.try_recv().is_ok() {
        return Ok(0);
    }
    recovery::run_with_optional_replay(
        app.clone(),
        executor.inner().clone(),
        conv_id.clone(),
        &cancellation,
        false,
        None,
        Some(cancel_rx),
    )
    .await?;
    Ok(1)
}

// @ac foundation:AcceptanceCriterion_1798507219953
struct RecoveryStatus<'a>(&'a tauri::AppHandle, &'a str);

impl Drop for RecoveryStatus<'_> {
    fn drop(&mut self) {
        if !self.0.state::<CancellationState>().has_running_turn(self.1) {
            self.0.emit("ai-status", serde_json::json!({
                "status": null, "conversationId": self.1
            })).ok();
        }
    }
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn chat__purge_conversations(executor: State<'_, DbExecutor>) -> Result<usize, String> {
    retention::run_retention_policy(executor.inner()).await;
    Ok(0)
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn chat__dismiss_question(
    conversation_id: String,
    tool_use_id: String,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let _action = history_reset::reserve(&conversation_id, true)?;
    history_reset::question(&executor, &conversation_id, &tool_use_id).await?;
    let result_blocks = vec![ContentBlock::ToolResult {
        tool_use_id: tool_use_id.clone(),
        content: "[Question dismissed by user]".to_string(),
        is_error: None,
        duration_ms: None,
    }];
    let result_json = serde_json::to_string(&result_blocks)
        .map_err(|e| format!("Failed to serialize dismiss result: {}", e))?;

    super::chat_storage::create_user_message_raw(&executor, &conversation_id, &result_json).await?;
    app.emit(
        "chat-message-added",
        serde_json::json!({"conversationId": conversation_id}),
    )
    .ok();

    Ok(())
}

#[tauri::command]
#[allow(non_snake_case)]
pub async fn chat__answer_question(
    conversation_id: String,
    tool_use_id: String,
    answer: serde_json::Value,
    app: tauri::AppHandle,
    executor: State<'_, DbExecutor>,
) -> Result<(), String> {
    let _action = history_reset::reserve(&conversation_id, true)?;
    history_reset::question(&executor, &conversation_id, &tool_use_id).await?;
    let answer_str = match &answer {
        serde_json::Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };

    let result_blocks = vec![ContentBlock::ToolResult {
        tool_use_id: tool_use_id.clone(),
        content: answer_str,
        is_error: None,
        duration_ms: None,
    }];
    let result_json = serde_json::to_string(&result_blocks)
        .map_err(|e| format!("Failed to serialize answer: {}", e))?;

    super::chat_storage::create_user_message_raw(&executor, &conversation_id, &result_json).await?;
    app.emit(
        "chat-message-added",
        serde_json::json!({"conversationId": conversation_id}),
    )
    .ok();

    let app_clone = app.clone();
    let executor_clone = executor.inner().clone();
    let conv_id = conversation_id.clone();
    tauri::async_runtime::spawn(async move {
        let _reservation = _action;
        let cancellation = app_clone.state::<CancellationState>();
        if let Err(e) = recovery::run_conversation_from_current_state(
            app_clone.clone(),
            executor_clone,
            conv_id,
            &cancellation,
            false,
        )
        .await
        {
            super::log_backend(
                "warn",
                &format!("[CHAT] Recovery after answer failed: {}", e),
            );
        }
    });

    Ok(())
}

/// Fetch the display-unit for a single message by IRI for targeted reactive updates.
/// Returns null when the message no longer has displayable content (e.g. pure tool_result).
#[tauri::command]
pub async fn chat__get_message_by_iri(
    message_iri: String,
    executor: State<'_, DbExecutor>,
) -> Result<Option<serde_json::Value>, String> {
    executor.read(move |conn| {
        if let Some(id) = crate::owl::get_iri_property(conn, &message_iri, "foundation:partOfConversation")
            .map_err(|e| e.to_string())?
        {
            if !history_reset::load_window(conn, &id)?.visible(&message_iri) {
                return Ok(None);
            }
        }
        let message_iris = vec![message_iri.clone()];

        let msg_triples_map = Individual::batch_load_triples(conn, &message_iris)
            .map_err(|e| format!("Failed to batch-load message triples: {}", e))?;

        let msg_triples = match msg_triples_map.get(&message_iri) {
            Some(t) => t,
            None => return Ok(None),
        };

        let all_block_iris: Vec<String> =
            super::chat_storage::triple_iris(msg_triples, "foundation:hasContentBlock");

        let block_triples_map = Individual::batch_load_triples(conn, &all_block_iris)
            .map_err(|e| format!("Failed to batch-load block triples: {}", e))?;

        let tool_use_iris: Vec<String> = block_triples_map.values()
            .flat_map(|triples| {
                triples.iter()
                    .filter(|t| t.predicate == "anthropic:resultOf")
                    .filter_map(|t| t.object.as_iri().map(|s| s.to_string()))
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let tool_use_triples_map = Individual::batch_load_triples(conn, &tool_use_iris)
            .map_err(|e| format!("Failed to batch-load tool-use block triples: {}", e))?;

        let file_iris: Vec<String> = block_triples_map.values()
            .flat_map(|triples| {
                triples.iter()
                    .filter(|t| t.predicate == "rdf:type" && t.object.as_iri() == Some("foundation:FileRefBlock"))
                    .flat_map(|_| triples.iter()
                        .filter(|t| t.predicate == "foundation:fileRef")
                        .filter_map(|t| t.object.as_iri().map(|s| s.to_string())))
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let file_triples_map = Individual::batch_load_triples(conn, &file_iris)
            .map_err(|e| format!("Failed to batch-load file triples: {}", e))?;

        let file_type_iris: Vec<String> = file_triples_map.values()
            .flat_map(|triples| {
                triples.iter()
                    .filter(|t| t.predicate == "foundation:hasFileType")
                    .filter_map(|t| t.object.as_iri().map(|s| s.to_string()))
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let file_type_triples_map = Individual::batch_load_triples(conn, &file_type_iris)
            .map_err(|e| format!("Failed to batch-load file type triples: {}", e))?;

        let block_iris_ordered = super::chat_storage::triple_iris(msg_triples, "foundation:hasContentBlock");
        let mut indexed_blocks: Vec<(i64, ContentBlock)> = block_iris_ordered.iter()
            .filter_map(|block_iri| {
                block_triples_map.get(block_iri)
                    .and_then(|bt| super::chat_storage::parse_content_block_from_batch(bt, &tool_use_triples_map))
            })
            .collect();
        indexed_blocks.sort_by_key(|(idx, _)| *idx);
        let mut blocks: Vec<ContentBlock> = indexed_blocks.into_iter().map(|(_, b)| b).collect();

        if blocks.is_empty() {
            return Ok(None);
        }

        let role = super::chat_storage::triple_str(msg_triples, "foundation:role").unwrap_or_default();

        if role == "assistant" {
            let model = super::chat_storage::triple_str(msg_triples, "foundation:model");
            filter_stored_gemma_channels(model.as_deref(), &mut blocks);
        }

        let resolved_tool_results = if role == "assistant" {
            match msg_triples.iter().find(|t| t.predicate == "foundation:partOfConversation")
                .and_then(|t| t.object.as_iri())
            {
                Some(conversation) => resolve_display_tool_results(conn, conversation, &blocks, &block_triples_map)?,
                None => Default::default(),
            }
        } else {
            Default::default()
        };

        let timestamp = msg_triples.iter()
            .find(|t| t.predicate == "foundation:sentAt")
            .and_then(|t| if let Object::DateTime(rfc) = &t.object {
                chrono::DateTime::parse_from_rfc3339(rfc).ok().map(|dt| dt.timestamp_millis())
            } else { None })
            .unwrap_or(0);

        let resolve_attachments = |blocks: &[ContentBlock]| -> Vec<serde_json::Value> {
            blocks.iter().filter_map(|block| {
                let ContentBlock::FileRef { file_iri, file_name, .. } = block else { return None; };
                let file_triples = file_triples_map.get(file_iri.as_str())?;
                let file_path = super::chat_storage::triple_str(file_triples, "foundation:filePath")
                    .map(|p| crate::paths::resolve_path(&p).to_string_lossy().into_owned())?;
                let file_size = super::chat_storage::triple_int(file_triples, "foundation:fileSize").unwrap_or(0);
                let mime_type = file_triples.iter()
                    .find(|t| t.predicate == "foundation:hasFileType")
                    .and_then(|t| t.object.as_iri())
                    .and_then(|ft_iri| file_type_triples_map.get(ft_iri))
                    .and_then(|ft_triples| super::chat_storage::triple_str(ft_triples, "foundation:mimeType"))
                    .unwrap_or_else(|| "application/octet-stream".to_string());
                Some(serde_json::json!({
                    "fileName": file_name,
                    "filePath": file_path,
                    "fileSize": file_size,
                    "mimeType": mime_type,
                }))
            }).collect()
        };

        let unit = match role.as_str() {
            "user" => {
                let only_tool_results = blocks.iter().all(|b| matches!(b, ContentBlock::ToolResult { .. }));
                if only_tool_results { return Ok(None); }
                let has_text = blocks.iter().any(|b| matches!(b, ContentBlock::Text { .. }));
                if !has_text { return Ok(None); }
                let text = blocks.iter().filter_map(|b| {
                    if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }
                }).collect::<Vec<_>>().join(" ");
                let attachments = resolve_attachments(&blocks);
                let subconscious_entities: Vec<subconscious::SubconsciousEntity> =
                    super::chat_storage::triple_str(msg_triples, "foundation:subconsciousContext")
                        .and_then(|v| serde_json::from_str(&v).ok())
                        .unwrap_or_default();
                Some(serde_json::json!({
                    "type": "user",
                    "iri": message_iri,
                    "text": text,
                    "attachments": attachments,
                    "timestamp": timestamp,
                    "subconscious_entities": subconscious_entities,
                }))
            }
            "assistant" => {
                let has_question = blocks.iter().any(structured_question::is_question);
                let has_tool_use = blocks.iter().any(|b| {
                    matches!(b, ContentBlock::ToolUse { .. }) && !structured_question::is_question(b)
                });
                let has_text = blocks.iter().any(|b| matches!(b, ContentBlock::Text { .. }));
                let has_thinking = blocks.iter().any(|b| matches!(b, ContentBlock::Thinking { .. }));

                if has_question {
                    None // question blocks need full context for answer resolution
                } else if has_tool_use {
                    let tool_calls: Vec<serde_json::Value> = blocks.iter().filter_map(|b| {
                        let ContentBlock::ToolUse { id, name, input, reason } = b else { return None; };
                        if structured_question::is_question(b) { return None; }
                        let (result, is_error, duration_ms) = resolved_tool_results.get(id)
                            .map(|(content, error, duration)| (Some(content), *error, *duration))
                            .unwrap_or((None, false, None));
                        Some(serde_json::json!({
                            "name": name,
                            "input": input,
                            "result": result,
                            "is_error": is_error,
                            "reason": reason,
                            "duration_ms": duration_ms,
                        }))
                    }).collect();
                    let reasoning = {
                        let parts: Vec<String> = blocks.iter().filter_map(|b| {
                            if let ContentBlock::Thinking { thinking, .. } = b { Some(thinking.clone()) } else { None }
                        }).collect();
                        if parts.is_empty() { None } else { Some(parts.join("\n\n")) }
                    };
                    if tool_calls.is_empty() { None } else {
                        Some(serde_json::json!({
                            "type": "tool_use",
                            "is_routing": super::chat_storage::triple_str(msg_triples, "foundation:model").as_deref() == Some(delegation_routing::ROUTING_MODEL),
                            "input_tokens": super::chat_storage::triple_int(msg_triples, "foundation:inputTokens"),
                            "output_tokens": super::chat_storage::triple_int(msg_triples, "foundation:outputTokens"),
                            "iri": message_iri,
                            "tool_calls": tool_calls,
                            "reasoning": reasoning,
                            "timestamp": timestamp,
                        }))
                    }
                } else if has_text || has_thinking {
                    let text = blocks.iter().filter_map(|b| {
                        if let ContentBlock::Text { text } = b { Some(text.as_str()) } else { None }
                    }).collect::<Vec<_>>().join("\n\n");
                    let reasoning = {
                        let parts: Vec<String> = blocks.iter().filter_map(|b| {
                            if let ContentBlock::Thinking { thinking, .. } = b { Some(thinking.clone()) } else { None }
                        }).collect();
                        if parts.is_empty() { None } else { Some(parts.join("\n\n")) }
                    };
                    let input_tokens = super::chat_storage::triple_int(msg_triples, "foundation:inputTokens");
                    let output_tokens = super::chat_storage::triple_int(msg_triples, "foundation:outputTokens");
                    let estimated_cost = msg_triples.iter()
                        .find(|t| t.predicate == "foundation:estimatedCost")
                        .and_then(|t| match &t.object {
                            Object::Number(n) => Some(*n),
                            Object::Literal { value, .. } => value.parse::<f64>().ok(),
                            _ => None,
                        });
                    if !text.is_empty() || reasoning.is_some() {
                        Some(serde_json::json!({
                            "type": "text",
                            "is_routing": super::chat_storage::triple_str(msg_triples, "foundation:model").as_deref() == Some(delegation_routing::ROUTING_MODEL),
                            "iri": message_iri,
                            "text": text,
                            "reasoning": reasoning,
                            "timestamp": timestamp,
                            "is_task_receipt": super::chat_storage::triple_str(msg_triples, "foundation:stopReason")
                                .as_deref() == Some(super::chat_storage::TASK_RECEIPT_STOP_REASON),
                            "input_tokens": input_tokens,
                            "output_tokens": output_tokens,
                            "generation_duration_ms": super::chat_storage::response_generation_duration_ms(msg_triples),
                            "estimated_cost": estimated_cost,
                        }))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            "compaction" => {
                let text = blocks.iter().find_map(|b| {
                    if let ContentBlock::CompactionSummary { text } = b { Some(text.clone()) } else { None }
                }).unwrap_or_default();
                if text.is_empty() { None } else {
                    Some(serde_json::json!({
                        "type": "compaction",
                        "iri": message_iri,
                        "text": text,
                        "timestamp": timestamp,
                    }))
                }
            }
            _ => None,
        };

        Ok(unit)
    }).await
}

/// Returns the max(tx) across all triples for a given conversation's messages,
/// giving the frontend a cursor for lossless replay on subscription.
// Tool results are persisted in separate messages. Resolve only results
// belonging to the same conversation when refreshing a displayed tool use.
fn resolve_display_tool_results(
    conn: &crate::owl::Connection,
    conversation: &str,
    blocks: &[ContentBlock],
    block_triples: &std::collections::HashMap<String, Vec<crate::owl::Triple>>,
) -> Result<std::collections::HashMap<String, (String, bool, Option<u64>)>, String> {
    let result_messages: Vec<String> = blocks.iter().filter_map(|block| {
        let ContentBlock::ToolUse { id, .. } = block else { return None; };
        crate::core_ontology::chat::find_tool_result_message_iri(conn, id, conversation)
    }).collect::<std::collections::HashSet<_>>().into_iter().collect();
    let messages = Individual::batch_load_triples(conn, &result_messages)
        .map_err(|e| format!("Failed to load tool result messages: {e}"))?;
    let result_blocks: Vec<String> = messages.values().flat_map(|triples|
        super::chat_storage::triple_iris(triples, "foundation:hasContentBlock")
    ).collect();
    let results = Individual::batch_load_triples(conn, &result_blocks)
        .map_err(|e| format!("Failed to load tool result blocks: {e}"))?;
    let mut resolved = std::collections::HashMap::new();
    for triples in results.values() {
        if let Some((_, ContentBlock::ToolResult { tool_use_id, content, is_error, duration_ms })) =
            super::chat_storage::parse_content_block_from_batch(triples, block_triples)
        {
            resolved.insert(tool_use_id, (content, is_error.unwrap_or(false), duration_ms));
        }
    }
    Ok(resolved)
}

#[tauri::command]
pub async fn chat__get_conversation_snapshot_tx(
    conversation_id: String,
    executor: State<'_, DbExecutor>,
) -> Result<i64, String> {
    executor
        .read(move |conn| {
            let tx: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(t.tx), 0)
             FROM triples t
             WHERE t.subject IN (
                 SELECT subject FROM triples
                 WHERE predicate = 'foundation:partOfConversation'
                   AND object = ?1
                   AND retracted = 0
                   AND is_current = 1
             )",
                    rusqlite::params![conversation_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            Ok(tx)
        })
        .await
}

#[cfg(test)]
mod displayed_tool_result_tests {
    use super::{resolve_display_tool_results, ContentBlock};
    use crate::eavto::{store, test_helpers::setup_test_db, Object, Triple};
    use crate::owl::Individual;

    #[test]
    fn displayed_tool_result_is_scoped_to_its_conversation() {
        let mut conn = setup_test_db();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let lit = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Literal {
            value: v.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let facts = vec![
            iri("test:use", "rdf:type", "anthropic:ToolUseBlock"),
            lit("test:use", "anthropic:toolUseId", "call-1"),
            iri("test:result", "rdf:type", "anthropic:ToolResultBlock"),
            iri("test:result", "anthropic:resultOf", "test:use"),
            lit("test:result", "anthropic:resultContent", "finished"),
            lit("test:result", "anthropic:isError", "false"),
            iri("test:message", "foundation:hasContentBlock", "test:result"),
            iri("test:message", "foundation:partOfConversation", "test:conversation"),
        ];
        store::assert_triples(&mut conn, &facts, "test").unwrap();
        let triples = Individual::batch_load_triples(&conn, &["test:use".into()]).unwrap();
        let blocks = vec![ContentBlock::ToolUse {
            id: "call-1".into(), name: "search".into(), input: serde_json::json!({}), reason: None,
        }];
        let found = resolve_display_tool_results(&conn, "test:conversation", &blocks, &triples).unwrap();
        assert_eq!(found.get("call-1").map(|r| r.0.as_str()), Some("finished"));
        assert!(resolve_display_tool_results(&conn, "test:other", &blocks, &triples).unwrap().is_empty());
    }
}
