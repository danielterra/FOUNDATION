use crate::owl::DbExecutor;
use crate::owl::{Connection, Individual, Object, Triple};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        source: ImageSource,
    },
    CameraRef {
        file_path: String,
        token_estimate: usize,
    },
    Document {
        source: DocumentSource,
    },
    FileRef {
        file_iri: String,
        file_name: String,
        token_estimate: usize,
        /// AI-generated summary populated at load time from `foundation:aiSummary`.
        /// Not persisted — derived from the knowledge base on every history load.
        #[serde(skip, default)]
        ai_summary: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        duration_ms: Option<u64>,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
    QuestionOutput {
        id: String,
        question: String,
        question_type: String,
        #[serde(default)]
        options: Vec<String>,
    },
    CompactionSummary {
        text: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageSource {
    #[serde(rename = "type")]
    pub source_type: String,
    pub media_type: String,
    pub data: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentSource {
    #[serde(rename = "type")]
    pub source_type: String,
    pub media_type: String,
    pub data: String,
}

/// A message in an AI conversation
#[derive(Debug, Clone, Serialize)]
pub struct AIConversationMessage {
    #[serde(skip)]
    pub(crate) tool_result_refs: Vec<(String, String)>,
    pub iri: String,
    pub role: String,
    pub content: Vec<ContentBlock>,
    pub timestamp: i64,
    pub token_count: Option<usize>,
    pub model: Option<String>,
    pub stop_reason: Option<String>,
    pub input_tokens: Option<usize>,
    pub output_tokens: Option<usize>,
}

pub async fn create_user_message(
    executor: &DbExecutor,
    conversation_id: &str,
    text: &str,
) -> Result<String, String> {
    let blocks = vec![ContentBlock::Text {
        text: text.to_string(),
    }];
    create_message_with_priority(
        executor,
        conversation_id,
        "user",
        blocks,
        None,
        None,
        None,
        crate::write_priority::USER_ACTION,
        false,
    )
    .await
    .map(|(iri, _)| iri)
}

pub async fn create_user_message_with_blocks(
    executor: &DbExecutor,
    conversation_id: &str,
    blocks: Vec<ContentBlock>,
) -> Result<String, String> {
    create_message_with_priority(
        executor,
        conversation_id,
        "user",
        blocks,
        None,
        None,
        None,
        crate::write_priority::USER_ACTION,
        false,
    )
    .await
    .map(|(iri, _)| iri)
}

pub async fn create_user_message_raw(
    executor: &DbExecutor,
    conversation_id: &str,
    content_json: &str,
) -> Result<String, String> {
    let blocks: Vec<ContentBlock> = serde_json::from_str(content_json)
        .map_err(|e| format!("Failed to parse content JSON: {}", e))?;
    create_message_with_priority(
        executor,
        conversation_id,
        "user",
        blocks,
        None,
        None,
        None,
        crate::write_priority::USER_ACTION,
        false,
    )
    .await
    .map(|(iri, _)| iri)
}

// @ac foundation:AcceptanceCriterion_1798551930767
// A task summary has its own measurement. Never borrow its parent turn's start.
#[derive(Clone, Copy)]
pub(crate) enum ResponseClock {
    Accepted(std::time::Instant),
    Measured(i64),
}

impl ResponseClock {
    pub(crate) fn at_write(self, now: std::time::Instant) -> Option<i64> {
        match self {
            Self::Accepted(start) => i64::try_from(now.checked_duration_since(start)?.as_millis()).ok(),
            Self::Measured(ms) => (ms >= 0).then_some(ms),
        }
    }
}

pub(crate) async fn create_assistant_message(
    executor: &DbExecutor,
    conversation_id: &str,
    content_json: &str,
    model: &str,
    stop_reason: &str,
    tokens: Option<(usize, usize, usize, usize)>,
    response_clock: Option<ResponseClock>,
) -> Result<String, String> {
    let blocks: Vec<ContentBlock> = serde_json::from_str(content_json)
        .map_err(|e| format!("Failed to parse content JSON: {}", e))?;
    create_message_with_cutoff(
        executor,
        conversation_id,
        "assistant",
        blocks,
        Some(model),
        Some(stop_reason),
        tokens,
        crate::write_priority::DEFAULT,
        false,
        None,
        None,
        response_clock,
    )
    .await
    .map(|(iri, _)| iri)
}

pub(crate) async fn create_message(
    executor: &DbExecutor,
    conversation_id: &str,
    role: &str,
    blocks: Vec<ContentBlock>,
    model: Option<&str>,
    stop_reason: Option<&str>,
    tokens: Option<(usize, usize, usize, usize)>,
) -> Result<String, String> {
    create_message_with_priority(
        executor,
        conversation_id,
        role,
        blocks,
        model,
        stop_reason,
        tokens,
        crate::write_priority::DEFAULT,
        false,
    )
    .await
    .map(|(iri, _)| iri)
}

pub(crate) async fn create_message_with_result_refs(
    executor: &DbExecutor,
    conversation_id: &str,
    role: &str,
    blocks: Vec<ContentBlock>,
) -> Result<(String, Vec<(String, String)>), String> {
    create_message_with_priority(
        executor, conversation_id, role, blocks, None, None, None,
        crate::write_priority::DEFAULT,
        true,
    ).await
}

async fn create_message_with_priority(
    executor: &DbExecutor,
    conversation_id: &str,
    role: &str,
    blocks: Vec<ContentBlock>,
    model: Option<&str>,
    stop_reason: Option<&str>,
    tokens: Option<(usize, usize, usize, usize)>,
    priority: u8,
    collect_result_refs: bool,
) -> Result<(String, Vec<(String, String)>), String> {
    create_message_with_cutoff(executor, conversation_id, role, blocks, model, stop_reason,
        tokens, priority, collect_result_refs, None, None, None).await
}

pub(crate) const TASK_RECEIPT_STOP_REASON: &str = "task_receipt";

struct Receipt {
    task: String,
    run: i64,
    digest: String,
    status: String,
    pending: Option<super::chat::task_return::Job>,
}

// @ac foundation:AcceptanceCriterion_1798546504416
// The proof of delivery and the user-facing answer commit together. A crash
// cannot leave a visible answer without its idempotency key or vice versa.
pub(crate) async fn publish_task_return(
    executor: &DbExecutor,
    job: super::chat::task_return::Job,
    text: &str,
    model: Option<&str>,
    tokens: Option<(usize, usize, usize, usize)>,
    duration: Option<i64>,
) -> Result<Option<String>, String> {
    use sha2::{Digest, Sha256};
    let conversation = job.conversation.clone();
    let receipt = Receipt {
        task: job.task.clone(), run: job.pending.run,
        digest: hex::encode(Sha256::digest(text.as_bytes())),
        status: job.pending.status.clone(), pending: Some(job),
    };
    let (iri, _) = create_message_with_cutoff(
        executor, &conversation, "assistant", vec![ContentBlock::Text { text: text.to_owned() }],
        model, Some(TASK_RECEIPT_STOP_REASON), tokens, crate::write_priority::USER_ACTION,
        false, None, Some(receipt), duration.map(ResponseClock::Measured),
    ).await?;
    Ok((!iri.is_empty()).then_some(iri))
}

/// Deliver a delegated result once per task execution. A duplicate returns no new message.
// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798410424454
pub(crate) async fn create_delegated_result_message(
    executor: &DbExecutor, conversation: &str, task: &str, run: i64, status: &str, text: &str,
) -> Result<Option<String>, String> {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(text.as_bytes()));
    let (iri, _) = create_message_with_cutoff(
        executor, conversation, "assistant", vec![ContentBlock::Text { text: text.to_owned() }],
        None, Some(TASK_RECEIPT_STOP_REASON), None, crate::write_priority::USER_ACTION, false, None,
        Some(Receipt { task: task.to_owned(), run, digest, status: status.to_owned(), pending: None }), None,
    ).await?;
    Ok((!iri.is_empty()).then_some(iri))
}

/// Store the summary and its cutoff in one transaction.
pub(crate) async fn create_compaction_message(
    executor: &DbExecutor, conversation_id: &str, summary: String, cutoff: &str,
) -> Result<String, String> {
    create_message_with_cutoff(executor, conversation_id, "compaction",
        vec![ContentBlock::CompactionSummary { text: summary }], None, None, None,
        crate::write_priority::DEFAULT, false, Some(cutoff.to_owned()), None, None)
        .await.map(|(iri, _)| iri)
}

async fn create_message_with_cutoff(
    executor: &DbExecutor,
    conversation_id: &str,
    role: &str,
    blocks: Vec<ContentBlock>,
    model: Option<&str>,
    stop_reason: Option<&str>,
    tokens: Option<(usize, usize, usize, usize)>,
    priority: u8,
    collect_result_refs: bool,
    cutoff: Option<String>,
    receipt: Option<Receipt>,
    response_clock: Option<ResponseClock>,
) -> Result<(String, Vec<(String, String)>), String> {
    let timestamp = chrono::Utc::now().timestamp_millis();
    let message_iri = if let Some(Receipt { task, run, .. }) = &receipt {
        use sha2::{Digest, Sha256};
        let key = serde_json::to_vec(&(conversation_id, task, run)).map_err(|error| error.to_string())?;
        format!("foundation:AIConversationMessage_TaskReceipt_{}", hex::encode(Sha256::digest(key)))
    } else {
        format!("foundation:AIConversationMessage_{}", timestamp)
    };

    let token_count = calculate_content_tokens(&blocks);

    let msg_iri_clone = message_iri.clone();
    let conversation_iri = conversation_id.to_string();
    let role_str = role.to_string();
    let model_opt = model.map(|s| s.to_string());
    let stop_reason_opt = stop_reason.map(|s| s.to_string());

    let (refs_tx, refs_rx) = tokio::sync::oneshot::channel();
    let created_iri = executor
        .write_with_priority(priority, move |conn| {
            let atomic = cutoff.is_some() || receipt.is_some() || response_clock.is_some();
            let write_message = |conn: &mut Connection| {
            if let Some(Receipt { task, run, digest, pending, .. }) = &receipt {
                if let Some(job) = pending {
                    if !job.current(conn)? {
                        let _ = refs_tx.send(Vec::new());
                        return Ok(String::new());
                    }
                }
                if crate::commands::chat::focus::receipt_exists(conn, &conversation_iri, task, *run, digest)? {
                    let _ = refs_tx.send(Vec::new());
                    return Ok(String::new());
                }
            }
            // Build all triples in memory first, then insert in a single append_triples call.
            // This bypasses the OWL validation pipeline (has_prop + cardinality + domain/range
            // checks) that add_property runs per-property. For a brand-new IRI every check
            // trivially returns "no existing value", making them pure overhead.
            let mut triples: Vec<Triple> = Vec::with_capacity(32);
            let lit = |value: String, datatype: &str| Object::Literal {
                value,
                datatype: Some(datatype.to_string()),
                language: None,
            };

            triples.push(Triple::new(
                &msg_iri_clone,
                "rdf:type",
                Object::Iri("foundation:AIConversationMessage".to_string()),
            ));
            triples.push(Triple::new(
                &msg_iri_clone,
                "rdfs:label",
                lit(format!("{} message", role_str), "xsd:string"),
            ));
            triples.push(Triple::new(
                &msg_iri_clone,
                "foundation:role",
                lit(role_str.clone(), "xsd:string"),
            ));
            triples.push(Triple::new(
                &msg_iri_clone,
                "foundation:sentAt",
                Object::DateTime(
                    chrono::DateTime::from_timestamp_millis(timestamp)
                        .unwrap_or_default()
                        .to_rfc3339(),
                ),
            ));
            triples.push(Triple::new(
                &msg_iri_clone,
                "foundation:partOfConversation",
                Object::Iri(conversation_iri.clone()),
            ));
            triples.push(Triple::new(
                &msg_iri_clone,
                "foundation:tokenCount",
                Object::Integer(token_count as i64),
            ));

            if role_str == "user" {
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:sender",
                    Object::Iri("foundation:ThisUser".to_string()),
                ));
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:receiver",
                    Object::Iri("foundation:LocalAIAssistant".to_string()),
                ));
            } else {
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:sender",
                    Object::Iri("foundation:LocalAIAssistant".to_string()),
                ));
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:receiver",
                    Object::Iri("foundation:ThisUser".to_string()),
                ));
            }

            if let Some((input, output, cache_creation, cache_read)) = tokens {
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:inputTokens",
                    Object::Integer(input as i64),
                ));
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:outputTokens",
                    Object::Integer(output as i64),
                ));
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:cacheCreationTokens",
                    Object::Integer(cache_creation as i64),
                ));
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:cacheReadTokens",
                    Object::Integer(cache_read as i64),
                ));
                if let Some(model_str) = &model_opt {
                    if let Some(cost) = estimate_call_cost(
                        conn,
                        model_str,
                        input as u32,
                        output as u32,
                        cache_creation as u32,
                        cache_read as u32,
                    ) {
                        triples.push(Triple::new(
                            &msg_iri_clone,
                            "foundation:estimatedCost",
                            Object::Number(cost),
                        ));
                    }
                }
            }
            if let Some(model_str) = &model_opt {
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:model",
                    lit(model_str.clone(), "xsd:string"),
                ));
            }
            if let Some(stop_str) = &stop_reason_opt {
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:stopReason",
                    lit(stop_str.clone(), "xsd:string"),
                ));
            }

            let block_identity = msg_iri_clone.trim_start_matches("foundation:AIConversationMessage_");
            let block_iris = collect_block_triples(conn, &conversation_iri, &blocks, block_identity, &mut triples)?;
            for block_iri in &block_iris {
                triples.push(Triple::new(
                    &msg_iri_clone,
                    "foundation:hasContentBlock",
                    Object::Iri(block_iri.clone()),
                ));
            }

            crate::owl::batch_insert_triples(conn, &triples, "ai")
                .map_err(|e| format!("Failed to create message: {}", e))?;

            // Tool results also have wire role "user". They are not a
            // human utterance and must never enter the fact extractor.
            if role_str == "user"
                && !blocks.is_empty()
                && blocks.iter().all(|b| matches!(b, ContentBlock::Text { .. }))
                && stop_reason_opt.as_deref() != Some(TASK_RECEIPT_STOP_REASON)
                && crate::owl::get_iri_property(
                    conn,
                    &conversation_iri,
                    "foundation:ingestionInternalSession",
                )
                .map_err(|error| error.to_string())?
                .is_none()
            {
                crate::core_ontology::ingestion::enqueue_source_item(
                    conn,
                    "ai_conversation",
                    &conversation_iri,
                    &msg_iri_clone,
                    &msg_iri_clone,
                )?;
            }

            if let Some(cutoff) = cutoff {
                Individual::clear_property(conn, &conversation_iri, "foundation:summaryUpToMessage", "ai")
                    .map_err(|e| format!("Failed to clear summary cutoff: {e}"))?;
                Individual::new(&conversation_iri).add_property(
                    conn, "foundation:summaryUpToMessage", vec![Object::Iri(cutoff)], "ai",
                ).map_err(|e| format!("Failed to set summary cutoff: {e}"))?;
            }
            crate::owl::touch(conn, &conversation_iri);

            let refs = if collect_result_refs
                && blocks.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. }))
                && result_refs_allowed(conn) {
                block_iris.iter().zip(blocks.iter()).filter_map(|(iri, block)| {
                    match block {
                        ContentBlock::ToolResult { tool_use_id, .. } if !tool_use_id.is_empty() =>
                            Some((tool_use_id.clone(), iri.clone())),
                        _ => None,
                    }
                }).collect()
            } else {
                Vec::new()
            };
            if let Some(Receipt { task, run, digest, status, .. }) = &receipt {
                crate::commands::chat::focus::record_receipt(
                    conn, &conversation_iri, task, *run, digest, &msg_iri_clone, Some(status)
                )?;
            }
            // Read the clock after the final content is written, in the same
            // transaction. This includes the writer queue, without a partial event.
            if let Some(ms) = response_clock.and_then(|clock| clock.at_write(std::time::Instant::now())) {
                crate::owl::batch_insert_triples(conn, &[Triple::new(
                    &msg_iri_clone,
                    crate::core_ontology::chat::RESPONSE_GENERATION_DURATION_MS,
                    Object::Integer(ms),
                )], "ai").map_err(|e| format!("Failed to record response duration: {e}"))?;
            }
            let _ = refs_tx.send(refs);
            Ok(msg_iri_clone)
            };
            if atomic { crate::owl::with_transaction(conn, write_message) } else { write_message(conn) }
        })
        .await?;
    // Consume provenance only after the writer reports success.
    let result_refs = refs_rx.await.map_err(|_| "Result references unavailable".to_string())?;

    if !created_iri.is_empty() {
        crate::search::enqueue_reindex_subjects(&[created_iri.clone()]);
    }

    Ok((created_iri, result_refs))
}

// Use the same property restrictions as read_property_page. Fail closed if
// the secret configuration cannot be read.
fn result_refs_allowed(conn: &Connection) -> bool {
    let property = "anthropic:resultContent";
    !crate::core_ontology::whatsapp::is_internal_payload_property(property)
        && crate::core_ontology::property_configuration::secret_property_iris(conn)
            .is_ok_and(|secrets| !secrets.contains(property))
}

/// Collect triples for all content blocks into `out`, returning the block IRIs.
/// Does NOT write to the DB — the caller is responsible for the actual insert.
/// Used by `create_message` to batch all writes into a single `append_triples` call.
fn collect_block_triples(
    conn: &Connection,
    conversation: &str,
    blocks: &[ContentBlock],
    message_identity: &str,
    out: &mut Vec<Triple>,
) -> Result<Vec<String>, String> {
    let lit = |value: String, datatype: &str| Object::Literal {
        value,
        datatype: Some(datatype.to_string()),
        language: None,
    };
    let mut block_iris = Vec::new();

    for (index, block) in blocks.iter().enumerate() {
        let (class_iri, suffix) = match block {
            ContentBlock::Text { .. } => ("anthropic:TextBlock", "TextBlock"),
            ContentBlock::ToolUse { .. } => ("anthropic:ToolUseBlock", "ToolUseBlock"),
            ContentBlock::ToolResult { .. } => ("anthropic:ToolResultBlock", "ToolResultBlock"),
            ContentBlock::Thinking { .. } => ("anthropic:ThinkingBlock", "ThinkingBlock"),
            ContentBlock::RedactedThinking { .. } => {
                ("anthropic:RedactedThinkingBlock", "RedactedThinkingBlock")
            }
            ContentBlock::Image { .. } => ("anthropic:ImageBlock", "ImageBlock"),
            ContentBlock::Document { .. } => ("anthropic:DocumentBlock", "DocumentBlock"),
            ContentBlock::QuestionOutput { .. } => {
                ("foundation:QuestionOutputBlock", "QuestionOutputBlock")
            }
            ContentBlock::CameraRef { .. } => ("foundation:CameraRefBlock", "CameraRefBlock"),
            ContentBlock::FileRef { .. } => ("foundation:FileRefBlock", "FileRefBlock"),
            ContentBlock::CompactionSummary { .. } => (
                "foundation:CompactionSummaryBlock",
                "CompactionSummaryBlock",
            ),
        };
        let prefix_end = class_iri.find(':').map(|i| i + 1).unwrap_or(0);
        let block_iri = format!(
            "{}{}_{}_{}",
            &class_iri[..prefix_end],
            suffix,
            message_identity,
            index
        );

        out.push(Triple::new(
            &block_iri,
            "rdf:type",
            Object::Iri(class_iri.to_string()),
        ));
        out.push(Triple::new(
            &block_iri,
            "rdfs:label",
            lit(suffix.to_string(), "xsd:string"),
        ));
        out.push(Triple::new(
            &block_iri,
            "foundation:blockIndex",
            Object::Integer(index as i64),
        ));

        match block {
            ContentBlock::Text { text } => {
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:text",
                    lit(text.clone(), "xsd:string"),
                ));
            }
            ContentBlock::ToolUse {
                id,
                name,
                input,
                reason,
            } => {
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:toolUseId",
                    lit(id.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:toolName",
                    lit(name.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:toolInput",
                    lit(
                        serde_json::to_string(input).unwrap_or_default(),
                        "xsd:string",
                    ),
                ));
                if let Some(r) = reason {
                    out.push(Triple::new(
                        &block_iri,
                        "foundation:toolCallReason",
                        lit(r.clone(), "xsd:string"),
                    ));
                }
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                duration_ms,
            } => {
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:resultContent",
                    lit(content.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:isError",
                    lit(is_error.unwrap_or(false).to_string(), "xsd:boolean"),
                ));
                if let Some(d) = duration_ms {
                    out.push(Triple::new(
                        &block_iri,
                        "foundation:durationMs",
                        lit(d.to_string(), "xsd:integer"),
                    ));
                }
                if !tool_use_id.is_empty() {
                    let after = super::chat::history_reset::boundary(conn, conversation)?;
                    let found = crate::core_ontology::chat::current_tool_use(
                        conn, conversation, after, tool_use_id,
                    ).map_err(|error| error.to_string())?;
                    if let Some(ref_iri) = found {
                        out.push(Triple::new(
                            &block_iri,
                            "anthropic:resultOf",
                            Object::Iri(ref_iri),
                        ));
                    }
                }
            }
            ContentBlock::Thinking {
                thinking,
                signature,
            } => {
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:thinking",
                    lit(thinking.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:signature",
                    lit(signature.clone(), "xsd:string"),
                ));
            }
            ContentBlock::RedactedThinking { data } => {
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:redactedData",
                    lit(data.clone(), "xsd:string"),
                ));
            }
            ContentBlock::Image { source } => {
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:mediaType",
                    lit(source.media_type.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:imageData",
                    lit(source.data.clone(), "xsd:string"),
                ));
            }
            ContentBlock::Document { source } => {
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:mediaType",
                    lit(source.media_type.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "anthropic:documentData",
                    lit(source.data.clone(), "xsd:string"),
                ));
            }
            ContentBlock::QuestionOutput {
                id,
                question,
                question_type,
                options,
            } => {
                out.push(Triple::new(
                    &block_iri,
                    "foundation:questionToolUseId",
                    lit(id.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "foundation:questionText",
                    lit(question.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "foundation:questionType",
                    lit(question_type.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "foundation:questionOptions",
                    lit(
                        serde_json::to_string(options).unwrap_or_else(|_| "[]".to_string()),
                        "xsd:string",
                    ),
                ));
            }
            ContentBlock::CameraRef {
                file_path,
                token_estimate,
            } => {
                out.push(Triple::new(
                    &block_iri,
                    "foundation:cameraFilePath",
                    lit(file_path.clone(), "xsd:anyURI"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "foundation:tokenEstimate",
                    Object::Integer(*token_estimate as i64),
                ));
            }
            ContentBlock::FileRef {
                file_iri,
                file_name,
                token_estimate,
                ..
            } => {
                out.push(Triple::new(
                    &block_iri,
                    "foundation:fileRef",
                    Object::Iri(file_iri.clone()),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "foundation:attachedFileName",
                    lit(file_name.clone(), "xsd:string"),
                ));
                out.push(Triple::new(
                    &block_iri,
                    "foundation:tokenEstimate",
                    Object::Integer(*token_estimate as i64),
                ));
            }
            ContentBlock::CompactionSummary { text } => {
                out.push(Triple::new(
                    &block_iri,
                    "foundation:summaryText",
                    lit(text.clone(), "xsd:string"),
                ));
            }
        }

        block_iris.push(block_iri);
    }
    Ok(block_iris)
}

/// Save content blocks as OWL individuals linked to the given message IRI.
/// Returns the list of block IRIs created.
pub fn save_content_blocks(
    conn: &mut Connection,
    message_iri: &str,
    message_timestamp: i64,
    blocks: &[ContentBlock],
) -> Result<Vec<String>, String> {
    let msg = Individual::new(message_iri);
    let mut block_iris = Vec::new();

    for (index, block) in blocks.iter().enumerate() {
        let (class_iri, block_iri_suffix) = match block {
            ContentBlock::Text { .. } => ("anthropic:TextBlock", "TextBlock"),
            ContentBlock::ToolUse { .. } => ("anthropic:ToolUseBlock", "ToolUseBlock"),
            ContentBlock::ToolResult { .. } => ("anthropic:ToolResultBlock", "ToolResultBlock"),
            ContentBlock::Thinking { .. } => ("anthropic:ThinkingBlock", "ThinkingBlock"),
            ContentBlock::RedactedThinking { .. } => {
                ("anthropic:RedactedThinkingBlock", "RedactedThinkingBlock")
            }
            ContentBlock::Image { .. } => ("anthropic:ImageBlock", "ImageBlock"),
            ContentBlock::Document { .. } => ("anthropic:DocumentBlock", "DocumentBlock"),
            ContentBlock::QuestionOutput { .. } => {
                ("foundation:QuestionOutputBlock", "QuestionOutputBlock")
            }
            ContentBlock::CameraRef { .. } => ("foundation:CameraRefBlock", "CameraRefBlock"),
            ContentBlock::FileRef { .. } => ("foundation:FileRefBlock", "FileRefBlock"),
            ContentBlock::CompactionSummary { .. } => (
                "foundation:CompactionSummaryBlock",
                "CompactionSummaryBlock",
            ),
        };

        let prefix_end = class_iri.find(':').map(|i| i + 1).unwrap_or(0);
        let block_iri = format!(
            "{}{}_{}_{}",
            &class_iri[..prefix_end],
            block_iri_suffix,
            message_timestamp,
            index
        );

        let ind = Individual::new(&block_iri);
        ind.assert(conn, class_iri, block_iri_suffix, "chat", "ai")
            .map_err(|e| format!("Failed to assert block {}: {}", block_iri, e))?;

        ind.add_property(
            conn,
            "foundation:blockIndex",
            vec![Object::Integer(index as i64)],
            "ai",
        )
        .map_err(|e| format!("Failed to set blockIndex: {}", e))?;

        match block {
            ContentBlock::Text { text } => {
                ind.add_property(
                    conn,
                    "anthropic:text",
                    vec![Object::Literal {
                        value: text.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set text: {}", e))?;
            }

            ContentBlock::ToolUse {
                id,
                name,
                input,
                reason,
            } => {
                let input_str = serde_json::to_string(input).unwrap_or_default();
                ind.add_property(
                    conn,
                    "anthropic:toolUseId",
                    vec![Object::Literal {
                        value: id.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set toolUseId: {}", e))?;
                ind.add_property(
                    conn,
                    "anthropic:toolName",
                    vec![Object::Literal {
                        value: name.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set toolName: {}", e))?;
                ind.add_property(
                    conn,
                    "anthropic:toolInput",
                    vec![Object::Literal {
                        value: input_str,
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set toolInput: {}", e))?;
                if let Some(r) = reason {
                    ind.add_property(
                        conn,
                        "foundation:toolCallReason",
                        vec![Object::Literal {
                            value: r.clone(),
                            datatype: Some("xsd:string".to_string()),
                            language: None,
                        }],
                        "ai",
                    )
                    .map_err(|e| format!("Failed to set toolCallReason: {}", e))?;
                }
            }

            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                duration_ms,
            } => {
                ind.add_property(
                    conn,
                    "anthropic:resultContent",
                    vec![Object::Literal {
                        value: content.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set resultContent: {}", e))?;

                let error_val = is_error.unwrap_or(false);
                ind.add_property(
                    conn,
                    "anthropic:isError",
                    vec![Object::Literal {
                        value: error_val.to_string(),
                        datatype: Some("xsd:boolean".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set isError: {}", e))?;

                if let Some(d) = duration_ms {
                    ind.add_property(
                        conn,
                        "foundation:durationMs",
                        vec![Object::Literal {
                            value: d.to_string(),
                            datatype: Some("xsd:integer".to_string()),
                            language: None,
                        }],
                        "ai",
                    )
                    .map_err(|e| format!("Failed to set durationMs: {}", e))?;
                }

                if !tool_use_id.is_empty() {
                    let found_iri = Individual::find_by_class_and_properties(
                        conn,
                        "anthropic:ToolUseBlock",
                        &[("anthropic:toolUseId", tool_use_id.as_str())],
                    )
                    .ok()
                    .and_then(|v| v.into_iter().next())
                    .or_else(|| {
                        Individual::find_by_class_and_properties(
                            conn,
                            "foundation:QuestionOutputBlock",
                            &[("foundation:questionToolUseId", tool_use_id.as_str())],
                        )
                        .ok()
                        .and_then(|v| v.into_iter().next())
                    });
                    if let Some(block_iri) = found_iri {
                        ind.add_property(
                            conn,
                            "anthropic:resultOf",
                            vec![Object::Iri(block_iri)],
                            "ai",
                        )
                        .map_err(|e| format!("Failed to set resultOf: {}", e))?;
                    }
                }
            }

            ContentBlock::Thinking {
                thinking,
                signature,
            } => {
                ind.add_property(
                    conn,
                    "anthropic:thinking",
                    vec![Object::Literal {
                        value: thinking.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set thinking: {}", e))?;
                ind.add_property(
                    conn,
                    "anthropic:signature",
                    vec![Object::Literal {
                        value: signature.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set signature: {}", e))?;
            }

            ContentBlock::RedactedThinking { data } => {
                ind.add_property(
                    conn,
                    "anthropic:redactedData",
                    vec![Object::Literal {
                        value: data.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set redactedData: {}", e))?;
            }

            ContentBlock::Image { source } => {
                ind.add_property(
                    conn,
                    "anthropic:mediaType",
                    vec![Object::Literal {
                        value: source.media_type.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set mediaType: {}", e))?;
                ind.add_property(
                    conn,
                    "anthropic:imageData",
                    vec![Object::Literal {
                        value: source.data.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set imageData: {}", e))?;
            }

            ContentBlock::Document { source } => {
                ind.add_property(
                    conn,
                    "anthropic:mediaType",
                    vec![Object::Literal {
                        value: source.media_type.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set mediaType: {}", e))?;
                ind.add_property(
                    conn,
                    "anthropic:documentData",
                    vec![Object::Literal {
                        value: source.data.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set documentData: {}", e))?;
            }

            ContentBlock::QuestionOutput {
                id,
                question,
                question_type,
                options,
            } => {
                let options_json =
                    serde_json::to_string(options).unwrap_or_else(|_| "[]".to_string());
                ind.add_property(
                    conn,
                    "foundation:questionToolUseId",
                    vec![Object::Literal {
                        value: id.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set questionToolUseId: {}", e))?;
                ind.add_property(
                    conn,
                    "foundation:questionText",
                    vec![Object::Literal {
                        value: question.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set questionText: {}", e))?;
                ind.add_property(
                    conn,
                    "foundation:questionType",
                    vec![Object::Literal {
                        value: question_type.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set questionType: {}", e))?;
                ind.add_property(
                    conn,
                    "foundation:questionOptions",
                    vec![Object::Literal {
                        value: options_json,
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set questionOptions: {}", e))?;
            }

            ContentBlock::CameraRef {
                file_path,
                token_estimate,
            } => {
                ind.add_property(
                    conn,
                    "foundation:cameraFilePath",
                    vec![Object::Literal {
                        value: file_path.clone(),
                        datatype: Some("xsd:anyURI".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set cameraFilePath: {}", e))?;
                ind.add_property(
                    conn,
                    "foundation:tokenEstimate",
                    vec![Object::Integer(*token_estimate as i64)],
                    "ai",
                )
                .map_err(|e| format!("Failed to set tokenEstimate: {}", e))?;
            }

            ContentBlock::FileRef {
                file_iri,
                file_name,
                token_estimate,
                ..
            } => {
                ind.add_property(
                    conn,
                    "foundation:fileRef",
                    vec![Object::Iri(file_iri.clone())],
                    "ai",
                )
                .map_err(|e| format!("Failed to set fileRef: {}", e))?;
                ind.add_property(
                    conn,
                    "foundation:attachedFileName",
                    vec![Object::Literal {
                        value: file_name.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set attachedFileName: {}", e))?;
                ind.add_property(
                    conn,
                    "foundation:tokenEstimate",
                    vec![Object::Integer(*token_estimate as i64)],
                    "ai",
                )
                .map_err(|e| format!("Failed to set tokenEstimate: {}", e))?;
            }
            ContentBlock::CompactionSummary { text } => {
                ind.add_property(
                    conn,
                    "foundation:summaryText",
                    vec![Object::Literal {
                        value: text.clone(),
                        datatype: Some("xsd:string".to_string()),
                        language: None,
                    }],
                    "ai",
                )
                .map_err(|e| format!("Failed to set summaryText: {}", e))?;
            }
        }

        block_iris.push(block_iri);
    }

    // Link all blocks in a single add_property call so every IRI gets the same
    // tx_id. triples_current uses MAX(tx) per (subject, predicate), so separate
    // calls would cause earlier blocks to be shadowed by the last one.
    if !block_iris.is_empty() {
        msg.add_property(
            conn,
            "foundation:hasContentBlock",
            block_iris
                .iter()
                .map(|iri| Object::Iri(iri.clone()))
                .collect(),
            "ai",
        )
        .map_err(|e| format!("Failed to link blocks to message: {}", e))?;
    }

    Ok(block_iris)
}

/// Load all content blocks for a message from OWL individuals.
pub fn load_content_blocks(
    conn: &Connection,
    message_iri: &str,
) -> Result<Vec<ContentBlock>, String> {
    let ind = Individual::get(conn, message_iri)
        .map_err(|e| format!("Failed to load message for blocks: {}", e))?
        .ok_or_else(|| format!("Message {} not found", message_iri))?;

    let block_iris: Vec<String> = ind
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

    if block_iris.is_empty() {
        return Ok(Vec::new());
    }

    let mut indexed_blocks: Vec<(i64, ContentBlock)> = Vec::new();

    for block_iri in &block_iris {
        let block_ind = match Individual::get(conn, block_iri) {
            Ok(Some(b)) => b,
            Ok(None) => continue,
            Err(_) => continue,
        };

        let block_index = block_ind
            .properties
            .iter()
            .find(|(k, _)| k == "foundation:blockIndex")
            .and_then(|(_, v)| {
                if let Object::Integer(n) = v {
                    Some(*n)
                } else {
                    None
                }
            })
            .unwrap_or(0);

        let class_iri = block_ind
            .types
            .first()
            .map(|t| t.iri.as_str())
            .unwrap_or("");

        let get_str = |prop: &str| -> Option<String> {
            block_ind
                .properties
                .iter()
                .find(|(k, _)| k == prop)
                .and_then(|(_, v)| v.as_literal())
        };

        let block = match class_iri {
            "anthropic:TextBlock" => {
                let text = get_str("anthropic:text").unwrap_or_default();
                ContentBlock::Text { text }
            }

            "anthropic:ToolUseBlock" => {
                let id = get_str("anthropic:toolUseId").unwrap_or_default();
                let name = get_str("anthropic:toolName").unwrap_or_default();
                let input_str = get_str("anthropic:toolInput").unwrap_or_else(|| "{}".to_string());
                let input = serde_json::from_str(&input_str)
                    .unwrap_or(serde_json::Value::Object(Default::default()));
                let reason = get_str("foundation:toolCallReason");
                ContentBlock::ToolUse {
                    id,
                    name,
                    input,
                    reason,
                }
            }

            "anthropic:ToolResultBlock" => {
                let tool_use_id = block_ind
                    .properties
                    .iter()
                    .find(|(k, _)| k == "anthropic:resultOf")
                    .and_then(|(_, v)| {
                        if let Object::Iri(iri) = v {
                            Some(iri.clone())
                        } else {
                            None
                        }
                    })
                    .and_then(|result_of_iri| Individual::get(conn, &result_of_iri).ok().flatten())
                    .and_then(|tu_ind| {
                        tu_ind
                            .properties
                            .iter()
                            .find(|(k, _)| {
                                k == "anthropic:toolUseId" || k == "foundation:questionToolUseId"
                            })
                            .and_then(|(_, v)| v.as_literal())
                    })
                    .unwrap_or_default();
                let content = get_str("anthropic:resultContent").unwrap_or_default();
                let is_error = get_str("anthropic:isError").map(|s| s == "true");
                let duration_ms =
                    get_str("foundation:durationMs").and_then(|s| s.parse::<u64>().ok());
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    duration_ms,
                }
            }

            "anthropic:ThinkingBlock" => {
                let thinking = get_str("anthropic:thinking").unwrap_or_default();
                let signature = get_str("anthropic:signature").unwrap_or_default();
                ContentBlock::Thinking {
                    thinking,
                    signature,
                }
            }

            "anthropic:RedactedThinkingBlock" => {
                let data = get_str("anthropic:redactedData").unwrap_or_default();
                ContentBlock::RedactedThinking { data }
            }

            "anthropic:ImageBlock" => {
                let media_type = get_str("anthropic:mediaType").unwrap_or_default();
                let data = get_str("anthropic:imageData").unwrap_or_default();
                ContentBlock::Image {
                    source: ImageSource {
                        source_type: "base64".to_string(),
                        media_type,
                        data,
                    },
                }
            }

            "anthropic:DocumentBlock" => {
                let media_type = get_str("anthropic:mediaType").unwrap_or_default();
                let data = get_str("anthropic:documentData").unwrap_or_default();
                ContentBlock::Document {
                    source: DocumentSource {
                        source_type: "base64".to_string(),
                        media_type,
                        data,
                    },
                }
            }

            "foundation:QuestionOutputBlock" => {
                let id = get_str("foundation:questionToolUseId").unwrap_or_default();
                let question = get_str("foundation:questionText").unwrap_or_default();
                let question_type = get_str("foundation:questionType").unwrap_or_default();
                let options: Vec<String> = get_str("foundation:questionOptions")
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();
                ContentBlock::QuestionOutput {
                    id,
                    question,
                    question_type,
                    options,
                }
            }

            "foundation:CameraRefBlock" => {
                let file_path = get_str("foundation:cameraFilePath").unwrap_or_default();
                let token_estimate = block_ind
                    .properties
                    .iter()
                    .find(|(k, _)| k == "foundation:tokenEstimate")
                    .and_then(|(_, v)| {
                        if let Object::Integer(n) = v {
                            Some(*n as usize)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                ContentBlock::CameraRef {
                    file_path,
                    token_estimate,
                }
            }

            "foundation:FileRefBlock" => {
                let file_iri = block_ind
                    .properties
                    .iter()
                    .find(|(k, _)| k == "foundation:fileRef")
                    .and_then(|(_, v)| {
                        if let Object::Iri(iri) = v {
                            Some(iri.clone())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();
                let file_name = get_str("foundation:attachedFileName").unwrap_or_default();
                let token_estimate = block_ind
                    .properties
                    .iter()
                    .find(|(k, _)| k == "foundation:tokenEstimate")
                    .and_then(|(_, v)| {
                        if let Object::Integer(n) = v {
                            Some(*n as usize)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                ContentBlock::FileRef {
                    file_iri,
                    file_name,
                    token_estimate,
                    ai_summary: None,
                }
            }

            "foundation:CompactionSummaryBlock" => {
                let text = get_str("foundation:summaryText").unwrap_or_default();
                ContentBlock::CompactionSummary { text }
            }

            _ => continue,
        };

        indexed_blocks.push((block_index, block));
    }

    indexed_blocks.sort_by_key(|(idx, _)| *idx);
    Ok(indexed_blocks.into_iter().map(|(_, b)| b).collect())
}

pub fn triple_str(triples: &[Triple], predicate: &str) -> Option<String> {
    triples
        .iter()
        .find(|t| t.predicate == predicate)
        .and_then(|t| t.object.as_literal())
}

pub fn triple_int(triples: &[Triple], predicate: &str) -> Option<i64> {
    triples
        .iter()
        .find(|t| t.predicate == predicate)
        .and_then(|t| {
            if let Object::Integer(n) = &t.object {
                Some(*n)
            } else {
                None
            }
        })
}

pub(crate) fn response_generation_duration_ms(triples: &[Triple]) -> Option<i64> {
    triple_int(triples, crate::core_ontology::chat::RESPONSE_GENERATION_DURATION_MS)
        .filter(|duration| *duration >= 0)
}

fn triple_iri<'a>(triples: &'a [Triple], predicate: &str) -> Option<&'a str> {
    triples
        .iter()
        .find(|t| t.predicate == predicate)
        .and_then(|t| t.object.as_iri())
}

pub fn triple_iris(triples: &[Triple], predicate: &str) -> Vec<String> {
    triples
        .iter()
        .filter(|t| t.predicate == predicate)
        .filter_map(|t| t.object.as_iri().map(|s| s.to_string()))
        .collect()
}

pub fn parse_content_block_from_batch(
    block_triples: &[Triple],
    tool_use_triples_map: &std::collections::HashMap<String, Vec<Triple>>,
) -> Option<(i64, ContentBlock)> {
    let class_iri = triple_iri(block_triples, "rdf:type").unwrap_or("");
    let block_index = triple_int(block_triples, "foundation:blockIndex").unwrap_or(0);

    let block = match class_iri {
        "anthropic:TextBlock" => ContentBlock::Text {
            text: triple_str(block_triples, "anthropic:text").unwrap_or_default(),
        },
        "anthropic:ToolUseBlock" => {
            let id = triple_str(block_triples, "anthropic:toolUseId").unwrap_or_default();
            let name = triple_str(block_triples, "anthropic:toolName").unwrap_or_default();
            let input_str = triple_str(block_triples, "anthropic:toolInput")
                .unwrap_or_else(|| "{}".to_string());
            let input = serde_json::from_str(&input_str)
                .unwrap_or(serde_json::Value::Object(Default::default()));
            let reason = triple_str(block_triples, "foundation:toolCallReason");
            ContentBlock::ToolUse {
                id,
                name,
                input,
                reason,
            }
        }
        "anthropic:ToolResultBlock" => {
            let tool_use_id = triple_iri(block_triples, "anthropic:resultOf")
                .and_then(|result_of_iri| tool_use_triples_map.get(result_of_iri))
                .and_then(|tu_triples| {
                    tu_triples
                        .iter()
                        .find(|t| {
                            t.predicate == "anthropic:toolUseId"
                                || t.predicate == "foundation:questionToolUseId"
                        })
                        .and_then(|t| t.object.as_literal())
                })
                .unwrap_or_default();
            let content = triple_str(block_triples, "anthropic:resultContent").unwrap_or_default();
            let is_error = triple_str(block_triples, "anthropic:isError").map(|s| s == "true");
            let duration_ms = triple_str(block_triples, "foundation:durationMs")
                .and_then(|s| s.parse::<u64>().ok());
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                duration_ms,
            }
        }
        "anthropic:ThinkingBlock" => ContentBlock::Thinking {
            thinking: triple_str(block_triples, "anthropic:thinking").unwrap_or_default(),
            signature: triple_str(block_triples, "anthropic:signature").unwrap_or_default(),
        },
        "anthropic:RedactedThinkingBlock" => ContentBlock::RedactedThinking {
            data: triple_str(block_triples, "anthropic:redactedData").unwrap_or_default(),
        },
        "anthropic:ImageBlock" => ContentBlock::Image {
            source: ImageSource {
                source_type: "base64".to_string(),
                media_type: triple_str(block_triples, "anthropic:mediaType").unwrap_or_default(),
                data: triple_str(block_triples, "anthropic:imageData").unwrap_or_default(),
            },
        },
        "anthropic:DocumentBlock" => ContentBlock::Document {
            source: DocumentSource {
                source_type: "base64".to_string(),
                media_type: triple_str(block_triples, "anthropic:mediaType").unwrap_or_default(),
                data: triple_str(block_triples, "anthropic:documentData").unwrap_or_default(),
            },
        },
        "foundation:QuestionOutputBlock" => ContentBlock::QuestionOutput {
            id: triple_str(block_triples, "foundation:questionToolUseId").unwrap_or_default(),
            question: triple_str(block_triples, "foundation:questionText").unwrap_or_default(),
            question_type: triple_str(block_triples, "foundation:questionType").unwrap_or_default(),
            options: triple_str(block_triples, "foundation:questionOptions")
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
        },
        "foundation:CameraRefBlock" => ContentBlock::CameraRef {
            file_path: triple_str(block_triples, "foundation:cameraFilePath").unwrap_or_default(),
            token_estimate: triple_int(block_triples, "foundation:tokenEstimate").unwrap_or(0)
                as usize,
        },
        "foundation:FileRefBlock" => ContentBlock::FileRef {
            file_iri: triple_iri(block_triples, "foundation:fileRef")
                .unwrap_or("")
                .to_string(),
            file_name: triple_str(block_triples, "foundation:attachedFileName").unwrap_or_default(),
            token_estimate: triple_int(block_triples, "foundation:tokenEstimate").unwrap_or(0)
                as usize,
            ai_summary: None,
        },
        "foundation:CompactionSummaryBlock" => ContentBlock::CompactionSummary {
            text: triple_str(block_triples, "foundation:summaryText").unwrap_or_default(),
        },
        _ => return None,
    };

    Some((block_index, block))
}

fn load_message_from_batch(
    iri: &str,
    msg_triples: &[Triple],
    block_triples_map: &std::collections::HashMap<String, Vec<Triple>>,
    tool_use_triples_map: &std::collections::HashMap<String, Vec<Triple>>,
    allow_result_refs: bool,
) -> Result<AIConversationMessage, String> {
    let role = triple_str(msg_triples, "foundation:role").ok_or("Missing role")?;

    let timestamp = msg_triples
        .iter()
        .find(|t| t.predicate == "foundation:sentAt")
        .and_then(|t| {
            if let Object::DateTime(rfc3339) = &t.object {
                chrono::DateTime::parse_from_rfc3339(rfc3339)
                    .ok()
                    .map(|dt| dt.timestamp_millis())
            } else {
                None
            }
        })
        .ok_or("Missing timestamp")?;

    let token_count = triple_int(msg_triples, "foundation:tokenCount").map(|n| n as usize);
    let model = triple_str(msg_triples, "foundation:model");
    let stop_reason = triple_str(msg_triples, "foundation:stopReason");
    let input_tokens = triple_int(msg_triples, "foundation:inputTokens").map(|n| n as usize);
    let output_tokens = triple_int(msg_triples, "foundation:outputTokens").map(|n| n as usize);

    let block_iris = triple_iris(msg_triples, "foundation:hasContentBlock");
    let mut indexed_blocks: Vec<(i64, ContentBlock, String)> = block_iris
        .iter()
        .filter_map(|block_iri| {
            block_triples_map.get(block_iri)
                .and_then(|bt| parse_content_block_from_batch(bt, tool_use_triples_map))
                .map(|(index, block)| (index, block, block_iri.clone()))
        })
        .collect();
    indexed_blocks.sort_by_key(|(idx, _, _)| *idx);
    let tool_result_refs = if allow_result_refs {
        indexed_blocks.iter().filter_map(|(_, block, block_iri)| match block {
            ContentBlock::ToolResult { tool_use_id, .. } if !tool_use_id.is_empty()
                && block_triples_map.get(block_iri).is_some_and(|triples|
                    triples.iter().any(|triple| triple.predicate == "anthropic:resultContent"
                        && matches!(&triple.object, Object::Literal { .. }))
                ) =>
                Some((tool_use_id.clone(), block_iri.clone())),
            _ => None,
        }).collect()
    } else {
        Vec::new()
    };
    let content = indexed_blocks.into_iter().map(|(_, b, _)| b).collect();

    Ok(AIConversationMessage {
        tool_result_refs,
        iri: iri.to_string(),
        role,
        content,
        timestamp,
        token_count,
        model,
        stop_reason,
        input_tokens,
        output_tokens,
    })
}

/// Load conversation history with token budget
// @story foundation:UserStory_1780000673591
// @ac foundation:AcceptanceCriterion_1780782290269
// @ac foundation:AcceptanceCriterion_1780782290327
// @ac foundation:AcceptanceCriterion_1780782290390
// @ac foundation:AcceptanceCriterion_1780782290476
// @ac foundation:AcceptanceCriterion_1780782290568
pub async fn load_conversation_history(
    executor: &DbExecutor,
    conversation_id: &str,
    max_tokens: usize,
) -> Result<(Vec<AIConversationMessage>, usize), String> {
    load_conversation_history_impl(executor, conversation_id, max_tokens, false).await
}

fn summary_cutoff(
    conn: &Connection,
    conversation: &str,
    window: &super::chat::history_reset::Window,
) -> Result<Option<(String, String)>, String> {
    let Some(id) = crate::owl::get_iri_property(conn, conversation, "foundation:summaryUpToMessage")
        .map_err(|e| e.to_string())? else { return Ok(None) };
    if !window.visible(&id) || crate::owl::get_iri_property(conn, &id, "foundation:partOfConversation")
        .map_err(|e| e.to_string())?.as_deref() != Some(conversation)
        || !crate::owl::is_instance_of(conn, &id, "foundation:AIConversationMessage")
    {
        return Ok(None);
    }
    Ok(crate::owl::get_literal_property(conn, &id, "foundation:sentAt")
        .map_err(|e| e.to_string())?
        .filter(|s| chrono::DateTime::parse_from_rfc3339(s).is_ok())
        .map(|sent| (id, sent)))
}

// Read a narrow projection. In particular, never load document bytes, tool
// results or reasoning to recover the text and file identities.
fn summary_fields(
    conn: &Connection, subjects: &[String], predicates: &[&str],
) -> Result<std::collections::HashMap<String, Vec<Triple>>, String> {
    let mut fields = std::collections::HashMap::<String, Vec<Triple>>::new();
    for chunk in subjects.chunks(128) {
        for (id, predicate, object) in crate::owl::get_predicates_for_subjects(conn, chunk, predicates)
            .map_err(|e| e.to_string())?
        {
            fields.entry(id.clone()).or_default().push(Triple::new(&id, &predicate, object));
        }
    }
    Ok(fields)
}

// A persisted summary has no per-message provenance. Reconstruct only from
// visible originals. File references have a separate budget so a long recent
// exchange cannot displace an older attachment. Never truncate an IRI.
// @ac foundation:AcceptanceCriterion_1798639932216
// @ac foundation:AcceptanceCriterion_1798639932232
fn verified_compacted_history(
    conn: &Connection,
    conversation: &str,
    cutoff: &str,
    window: &super::chat::history_reset::Window,
    safety: &super::chat::focus::FocusState,
) -> Result<AIConversationMessage, String> {
    let mut ids = crate::core_ontology::chat::find_compaction_messages(conn, conversation, None)
        .map_err(|e| e.to_string())?;
    let start = ids.iter().position(|id| id == cutoff)
        .ok_or("The summary cutoff is outside the current conversation window")?;
    ids.drain(..start);
    ids.retain(|id| window.visible(id) && !safety.is_quarantined(id));
    let mut lines = Vec::new();
    let mut files = Vec::new();
    let mut seen_files = std::collections::HashSet::new();
    // Keep the previous summary below the 4096 byte input budget at 8k.
    let (mut text_left, mut file_left) = (1500usize, 1500usize);
    for batch in ids.chunks(64) {
        if text_left < 16 && (files.len() == 16 || file_left < 16) { break; }
        let messages = summary_fields(conn, batch, &["foundation:role", "foundation:hasContentBlock"])?;
        let blocks: Vec<_> = messages.values()
            .flat_map(|t| triple_iris(t, "foundation:hasContentBlock")).collect();
        let predicates = if text_left >= 16 {
            &["rdf:type", "foundation:blockIndex", "anthropic:text", "foundation:fileRef", "foundation:attachedFileName"][..]
        } else {
            &["rdf:type", "foundation:blockIndex", "foundation:fileRef", "foundation:attachedFileName"][..]
        };
        let fields = summary_fields(conn, &blocks, predicates)?;
        for id in batch {
            let Some(t) = messages.get(id) else { continue };
            let Some(role) = triple_str(t, "foundation:role") else { continue };
            if role != "user" && role != "assistant" { continue; }
            let mut parts = triple_iris(t, "foundation:hasContentBlock");
            parts.sort_by_key(|b| fields.get(b).and_then(|f| triple_int(f, "foundation:blockIndex")).unwrap_or(0));
            for block in parts.into_iter().rev() {
                let Some(f) = fields.get(&block) else { continue };
                match triple_iri(f, "rdf:type") {
                    Some("anthropic:TextBlock") if text_left >= 16 => {
                        if let Some(mut value) = triple_str(f, "anthropic:text") {
                            let prefix = format!("[{role}] ");
                            let bytes = (text_left - prefix.len() - 1).min(750);
                            value.truncate(value.floor_char_boundary(bytes));
                            if !value.is_empty() {
                                text_left -= prefix.len() + value.len() + 1;
                                lines.push(format!("{prefix}{value}"));
                            }
                        }
                    }
                    Some("foundation:FileRefBlock") if files.len() < 16 => {
                        let Some(iri) = triple_iri(f, "foundation:fileRef") else { continue };
                        if iri.is_empty() || iri.len() + 16 > file_left || !seen_files.insert(iri.to_owned()) {
                            continue;
                        }
                        let mut name = triple_str(f, "foundation:attachedFileName").unwrap_or_default();
                        name.truncate(name.floor_char_boundary(96.min(file_left - iri.len() - 16)));
                        file_left -= iri.len() + name.len() + 16;
                        files.push(ContentBlock::FileRef {
                            file_iri: iri.to_owned(), file_name: name, token_estimate: 0, ai_summary: None,
                        });
                    }
                    _ => {}
                }
            }
        }
    }
    lines.reverse();
    let mut content = vec![ContentBlock::Text {
        text: format!("[Resumo do contexto anterior]\n{}", lines.join("\n")),
    }];
    content.extend(files.into_iter().rev());
    let mut message = AIConversationMessage {
        iri: safety.verified_summary_id(), role: "user".into(), content,
        timestamp: 0, token_count: None, model: None, stop_reason: None,
        input_tokens: None, output_tokens: None, tool_result_refs: Vec::new(),
    };
    let api = super::chat::message_to_api_format(&message);
    if let crate::ai::providers::MessageContent::ContentBlocks(parts) = api.content {
        if let Ok(bpe) = get_tokenizer() {
            message.token_count = Some(parts.iter().map(|b| match b {
                crate::ai::providers::ContentBlock::Text { text } => bpe.encode_with_special_tokens(text).len(),
                _ => 0,
            }).sum());
        }
    }
    Ok(message)
}

/// Load the oldest unsummarized messages in a bounded block. Keep the latest
/// messages live. Only identifiers and message metadata are scanned outside
/// the block, and the persisted originals are never changed.
pub async fn load_compaction_block(
    executor: &DbExecutor,
    conversation_id: &str,
) -> Result<(Option<String>, Vec<AIConversationMessage>), String> {
    const BLOCK: usize = 32;
    const LIVE_TAIL: usize = 10;
    let conversation_id = conversation_id.to_owned();
    executor.read(move |conn| {
        let snapshot = conn.unchecked_transaction().map_err(|error| error.to_string())?;
        let conn = &*snapshot;
        let window = super::chat::history_reset::load_window(conn, &conversation_id)?;
        let boundary = summary_cutoff(conn, &conversation_id, &window)?;
        let cutoff = boundary.as_ref().map(|(_, sent)| sent.as_str());
        let has_cutoff = boundary.is_some();
        // @ac foundation:AcceptanceCriterion_1798406795248
        let mut ids = crate::core_ontology::chat::find_compaction_messages(conn, &conversation_id, cutoff)
            .map_err(|e| e.to_string())?;
        window.retain(&mut ids);
        let safety = super::chat::focus::load_history_safety(conn, &conversation_id)?;
        // Do not let quarantined rows consume the next compaction block.
        ids.retain(|id| !safety.is_quarantined(id));
        let (summary, selected) = select_compaction_ids(&ids, |chunk| {
            let triples = crate::eavto::query::batch_load_triples_for_subjects(conn, chunk)
                .map_err(|e| e.to_string())?;
            Ok(chunk.iter().map(|id| {
                triples.get(id).and_then(|t| triple_str(t, "foundation:role"))
            }).collect())
        }, BLOCK, LIVE_TAIL, has_cutoff && !safety.has_quarantine())?;
        let mut selected_with_summary = selected.clone();
        if let Some(ref id) = summary { selected_with_summary.push(id.clone()); }
        let messages = crate::eavto::query::batch_load_triples_for_subjects(conn, &selected_with_summary)
            .map_err(|e| e.to_string())?;
        let blocks: Vec<String> = messages.values()
            .flat_map(|t| triple_iris(t, "foundation:hasContentBlock")).collect();
        let block_map = crate::eavto::query::batch_load_triples_for_subjects(conn, &blocks)
            .map_err(|e| e.to_string())?;
        let tool_uses: Vec<String> = block_map.values().flat_map(|t| t.iter()
            .filter(|tr| tr.predicate == "anthropic:resultOf")
            .filter_map(|tr| tr.object.as_iri().map(str::to_owned))).collect();
        let tool_map = crate::eavto::query::batch_load_triples_for_subjects(conn, &tool_uses)
            .map_err(|e| e.to_string())?;
        let previous = if let Some((id, _)) = boundary.as_ref().filter(|_| safety.has_quarantine()) {
            let verified = verified_compacted_history(conn, &conversation_id, id, &window, &safety)?;
            Some(verified.content.iter().filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                ContentBlock::FileRef { file_iri, .. } => Some(format!("File: {file_iri}")),
                _ => None,
            }).collect::<Vec<_>>().join("\n"))
        } else {
            summary.and_then(|id| messages.get(&id).and_then(|t|
                triple_iris(t, "foundation:hasContentBlock").iter()
                    .find_map(|b| block_map.get(b).and_then(|t| triple_str(t, "foundation:summaryText")))))
        };
        let mut result = Vec::new();
        for id in selected {
            let triples = messages.get(&id).ok_or_else(|| "Missing compaction message".to_string())?;
            result.push(load_message_from_batch(&id, triples, &block_map, &tool_map, false)?);
        }
        Ok((previous, result))
    }).await
}

// IDs are newest first. Select the oldest complete prefix and leave a live tail.
fn select_compaction_ids(
    ids: &[String],
    mut roles: impl FnMut(&[String]) -> Result<Vec<Option<String>>, String>,
    block: usize,
    tail: usize,
    has_cutoff: bool,
) -> Result<(Option<String>, Vec<String>), String> {
    let mut summary = None;
    let mut protected = std::collections::HashSet::new();
    for chunk in ids.chunks(128) {
        let chunk_roles = roles(chunk)?;
        if chunk_roles.len() != chunk.len() { return Err("Invalid compaction metadata".into()); }
        for (id, role) in chunk.iter().zip(chunk_roles) {
            match role.as_deref() {
                Some("compaction") => if has_cutoff && summary.is_none() { summary = Some(id.clone()); },
                Some(_) => if protected.len() < tail { protected.insert(id.clone()); },
                None => return Err("Missing compaction message role".into()),
            }
        }
        if protected.len() >= tail && (!has_cutoff || summary.is_some()) { break; }
    }
    if has_cutoff && summary.is_none() {
        return Err("Missing previous compaction summary".into());
    }
    let mut oldest = Vec::new();
    let reverse: Vec<_> = ids.iter().rev().cloned().collect();
    for chunk in reverse.chunks(128) {
        let chunk_roles = roles(chunk)?;
        if chunk_roles.len() != chunk.len() { return Err("Invalid compaction metadata".into()); }
        for (id, role) in chunk.iter().zip(chunk_roles) {
            match role.as_deref() {
                Some("compaction") => {}
                Some(_) if !protected.contains(id) => {
                    oldest.push(id.clone());
                    if oldest.len() == block { return Ok((summary, oldest)); }
                }
                Some(_) => {}
                None => return Err("Missing compaction message role".into()),
            }
        }
    }
    Ok((summary, oldest))
}

#[cfg(test)]
mod compaction_selection_tests {
    use super::{load_compaction_block, select_compaction_ids};

    #[tokio::test]
    async fn compaction_selects_only_chat_messages_linked_to_the_conversation() {
        use crate::eavto::{Object, Triple, store};
        use crate::owl::DbExecutor;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("compaction-roles.sqlite");
        let mut conn = crate::eavto::initialize_db(&path).unwrap();
        let conversation = "test:CompactionChat";
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let at = |subject: &str, sec: usize| Triple::new(
            subject, "foundation:sentAt", Object::DateTime(format!("2026-01-01T00:00:{sec:02}Z")),
        );
        let literal = |s: &str, p: &str, text: &str| Triple::new(s, p, Object::Literal {
            value: text.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let mut facts = Vec::new();
        for n in 0..14 {
            let subject = format!("test:Message{n:02}");
            facts.extend([
                iri(&subject, "rdf:type", "foundation:AIConversationMessage"),
                iri(&subject, "foundation:partOfConversation", conversation),
                at(&subject, n + 1),
                literal(&subject, "foundation:role", if n % 2 == 0 { "user" } else { "assistant" }),
            ]);
        }
        for (subject, kind, sec) in [
            ("test:AgentTrace", "foundation:AgentTrace", 20),
            ("test:AttachedWidget", "foundation:Widget", 4),
        ] {
            facts.extend([
                iri(subject, "rdf:type", kind),
                iri(subject, "foundation:partOfConversation", conversation),
                at(subject, sec),
            ]);
        }
        store::assert_triples(&mut conn, &facts, "test").unwrap();
        let executor = DbExecutor::new(conn, path);
        let (summary, messages) = load_compaction_block(&executor, conversation).await.unwrap();
        assert!(summary.is_none());
        assert_eq!(
            messages.iter().map(|msg| msg.iri.as_str()).collect::<Vec<_>>(),
            ["test:Message00", "test:Message01", "test:Message02", "test:Message03"],
        );
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[1].role, "assistant");

        executor.write(move |conn| {
            let summary = "test:Summary";
            let block = "test:SummaryBlock";
            store::assert_triples(conn, &[
                iri(conversation, "foundation:summaryUpToMessage", "test:Message02"),
                iri(summary, "rdf:type", "foundation:AIConversationMessage"),
                iri(summary, "foundation:partOfConversation", conversation),
                literal(summary, "foundation:role", "compaction"),
                iri(summary, "foundation:hasContentBlock", block),
                literal(block, "foundation:summaryText", "previous synthetic summary"),
                at(summary, 21),
            ], "test").map_err(|err| err.to_string())?;
            Ok(String::new())
        }).await.unwrap();
        let (previous, messages) = load_compaction_block(&executor, conversation).await.unwrap();
        assert_eq!(previous.as_deref(), Some("previous synthetic summary"));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].iri, "test:Message03");

        executor.write(move |conn| {
            let malformed = "test:MalformedMessage";
            store::assert_triples(conn, &[
                iri(malformed, "rdf:type", "foundation:AIConversationMessage"),
                iri(malformed, "foundation:partOfConversation", conversation),
                at(malformed, 22),
            ], "test").map_err(|err| err.to_string())?;
            Ok(String::new())
        }).await.unwrap();
        let err = load_compaction_block(&executor, conversation).await.unwrap_err();
        assert_eq!(err, "Missing compaction message role");
    }

    #[test]
    fn selects_oldest_unsummarized_and_keeps_live_tail() {
        let ids: Vec<_> = (0..8).rev().map(|i| i.to_string()).collect();
        let (_, selected) = select_compaction_ids(&ids, |chunk| {
            Ok(chunk.iter().map(|_| Some("user".into())).collect())
        }, 3, 2, false).unwrap();
        assert_eq!(selected, ["0", "1", "2"]);
    }

    #[test]
    fn previous_summary_is_required_after_cutoff() {
        let ids = vec!["a".into(), "b".into()];
        assert!(select_compaction_ids(&ids, |chunk| {
            Ok(chunk.iter().map(|_| Some("user".into())).collect())
        }, 3, 1, true).is_err());
    }
}

/// Keep user message boundaries for the local model's turn budget.
#[cfg(test)]
mod focused_history_tests {
    #[test]
    fn focused_history_includes_bounding_user() {
        // Each entry is (starts a user turn, tokens), in chronological order.
        let cases = [(true, 4), (false, 4), (true, 4), (false, 4), (false, 4)];
        let start = super::focused_history_start(&cases, 6);
        assert_eq!(start, 2);
    }
}

fn focused_history_start(metadata: &[(bool, usize)], max_tokens: usize) -> usize {
    let mut start = metadata.len();
    let mut tokens = 0usize;
    for (i, (is_user_turn, count)) in metadata.iter().enumerate().rev() {
        tokens = tokens.saturating_add(*count);
        start = i;
        if *is_user_turn && tokens >= max_tokens { break; }
    }
    start
}

// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798410424410
/// Load linked messages even when a global compaction moved its cutoff past them.
/// Only IDs owned by the requested conversation are accepted.
pub async fn load_focused_messages(
    executor: &DbExecutor, conversation: &str, ids: Vec<String>, max_tokens: usize,
) -> Result<Vec<AIConversationMessage>, String> {
    let conversation = conversation.to_owned();
    executor.read(move |conn| {
        let mut ids = ids;
        super::chat::history_reset::load_window(conn, &conversation)?.retain(&mut ids);
        let messages = crate::eavto::query::batch_load_triples_for_subjects(conn, &ids)
            .map_err(|e| e.to_string())?;
        let mut ids: Vec<_> = ids.into_iter().filter(|id| messages.get(id).is_some_and(|triples|
            triple_iris(triples, "foundation:partOfConversation").iter().any(|c| c == &conversation)
        )).collect();
        ids.sort_by_key(|id| {
            let time = messages.get(id).and_then(|triples| triples.iter().find_map(|t| {
                if t.predicate == "foundation:sentAt" {
                    if let Object::DateTime(value) = &t.object { return Some(value.clone()); }
                }
                None
            })).unwrap_or_default();
            (time, id.clone())
        });
        // Keep complete user turns, even when the most recent turn exceeds the budget.
        let metadata: Vec<_> = ids.iter().map(|id| {
            let triples = &messages[id];
            let user = triple_str(triples, "foundation:role").as_deref() == Some("user")
                && crate::core_ontology::chat::message_has_non_tool_result_block(conn, id);
            let tokens = triple_int(triples, "foundation:tokenCount").unwrap_or(1).max(1) as usize;
            (user, tokens)
        }).collect();
        let start = focused_history_start(&metadata, max_tokens);
        let ids = &ids[start..];
        let blocks: Vec<_> = ids.iter().filter_map(|id| messages.get(id))
            .flat_map(|t| triple_iris(t, "foundation:hasContentBlock")).collect();
        let block_map = crate::eavto::query::batch_load_triples_for_subjects(conn, &blocks)
            .map_err(|e| e.to_string())?;
        let uses: Vec<_> = block_map.values().flat_map(|t| t.iter()
            .filter(|tr| tr.predicate == "anthropic:resultOf")
            .filter_map(|tr| tr.object.as_iri().map(str::to_owned))).collect();
        let use_map = crate::eavto::query::batch_load_triples_for_subjects(conn, &uses)
            .map_err(|e| e.to_string())?;
        let mut result = Vec::new();
        for id in ids {
            if let Some(triples) = messages.get(id) {
                result.push(load_message_from_batch(id, triples, &block_map, &use_map, false)?);
            }
        }
        result.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then(a.iri.cmp(&b.iri)));
        Ok(result)
    }).await
}

pub async fn load_conversation_history_preserving_turns(
    executor: &DbExecutor,
    conversation_id: &str,
    max_tokens: usize,
) -> Result<(Vec<AIConversationMessage>, usize), String> {
    load_conversation_history_impl(executor, conversation_id, max_tokens, true).await
}

async fn load_conversation_history_impl(
    executor: &DbExecutor,
    conversation_id: &str,
    max_tokens: usize,
    preserve_turns: bool,
) -> Result<(Vec<AIConversationMessage>, usize), String> {
    super::log_backend(
        "info",
        &format!(
            "[CHAT] Loading conversation history for: {}",
            conversation_id
        ),
    );

    let conversation_id = conversation_id.to_string();
    let t_read_start = std::time::Instant::now();
    let selected = executor.read(move |conn| crate::owl::with_read_snapshot(conn, |conn, _| {
        let t0 = std::time::Instant::now();
        let allow_result_refs = preserve_turns && result_refs_allowed(conn);

        // If a compaction exists, only load messages after the last summarized message.
        // The compaction message itself is included because its sentAt > summaryUpToMessage.sentAt.
        // This avoids batch-loading thousands of already-summarized messages.
        let window = super::chat::history_reset::load_window(conn, &conversation_id)?;
        let safety = super::chat::focus::load_history_safety(conn, &conversation_id)?;
        let boundary = summary_cutoff(conn, &conversation_id, &window)?;
        let since_rfc = boundary.as_ref().map(|(_, sent)| sent.as_str());

        let mut iris_desc = match since_rfc {
            Some(since) => crate::core_ontology::chat::find_messages_by_conversation_since(conn, &conversation_id, since)
                .map_err(|e| format!("Failed to query messages since cutoff: {}", e))?,
            None => crate::core_ontology::chat::find_messages_by_conversation(conn, &conversation_id, usize::MAX, 0)
                .map_err(|e| format!("Failed to query messages: {}", e))?,
        };
        window.retain(&mut iris_desc);
        if safety.has_quarantine() {
            iris_desc.retain(|id| !safety.is_quarantined(id));
        }
        let t1 = std::time::Instant::now();

        if iris_desc.is_empty() && !(boundary.is_some() && safety.has_quarantine()) {
            return Ok::<(Vec<AIConversationMessage>, usize), String>((Vec::new(), 0));
        }

        // Batch 1: load all message-level triples in a single query instead of N individual gets.
        let msg_triples_map = crate::eavto::query::batch_load_triples_for_subjects(conn, &iris_desc)
            .map_err(|e| format!("Failed to batch-load message triples: {}", e))?;
        let t2 = std::time::Instant::now();

        // Batch 2: collect all block IRIs from message triples, then load them all at once.
        let all_block_iris: Vec<String> = iris_desc.iter()
            .filter_map(|iri| msg_triples_map.get(iri))
            .flat_map(|triples| triple_iris(triples, "foundation:hasContentBlock"))
            .collect();

        let block_triples_map = crate::eavto::query::batch_load_triples_for_subjects(conn, &all_block_iris)
            .map_err(|e| format!("Failed to batch-load block triples: {}", e))?;
        let t3 = std::time::Instant::now();

        // Batch 3: collect all ToolUseBlock IRIs referenced by ToolResultBlocks, then load them.
        let tool_use_iris: Vec<String> = block_triples_map.values()
            .flat_map(|triples| {
                triples.iter()
                    .filter(|t| t.predicate == "anthropic:resultOf")
                    .filter_map(|t| t.object.as_iri().map(|s| s.to_string()))
            })
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let tool_use_triples_map = crate::eavto::query::batch_load_triples_for_subjects(conn, &tool_use_iris)
            .map_err(|e| format!("Failed to batch-load tool-use block triples: {}", e))?;
        let t4 = std::time::Instant::now();

        super::log_backend("debug", &format!(
            "[HISTORY] msgs={} blocks={} tool_use_blocks={} | find={}ms batch1={}ms batch2={}ms batch3={}ms",
            iris_desc.len(), all_block_iris.len(), tool_use_iris.len(),
            t1.duration_since(t0).as_millis(),
            t2.duration_since(t1).as_millis(),
            t3.duration_since(t2).as_millis(),
            t4.duration_since(t3).as_millis(),
        ));

        // Compacted path: if a compaction message exists, use summary + recent messages instead
        // of the full rolling window. iris_desc is newest-first, so the first compaction IRI
        // found is the most recent compaction.
        let last_compaction_iri = iris_desc.iter().find(|iri| {
            msg_triples_map.get(*iri)
                .and_then(|t| triple_str(t, "foundation:role"))
                .as_deref() == Some("compaction")
        });

        // A verified boundary is sufficient even when the summary row itself
        // was quarantined. Never use that row to reconstruct previous text.
        if let Some((cutoff, since)) = boundary.as_ref().filter(|_| safety.has_quarantine() || last_compaction_iri.is_some()) {
            let compaction_iri = last_compaction_iri.map(String::as_str).unwrap_or_default();
            // The query above excludes the cutoff itself. Read its verified
            // timestamp from since_rfc, not from the result batch. A user
            // message can arrive before the asynchronous summary is saved.
            let cutoff_ts = chrono::DateTime::parse_from_rfc3339(since)
                .map_err(|e| e.to_string())?.timestamp_millis();
            let summary_msg = if safety.has_quarantine() {
                verified_compacted_history(conn, &conversation_id, cutoff, &window, &safety)?
            } else {
                let summary_text = triple_iris(
                    msg_triples_map.get(compaction_iri).map(|v| v.as_slice()).unwrap_or_default(),
                    "foundation:hasContentBlock",
                ).iter().find_map(|block_iri| {
                    block_triples_map.get(block_iri)
                        .and_then(|bt| triple_str(bt, "foundation:summaryText"))
                }).unwrap_or_default();

                let compaction_ts = msg_triples_map.get(compaction_iri)
                    .and_then(|t| t.iter().find(|tr| tr.predicate == "foundation:sentAt"))
                    .and_then(|tr| if let Object::DateTime(rfc) = &tr.object {
                        chrono::DateTime::parse_from_rfc3339(rfc).ok().map(|dt| dt.timestamp_millis())
                    } else { None }).unwrap_or(cutoff_ts);
                let summary_ts = compaction_ts.saturating_sub(1);
                AIConversationMessage {
                    tool_result_refs: Vec::new(),
                    iri: format!("synthetic:summary_{}", compaction_ts),
                    role: "user".to_string(),
                    content: vec![ContentBlock::Text {
                        text: format!("[Resumo do contexto anterior]\n{}", summary_text),
                    }],
                    timestamp: summary_ts,
                    token_count: None,
                    model: None,
                    stop_reason: None,
                    input_tokens: None,
                    output_tokens: None,
                }
            };

            // Collect messages after the verified cutoff, including messages
            // sent while the compaction was running.
            let recent_iris: Vec<&String> = iris_desc.iter()
                .filter(|iri| {
                    let role = msg_triples_map.get(*iri)
                        .and_then(|t| triple_str(t, "foundation:role"))
                        .unwrap_or_default();
                    if role == "compaction" { return false; }
                    let ts = msg_triples_map.get(*iri)
                        .and_then(|t| t.iter()
                            .find(|tr| tr.predicate == "foundation:sentAt")
                            .and_then(|tr| if let Object::DateTime(rfc) = &tr.object {
                                chrono::DateTime::parse_from_rfc3339(rfc).ok().map(|dt| dt.timestamp_millis())
                            } else { None }))
                        .unwrap_or(0);
                    ts > cutoff_ts
                })
                .collect();

            let mut recent_msgs: Vec<AIConversationMessage> = recent_iris.iter()
                .filter_map(|iri| {
                    msg_triples_map.get(iri.as_str()).and_then(|msg_triples| {
                        load_message_from_batch(iri, msg_triples, &block_triples_map, &tool_use_triples_map, allow_result_refs).ok()
                    })
                })
                .collect();
            recent_msgs.sort_by_key(|m| m.timestamp);

            let total_tokens = recent_msgs.iter().map(|m| m.token_count.unwrap_or(0)).sum::<usize>()
                .saturating_add(summary_msg.token_count.unwrap_or(0));
            let mut result = vec![summary_msg];
            result.extend(recent_msgs);

            super::log_backend("info", &format!(
                "[CHAT] Loaded compacted history: summary + {} recent messages ({} tokens)",
                result.len() - 1, total_tokens
            ));

            return Ok::<(Vec<AIConversationMessage>, usize), String>((result, total_tokens));
        }

        // Determine whether a message has tool_results without loading it fully.
        let msg_has_tool_results = |iri: &str| -> bool {
            msg_triples_map.get(iri)
                .map(|triples| triple_iris(triples, "foundation:hasContentBlock").iter().any(|block_iri| {
                    block_triples_map.get(block_iri)
                        .map(|bt| bt.iter().any(|t| t.predicate == "rdf:type"
                            && t.object.as_iri() == Some("anthropic:ToolResultBlock")))
                        .unwrap_or(false)
                }))
                .unwrap_or(false)
        };

        let msg_token_count = |iri: &str| -> usize {
            msg_triples_map.get(iri)
                .and_then(|triples| triple_int(triples, "foundation:tokenCount"))
                .unwrap_or(0) as usize
        };

        let mut selected_iris: Vec<String> = Vec::new();
        let mut total_tokens = 0usize;
        let mut failed_count = 0usize;
        let mut i = 0;

        while i < iris_desc.len() {
            let iri = &iris_desc[i];
            if msg_triples_map.get(iri).map(|t| t.is_empty()).unwrap_or(true) {
                failed_count += 1;
                i += 1;
                continue;
            }
            if msg_triples_map.get(iri)
                .and_then(|t| triple_str(t, "foundation:role")).as_deref() == Some("compaction") {
                i += 1;
                continue;
            }
            let msg_tokens = msg_token_count(iri);
            let has_tool_results = msg_has_tool_results(iri);
            if preserve_turns {
                let fields = &msg_triples_map[iri];
                let human = !has_tool_results
                    && triple_str(fields, "foundation:role").as_deref() == Some("user")
                    && triple_str(fields, "foundation:stopReason").as_deref() != Some(TASK_RECEIPT_STOP_REASON);
                selected_iris.push(iri.clone());
                total_tokens = total_tokens.saturating_add(msg_tokens);
                i += 1;
                if human && total_tokens >= max_tokens { break; }
                continue;
            }

            if has_tool_results && i + 1 < iris_desc.len() {
                let prev_iri = &iris_desc[i + 1];
                if msg_triples_map.get(prev_iri).map(|t| t.is_empty()).unwrap_or(true) {
                    failed_count += 1;
                    if !selected_iris.is_empty() && total_tokens + msg_tokens > max_tokens { break; }
                    selected_iris.push(iri.clone());
                    total_tokens += msg_tokens;
                    i += 1;
                    continue;
                }
                let pair_tokens = msg_tokens + msg_token_count(prev_iri);
                if !selected_iris.is_empty() && total_tokens + pair_tokens > max_tokens { break; }
                selected_iris.push(iri.clone());
                selected_iris.push(prev_iri.clone());
                total_tokens += pair_tokens;
                i += 2;
            } else {
                if !selected_iris.is_empty() && total_tokens + msg_tokens > max_tokens { break; }
                selected_iris.push(iri.clone());
                total_tokens += msg_tokens;
                i += 1;
            }
        }

        super::log_backend("info", &format!(
            "[CHAT] Loaded {} messages ({} skipped, {} failed)",
            selected_iris.len(), iris_desc.len().saturating_sub(i), failed_count,
        ));

        let mut selected: Vec<AIConversationMessage> = selected_iris.iter()
            .filter_map(|iri| {
                msg_triples_map.get(iri.as_str()).and_then(|msg_triples| {
                    load_message_from_batch(iri, msg_triples, &block_triples_map, &tool_use_triples_map, allow_result_refs).ok()
                })
            })
            .collect();

        // Enrich FileRef blocks with AI summaries so the API receives text descriptions
        // instead of binary blobs for files that have already been summarised.
        for msg in &mut selected {
            for block in &mut msg.content {
                if let ContentBlock::FileRef { ref file_iri, ref mut ai_summary, .. } = block {
                    *ai_summary = crate::owl::get_literal_property(conn, file_iri, "foundation:aiSummary")
                        .ok()
                        .flatten();
                }
            }
        }

        selected.reverse();
        Ok::<(Vec<AIConversationMessage>, usize), String>((selected, total_tokens))
    })).await?;

    let t_read_ms = t_read_start.elapsed().as_millis();
    let (mut selected, total_tokens) = selected;
    let t_sanitize_start = std::time::Instant::now();
    let repaired_pairs = repair_missing_tool_result_pairs(&mut selected, preserve_turns);
    if repaired_pairs > 0 {
        super::log_backend(
            "warn",
            &format!(
                "[CHAT] Added {} recoverable tool_result block(s) for unmatched tool call IDs",
                repaired_pairs
            ),
        );
    }

    let final_cleaned: Vec<AIConversationMessage> = selected
        .into_iter()
        .filter(|msg| !msg.content.is_empty())
        .collect();

    let mut merged: Vec<AIConversationMessage> = Vec::new();
    for msg in final_cleaned {
        if let Some(prev) = merged.last_mut() {
            if !preserve_turns && prev.role == msg.role {
                super::log_backend(
                    "warn",
                    &format!(
                        "[CHAT] Merging consecutive {} messages: {} into {}",
                        msg.role, msg.iri, prev.iri
                    ),
                );
                prev.tool_result_refs.extend(msg.tool_result_refs);
                prev.content.extend(msg.content);
                continue;
            }
        }
        merged.push(msg);
    }

    super::log_backend(
        "info",
        &format!(
            "[CHAT] history done: msgs_out={} tokens={}/{} read={}ms sanitize={}ms total={}ms",
            merged.len(),
            total_tokens,
            max_tokens,
            t_read_ms,
            t_sanitize_start.elapsed().as_millis(),
            t_read_start.elapsed().as_millis(),
        ),
    );

    Ok((merged, total_tokens))
}

/// Repair interrupted histories in memory instead of dropping unmatched tool calls.
/// A persisted assistant call may survive a crash while its result message is still
/// missing; forwarding that call to a provider without an output is rejected by APIs
/// such as OpenAI Responses. The synthetic result explicitly records that execution
/// could not be confirmed and uses the original call ID.
fn repair_missing_tool_result_pairs(
    messages: &mut Vec<AIConversationMessage>,
    preserve_turns: bool,
) -> usize {
    const RECOVERY_RESULT: &str = "Tool execution was interrupted before its result could be confirmed. Do not repeat the call if it may have changed data; explain that the result is unknown.";

    fn assistant_tool_ids(message: &AIConversationMessage) -> Vec<(String, bool)> {
        if message.role != "assistant" {
            return Vec::new();
        }
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, .. } if !id.is_empty() => {
                    Some((id.clone(), name != "ask_question"))
                }
                _ => None,
            })
            .collect()
    }

    fn pending_tool_ids(message: &AIConversationMessage) -> Vec<String> {
        assistant_tool_ids(message)
            .into_iter()
            .filter_map(|(id, requires_output)| requires_output.then_some(id))
            .collect()
    }

    fn synthetic_result_message(
        assistant: &AIConversationMessage,
        call_ids: &[String],
    ) -> AIConversationMessage {
        AIConversationMessage {
            tool_result_refs: Vec::new(),
            iri: format!("synthetic:tool_results_recovery:{}", assistant.iri),
            role: "user".to_string(),
            content: call_ids
                .iter()
                .map(|tool_use_id| ContentBlock::ToolResult {
                    tool_use_id: tool_use_id.clone(),
                    content: RECOVERY_RESULT.to_string(),
                    is_error: Some(true),
                    duration_ms: None,
                })
                .collect(),
            timestamp: assistant.timestamp.saturating_add(1),
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
        }
    }

    let original = std::mem::take(messages);
    let mut repaired: Vec<AIConversationMessage> = Vec::with_capacity(original.len());
    let mut repaired_count = 0;

    for mut message in original {
        let previous_calls = repaired
            .last()
            .filter(|previous| previous.role == "assistant")
            .map(assistant_tool_ids)
            .unwrap_or_default();
        let pending: Vec<String> = previous_calls
            .iter()
            .filter_map(|(id, requires_output)| requires_output.then_some(id.clone()))
            .collect();

        if message.role == "user" {
            let expected: std::collections::HashSet<&str> =
                previous_calls.iter().map(|(id, _)| id.as_str()).collect();
            message.content.retain(|block| match block {
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    expected.contains(tool_use_id.as_str())
                }
                _ => true,
            });

            if !pending.is_empty() {
                let existing: std::collections::HashSet<&str> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                        _ => None,
                    })
                    .collect();
                let missing: Vec<String> = pending
                    .into_iter()
                    .filter(|id| !existing.contains(id.as_str()))
                    .collect();
                if !missing.is_empty() {
                    repaired_count += missing.len();
                    let results = synthetic_result_message(repaired.last().unwrap(), &missing);
                    // Keep the synthetic result with the interrupted call.
                    // Remote APIs retain their existing message layout.
                    let has_user_content = message
                        .content
                        .iter()
                        .any(|block| !matches!(block, ContentBlock::ToolResult { .. }));
                    let has_result = message
                        .content
                        .iter()
                        .any(|block| matches!(block, ContentBlock::ToolResult { .. }));
                    if preserve_turns && has_user_content && !has_result {
                        repaired.push(results);
                        repaired.push(message);
                        continue;
                    }
                    let result_blocks = results.content;
                    let insert_at = message
                        .content
                        .iter()
                        .position(|block| !matches!(block, ContentBlock::ToolResult { .. }))
                        .unwrap_or(message.content.len());
                    message.content.splice(insert_at..insert_at, result_blocks);
                }
            }
        } else if !pending.is_empty() {
            // Keep the API sequence valid even if another assistant message or an
            // end-of-history boundary follows an unfinished call.
            let results = synthetic_result_message(repaired.last().unwrap(), &pending);
            repaired_count += pending.len();
            repaired.push(results);
        }

        repaired.push(message);
    }

    if let Some(last) = repaired.last() {
        let pending = pending_tool_ids(last);
        if !pending.is_empty() {
            let results = synthetic_result_message(last, &pending);
            repaired_count += pending.len();
            repaired.push(results);
        }
    }

    *messages = repaired;
    repaired_count
}

/// Log a single API call to the ontology as a foundation:AIAPICall entity
pub async fn log_api_call(
    executor: &DbExecutor,
    app: &tauri::AppHandle,
    model: &str,
    input_tokens: u32,
    output_tokens: u32,
    cache_creation_tokens: u32,
    cache_read_tokens: u32,
    conversation_id: Option<&str>,
    message_iri: Option<&str>,
) -> Result<(), String> {
    let timestamp = chrono::Utc::now().timestamp_millis();
    let iri = format!("foundation:AIAPICall_{}", timestamp);
    let model = model.to_string();
    let conversation_iri = conversation_id.map(|s| s.to_string());
    let message_iri_opt = message_iri.map(|s| s.to_string());

    executor
        .write(move |conn| {
            // Build all triples in memory and insert in one bulk call — bypasses OWL
            // validation (add_property runs has_prop + cardinality + domain/range checks
            // per property; for a brand-new IRI every check is pure overhead, and
            // generatedByConversation validation alone cost ~250ms, causing read-pool
            // exhaustion under concurrent load).
            let lit = |value: String, datatype: &str| Object::Literal {
                value,
                datatype: Some(datatype.to_string()),
                language: None,
            };
            let called_at_dt = chrono::DateTime::from_timestamp_millis(timestamp)
                .unwrap_or_default()
                .to_rfc3339();
            let cost = estimate_call_cost(
                conn,
                &model,
                input_tokens,
                output_tokens,
                cache_creation_tokens,
                cache_read_tokens,
            );

            let mut triples: Vec<Triple> = Vec::with_capacity(16);
            triples.push(Triple::new(
                &iri,
                "rdf:type",
                Object::Iri("foundation:AIAPICall".to_string()),
            ));
            triples.push(Triple::new(
                &iri,
                "rdfs:label",
                lit("AI API Call".to_string(), "xsd:string"),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:model",
                lit(model.clone(), "xsd:string"),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:inputTokens",
                Object::Integer(input_tokens as i64),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:outputTokens",
                Object::Integer(output_tokens as i64),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:cacheCreationTokens",
                Object::Integer(cache_creation_tokens as i64),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:cacheReadTokens",
                Object::Integer(cache_read_tokens as i64),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:calledAt",
                Object::DateTime(called_at_dt.clone()),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:hasStartTime",
                Object::DateTime(called_at_dt.clone()),
            ));
            triples.push(Triple::new(
                &iri,
                "foundation:hasEndTime",
                Object::DateTime(called_at_dt),
            ));
            if let Some(conv_iri) = conversation_iri {
                triples.push(Triple::new(
                    &iri,
                    "foundation:generatedByConversation",
                    Object::Iri(conv_iri),
                ));
            }
            if let Some(msg_iri) = message_iri_opt {
                triples.push(Triple::new(
                    &iri,
                    "foundation:generatedMessage",
                    Object::Iri(msg_iri),
                ));
            }
            if let Some(c) = cost {
                triples.push(Triple::new(
                    &iri,
                    "foundation:estimatedCost",
                    Object::Number(c),
                ));
            }

            crate::owl::assert_raw_triples(conn, &triples, "ai")
                .map_err(|e| format!("Failed to save AIAPICall: {}", e))?;

            Ok(iri)
        })
        .await
        .map(|call_iri| {
            if conversation_id.is_some() {
                use crate::commands::formula_worker::{
                    create_instance_recalc_jobs, FormulaWorker,
                };
                use tauri::Manager;
                if app.try_state::<FormulaWorker>().is_some() {
                    let app_handle = app.clone();
                    let executor_clone = executor.clone();
                    tauri::async_runtime::spawn(async move {
                        let jobs = create_instance_recalc_jobs(
                            &executor_clone,
                            &call_iri,
                            "foundation:generatedByConversation",
                        )
                        .await
                        .unwrap_or_default();
                        for job in jobs {
                            if let Some(worker) = app_handle.try_state::<FormulaWorker>() {
                                if let Err(error) = worker.enqueue(job, vec![], vec![]) {
                                    crate::commands::log_backend("error", &format!("Failed to enqueue generated entity formula recalculation: {error}"));
                                }
                            }
                        }
                    });
                }
            }
        })
}

fn estimate_call_cost(
    conn: &crate::eavto::Connection,
    model_identifier: &str,
    input_tokens: u32,
    output_tokens: u32,
    cache_creation_tokens: u32,
    cache_read_tokens: u32,
) -> Option<f64> {
    let model_iris = Individual::find_by_class_and_properties(
        conn,
        "foundation:AIModel",
        &[("foundation:modelIdentifier", model_identifier)],
    )
    .ok()?;

    let model_iri = model_iris.into_iter().next()?;
    let model_ind = Individual::get(conn, &model_iri).ok().flatten()?;

    let get_price = |prop: &str| -> Option<f64> {
        model_ind
            .properties
            .iter()
            .find(|(k, _)| k == prop)
            .and_then(|(_, v)| match v {
                Object::Number(n) => Some(*n),
                Object::Literal { value, .. } => value.parse::<f64>().ok(),
                _ => None,
            })
    };

    let input_price = get_price("foundation:inputPricePerMTok")?;
    let output_price = get_price("foundation:outputPricePerMTok")?;
    let cache_write_price = get_price("foundation:cacheWrite5minPricePerMTok").unwrap_or(0.0);
    let cache_read_price = get_price("foundation:cacheReadPricePerMTok").unwrap_or(0.0);

    let cost = (input_tokens as f64 * input_price
        + output_tokens as f64 * output_price
        + cache_creation_tokens as f64 * cache_write_price
        + cache_read_tokens as f64 * cache_read_price)
        / 1_000_000.0;

    Some(cost)
}

pub(crate) fn get_tokenizer() -> Result<&'static tiktoken_rs::CoreBPE, String> {
    static TOKENIZER: std::sync::OnceLock<tiktoken_rs::CoreBPE> = std::sync::OnceLock::new();
    if let Some(bpe) = TOKENIZER.get() {
        return Ok(bpe);
    }
    let bpe = tiktoken_rs::cl100k_base().map_err(|e| format!("Failed to load tokenizer: {}", e))?;
    Ok(TOKENIZER.get_or_init(|| bpe))
}

pub fn tokenize_text(text: &str) -> usize {
    get_tokenizer()
        .map(|bpe| bpe.encode_with_special_tokens(text).len())
        .unwrap_or(0)
}

const MESSAGE_TOKEN_OVERHEAD: usize = 4;
const TOOL_TOKEN_OVERHEAD: usize = 10;

// Only the exact envelope generated by the binary file tools is a document.
// Preserve ordinary JSON and any extra content in the text token count.
fn tool_pdf_tokens(content: &str) -> Option<usize> {
    use base64::Engine;
    if !content.starts_with("[{") || !content.contains("application/pdf") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(content).ok()?;
    let [part] = value.as_array()?.as_slice() else { return None };
    let source = &part["source"];
    if part.as_object()?.len() != 2 || part["type"] != "document"
        || source.as_object()?.len() != 3 || source["type"] != "base64"
        || source["media_type"] != "application/pdf"
    {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(source["data"].as_str()?).ok()?;
    bytes.starts_with(b"%PDF-").then(|| super::estimate_native_pdf_tokens(&bytes))
}

pub fn calculate_content_tokens(blocks: &[ContentBlock]) -> usize {
    let bpe = match get_tokenizer() {
        Ok(b) => b,
        Err(_) => return 0,
    };

    let mut total = MESSAGE_TOKEN_OVERHEAD;

    for block in blocks {
        total += match block {
            ContentBlock::Text { text } => bpe.encode_with_special_tokens(text).len(),
            ContentBlock::ToolUse { name, input, .. } => {
                let json = serde_json::to_string(input).unwrap_or_default();
                bpe.encode_with_special_tokens(name).len()
                    + bpe.encode_with_special_tokens(&json).len()
                    + TOOL_TOKEN_OVERHEAD
            }
            ContentBlock::ToolResult { content, .. } => {
                tool_pdf_tokens(content).unwrap_or_else(|| bpe.encode_with_special_tokens(content).len())
                    + TOOL_TOKEN_OVERHEAD
            }
            ContentBlock::Image { .. } => 0,
            ContentBlock::CameraRef { token_estimate, .. } => *token_estimate,
            ContentBlock::Document { .. } => 0,
            ContentBlock::FileRef { token_estimate, .. } => *token_estimate,
            ContentBlock::Thinking { thinking, .. } => {
                bpe.encode_with_special_tokens(thinking).len()
            }
            ContentBlock::RedactedThinking { .. } => 0,
            ContentBlock::QuestionOutput {
                question, options, ..
            } => {
                let opts = options.join(", ");
                bpe.encode_with_special_tokens(question).len()
                    + bpe.encode_with_special_tokens(&opts).len()
                    + TOOL_TOKEN_OVERHEAD
            }
            ContentBlock::CompactionSummary { text } => bpe.encode_with_special_tokens(text).len(),
        };
    }

    total
}

#[cfg(test)]
mod tool_result_recovery_tests {
    #[test]
    fn only_single_generated_document_uses_pdf_estimate() {
        let mut result = serde_json::json!([{"type":"document","source":{
            "type":"base64","media_type":"application/pdf","data":"JVBERi0xLjQK"
        }}]);
        assert!(super::tool_pdf_tokens(&result.to_string()).is_some());
        result[0]["extra"] = serde_json::json!("still count me");
        assert!(super::tool_pdf_tokens(&result.to_string()).is_none());
        assert!(super::tool_pdf_tokens("ordinary text").is_none());
    }

    use super::{repair_missing_tool_result_pairs, AIConversationMessage, ContentBlock};

    #[test]
    fn invalid_tool_call_gets_error_result_with_same_call_id() {
        let call_id = "call-invalid-describe-property";
        let mut history = vec![
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: "foundation:assistant-message".to_string(),
                role: "assistant".to_string(),
                content: vec![ContentBlock::ToolUse {
                    id: call_id.to_string(),
                    name: "describe_property".to_string(),
                    input: serde_json::json!({ "iri": null }),
                    reason: Some("Inspecionar propriedade".to_string()),
                }],
                timestamp: 100,
                token_count: None,
                model: None,
                stop_reason: Some("tool_calls".to_string()),
                input_tokens: None,
                output_tokens: None,
            },
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: "foundation:next-assistant-message".to_string(),
                role: "assistant".to_string(),
                content: vec![ContentBlock::Text {
                    text: "Continuando após recuperação".to_string(),
                }],
                timestamp: 200,
                token_count: None,
                model: None,
                stop_reason: None,
                input_tokens: None,
                output_tokens: None,
            },
        ];

        assert_eq!(repair_missing_tool_result_pairs(&mut history, false), 1);
        assert_eq!(history.len(), 3);
        assert_eq!(history[1].role, "user");
        assert!(matches!(
            &history[1].content[0],
            ContentBlock::ToolResult {
                tool_use_id,
                is_error: Some(true),
                ..
            } if tool_use_id.as_str() == call_id
        ));
        assert_eq!(history[2].iri, "foundation:next-assistant-message");
    }

    #[test]
    fn orphan_tool_result_without_preceding_tool_call_is_removed() {
        let mut history = vec![
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: "foundation:assistant-message".to_string(),
                role: "assistant".to_string(),
                content: vec![ContentBlock::Text {
                    text: "Resposta comum".to_string(),
                }],
                timestamp: 100,
                token_count: None,
                model: None,
                stop_reason: Some("end_turn".to_string()),
                input_tokens: None,
                output_tokens: None,
            },
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: "foundation:orphan-result-message".to_string(),
                role: "user".to_string(),
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "call-without-tool-use".to_string(),
                    content: "stale output".to_string(),
                    is_error: Some(false),
                    duration_ms: None,
                }],
                timestamp: 200,
                token_count: None,
                model: None,
                stop_reason: None,
                input_tokens: None,
                output_tokens: None,
            },
        ];

        assert_eq!(repair_missing_tool_result_pairs(&mut history, false), 0);
        assert!(history[1].content.is_empty());
    }

    #[test]
    fn local_recovery_keeps_new_request_after_interrupted_call() {
        fn message(iri: &str, role: &str, content: Vec<ContentBlock>) -> AIConversationMessage {
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: iri.into(), role: role.into(), content, timestamp: 1,
                token_count: None, model: None, stop_reason: None,
                input_tokens: None, output_tokens: None,
            }
        }
        let mut history = vec![
            message("old", "user", vec![ContentBlock::Text { text: "x".repeat(190_000) }]),
            message("call", "assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "search".into(),
                input: serde_json::json!({}), reason: None,
            }]),
            message("new", "user", vec![ContentBlock::Text { text: "new request".into() }]),
        ];
        assert_eq!(repair_missing_tool_result_pairs(&mut history, true), 1);
        assert_eq!(history.len(), 4);
        assert!(matches!(&history[2].content[0], ContentBlock::ToolResult {
            tool_use_id, is_error: Some(true), ..
        } if tool_use_id == "call-1"));
        assert_eq!(history[3].iri, "new");
        assert_eq!(history[3].content.len(), 1);
        assert_eq!(repair_missing_tool_result_pairs(&mut history, true), 0);
    }

    #[test]
    fn local_recovery_keeps_existing_result_separate_from_next_request() {
        let mut history = vec![
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: "call".into(), role: "assistant".into(),
                content: vec![ContentBlock::ToolUse {
                    id: "call-1".into(), name: "search".into(),
                    input: serde_json::json!({}), reason: None,
                }], timestamp: 1, token_count: None, model: None, stop_reason: None,
                input_tokens: None, output_tokens: None,
            },
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: "result".into(), role: "user".into(),
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "call-1".into(), content: "result".into(),
                    is_error: None, duration_ms: None,
                }], timestamp: 2, token_count: None, model: None, stop_reason: None,
                input_tokens: None, output_tokens: None,
            },
            AIConversationMessage {
                tool_result_refs: Vec::new(),
                iri: "new".into(), role: "user".into(),
                content: vec![ContentBlock::Text { text: "new request".into() }],
                timestamp: 3, token_count: None, model: None, stop_reason: None,
                input_tokens: None, output_tokens: None,
            },
        ];
        assert_eq!(repair_missing_tool_result_pairs(&mut history, true), 0);
        assert_eq!(history.len(), 3);
        assert_eq!(history[1].iri, "result");
        assert_eq!(history[2].iri, "new");
    }

}

#[cfg(test)]
mod delegated_receipt_tests {
    use super::*;

    #[tokio::test]
    async fn terminal_updates_are_assistant_receipts_and_replay_is_idempotent() {
        let conversation = "test:conversation";
        let task = "test:task";
        let executor = DbExecutor::new_in_memory(crate::ai::functions::delegation::fixture());
        let old = create_delegated_result_message(
            &executor, conversation, task, 41, "foundation:Rejected", "Missing records.",
        ).await.unwrap().unwrap();
        assert!(create_delegated_result_message(
            &executor, conversation, task, 41, "foundation:Rejected", "Missing records.",
        ).await.unwrap().is_none());
        let new = create_delegated_result_message(
            &executor, conversation, task, 42, "foundation:Completed", "Verified report.",
        ).await.unwrap().unwrap();
        assert_ne!(old, new);
        executor.write(move |conn| {
            for (iri, expected) in [(old, "Missing records."), (new, "Verified report.")] {
                let blocks = load_content_blocks(conn, &iri)?;
                assert!(matches!(blocks.as_slice(), [ContentBlock::Text { text }] if text == expected));
                assert_eq!(crate::owl::get_literal_property(conn, &iri, "foundation:role")
                    .unwrap().as_deref(), Some("assistant"));
                assert_eq!(crate::owl::get_literal_property(conn, &iri, "foundation:stopReason")
                    .unwrap().as_deref(), Some(TASK_RECEIPT_STOP_REASON));
            }
            Ok(String::new())
        }).await.unwrap();
    }
}

#[cfg(test)]
mod response_duration_tests {
    use super::*;
    // @ac foundation:AcceptanceCriterion_1798551930767
    #[tokio::test]
    async fn automatic_handoff_has_elapsed_time_but_no_fabricated_provider_usage() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::owl::initialize_db(&dir.path().join("handoff.sqlite")).unwrap();
        crate::core_ontology::chat::sync_response_duration_property(&mut conn).unwrap();
        let executor = DbExecutor::new_in_memory(conn);
        let content = r#"[{"type":"text","text":"Encaminhada."}]"#;
        let id = create_assistant_message(
            &executor, "test:handoff", content, "foundation-routing", "end_turn",
            None, Some(ResponseClock::Accepted(
                std::time::Instant::now() - std::time::Duration::from_millis(2310)
            )),
        ).await.unwrap();
        executor.write(move |conn| {
            let triples = crate::eavto::query::get_by_entity(conn, &id)
                .map_err(|error| error.to_string())?.triples;
            assert_eq!(triple_int(&triples, "foundation:inputTokens"), None);
            assert_eq!(triple_int(&triples, "foundation:outputTokens"), None);
            assert!(response_generation_duration_ms(&triples).is_some_and(|ms| ms >= 2310));
            Ok(String::new())
        }).await.unwrap();
    }


    #[tokio::test]
    async fn response_duration_persists_with_tokens_and_is_absent_for_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = crate::owl::initialize_db(&dir.path().join("response-duration.sqlite")).unwrap();
        crate::core_ontology::chat::sync_response_duration_property(&mut conn).unwrap();
        crate::core_ontology::chat::sync_response_duration_property(&mut conn).unwrap();
        let executor = DbExecutor::new_in_memory(conn);
        let conversation = "test:ResponseDurationConversation";
        let content = r#"[{"type":"text","text":"Resposta sintética."}]"#;
        let measured = create_assistant_message(
            &executor, conversation, content, "fixture", "end_turn", Some((42, 10, 0, 0)), Some(ResponseClock::Measured(7250)),
        ).await.unwrap();
        let check = executor.write(move |conn| {
            let triples = crate::eavto::query::get_by_entity(conn, &measured)
                .map_err(|error| error.to_string())?.triples;
            assert_eq!(response_generation_duration_ms(&triples), Some(7250));
            assert_eq!(triple_int(&triples, "foundation:inputTokens"), Some(42));
            assert_eq!(triple_int(&triples, "foundation:outputTokens"), Some(10));
            Ok(String::new())
        }).await;
        check.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let legacy = create_assistant_message(
            &executor, conversation, content, "fixture", "end_turn", Some((32, 12, 0, 0)), None,
        ).await.unwrap();
        executor.write(move |conn| {
            let triples = crate::eavto::query::get_by_entity(conn, &legacy)
                .map_err(|error| error.to_string())?.triples;
            assert_eq!(response_generation_duration_ms(&triples), None);
            Ok(String::new())
        }).await.unwrap();
    }
}

#[cfg(test)]
mod quarantine_summary_tests {
    use super::*;

    #[tokio::test]
    async fn reload_recovers_only_visible_authorized_file_after_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite");
        let mut conn = crate::owl::initialize_db(&path).unwrap();
        let iri = |s: &str, p: &str, o: &str| Triple::new(s, p, Object::Iri(o.into()));
        let lit = |s: &str, p: &str, v: &str| Triple::new(s, p, Object::Literal {
            value: v.into(), datatype: Some("xsd:string".into()), language: None,
        });
        let at = |s: &str, sec: usize| Triple::new(s, "foundation:sentAt",
            Object::DateTime(format!("2026-01-01T00:00:{sec:02}Z")));
        let mut rows = vec![
            iri("foundation:AIConversation", "rdf:type", "owl:Class"),
            iri("foundation:conversationFocusState", "rdf:type", "owl:DatatypeProperty"),
            iri("foundation:conversationFocusState", "rdfs:domain", "foundation:AIConversation"),
            iri("foundation:conversationFocusState", "rdfs:range", "xsd:string"),
            iri("test:chat", "rdf:type", "foundation:AIConversation"),
            iri("test:other", "rdf:type", "foundation:AIConversation"),
            iri("test:chat", "foundation:summaryUpToMessage", "test:cutoff"),
            lit("test:chat", "foundation:conversationFocusState",
                r#"{"quarantinedMessages":["test:bad"]}"#),
            iri("test:summary", "foundation:hasContentBlock", "test:summaryblock"),
            lit("test:summaryblock", "foundation:summaryText", "TAINTED_SENTINEL"),
            iri("test:early", "foundation:hasContentBlock", "test:fileblock"),
            iri("test:cutoff", "foundation:hasContentBlock", "test:unicode"),
            iri("test:unicode", "rdf:type", "anthropic:TextBlock"),
            lit("test:unicode", "anthropic:text", &"漢ç".repeat(4096)),
            iri("test:fileblock", "rdf:type", "foundation:FileRefBlock"),
            iri("test:fileblock", "foundation:fileRef", "test:allowed-pdf"),
            lit("test:fileblock", "foundation:attachedFileName", "allowed.pdf"),
            iri("test:bad", "foundation:hasContentBlock", "test:badblock"),
            iri("test:badblock", "rdf:type", "foundation:FileRefBlock"),
            iri("test:badblock", "foundation:fileRef", "test:secret-pdf"),
            iri("test:othermsg", "foundation:hasContentBlock", "test:otherblock"),
            iri("test:otherblock", "rdf:type", "foundation:FileRefBlock"),
            iri("test:otherblock", "foundation:fileRef", "test:other-pdf"),
            iri("test:new", "foundation:hasContentBlock", "test:newtext"),
            iri("test:newtext", "rdf:type", "anthropic:TextBlock"),
            lit("test:newtext", "anthropic:text", "Leia o arquivo anterior"),
        ];
        for (id, chat, role, sec) in [
            ("test:early", "test:chat", "user", 0),
            ("test:bad", "test:chat", "user", 1),
            ("test:othermsg", "test:other", "user", 2),
            ("test:cutoff", "test:chat", "user", 3),
            ("test:new", "test:chat", "user", 4),
            ("test:summary", "test:chat", "compaction", 5),
        ] {
            rows.extend([
                iri(id, "rdf:type", "foundation:AIConversationMessage"),
                iri(id, "foundation:partOfConversation", chat),
                lit(id, "foundation:role", role), at(id, sec),
            ]);
        }
        // A legitimate file can precede hundreds of newer text messages.
        for n in 0..260 {
            let id = format!("test:msg{n:03}");
            rows.extend([
                iri(&id, "rdf:type", "foundation:AIConversationMessage"),
                iri(&id, "foundation:partOfConversation", "test:chat"),
                lit(&id, "foundation:role", "user"), at(&id, 2),
            ]);
        }
        crate::owl::assert_raw_triples(&mut conn, &rows, "test").unwrap();
        drop(conn);
        let conn = crate::owl::initialize_db(&path).unwrap();
        let safety = super::super::chat::focus::load_history_safety(&conn, "test:chat").unwrap();
        let executor = DbExecutor::new(conn, path);
        for _ in 0..2 {
            let (history, _) = load_conversation_history_preserving_turns(&executor, "test:chat", 8192)
                .await.unwrap();
            let mut refs = Vec::new();
            let mut text = String::new();
            for message in &history {
                for block in &message.content {
                    match block {
                        ContentBlock::FileRef { file_iri, .. } => refs.push(file_iri.clone()),
                        ContentBlock::Text { text: value } => text.push_str(value),
                        _ => {}
                    }
                }
            }
            assert_eq!(refs, ["test:allowed-pdf"]);
            assert!(!text.contains("TAINTED_SENTINEL"));
            assert!(!text.contains("secret-pdf") && !text.contains("other-pdf"));
            assert!(text.contains("Leia o arquivo anterior"));
            // The follow-up arrived before the compaction message was saved.
            assert!(history.iter().any(|m| m.iri == "test:new"));
            let selected = super::super::chat::focus::select_history(&history, &safety, &[]);
            for claude in [true, false] {
                let request = crate::ai::GenerateRequest {
                    messages: selected.iter().map(|m| super::super::chat::message_to_api_format(m)).collect(),
                    system: None, blackboard_context: None, max_tokens: Some(200), temperature: None,
                    tools: None, supports_web_tools: false, thinking: None, tool_choice: None,
                };
                let wire = crate::ai::providers::procedural_fixture_request(request, claude);
                assert_eq!(wire.matches("test:allowed-pdf").count(), 1);
                assert!(wire.contains("Leia o arquivo anterior"));
                assert!(!wire.contains("test:secret-pdf") && !wire.contains("TAINTED_SENTINEL"));
            }
        }
        let (previous, _) = load_compaction_block(&executor, "test:chat").await.unwrap();
        let previous = previous.unwrap();
        assert!(previous.contains("test:allowed-pdf"));
        assert!(previous.contains("漢ç") && previous.len() < 4096);
        assert!(!previous.contains("TAINTED_SENTINEL") && !previous.contains("secret-pdf"));

        // An unrelated cutoff cannot authorize a summary or hide this chat's
        // current request. Fall back to its bounded, visible original history.
        executor.write(|conn| {
            Individual::clear_property(conn, "test:chat", "foundation:summaryUpToMessage", "test")
                .map_err(|e| e.to_string())?;
            crate::owl::assert_raw_triples(conn, &[Triple::new(
                "test:chat", "foundation:summaryUpToMessage", Object::Iri("test:othermsg".into()),
            )], "test").map_err(|e| e.to_string())?;
            Ok(String::new())
        }).await.unwrap();
        let (history, _) = load_conversation_history_preserving_turns(&executor, "test:chat", 8192)
            .await.unwrap();
        let selected = super::super::chat::focus::select_history(&history, &safety, &[]);
        let wire = serde_json::to_string(&selected.iter()
            .map(|m| super::super::chat::message_to_api_format(m).content).collect::<Vec<_>>()).unwrap();
        assert!(wire.contains("Leia o arquivo anterior"));
        assert!(!wire.contains("test:other-pdf") && !wire.contains("TAINTED_SENTINEL"));
    }
}
