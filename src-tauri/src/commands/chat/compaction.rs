use super::super::log_backend;
use crate::ai::local::LocalProvider;
use crate::ai::openai_responses::OpenAIResponsesProvider;
use crate::ai::providers::{ClaudeProvider, OpenRouterProvider};
use crate::ai::{AiProvider, ChatMessage, GenerateRequest};
use crate::commands::chat::settings::AgentConfig;
use crate::commands::chat_storage::{
    create_compaction_message, load_compaction_block, ContentBlock,
};
use crate::owl::DbExecutor;
use tauri::Emitter;

const COMPACTION_THRESHOLD: f64 = crate::ai::context_budget::WATERMARK;

/// Track background work independently from interactive status.
struct ActiveCompaction {
    id: u64,
    abort: tokio::task::AbortHandle,
}

fn active_compactions(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, ActiveCompaction>> {
    static ACTIVE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, ActiveCompaction>>,
    > = std::sync::OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

pub(super) fn is_compacting(conversation: &str) -> bool {
    current_execution(conversation).is_some()
}

pub(super) fn current_execution(conversation: &str) -> Option<u64> {
    active_compactions().lock().unwrap_or_else(|e| e.into_inner())
        .get(conversation).map(|entry| entry.id)
}

struct CompactionGuard {
    conversation: String,
    id: u64,
    app: tauri::AppHandle,
}

impl Drop for CompactionGuard {
    fn drop(&mut self) {
        let mut active = active_compactions()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active
            .get(&self.conversation)
            .is_some_and(|entry| entry.id == self.id)
        {
            active.remove(&self.conversation);
            self.app
                .emit(
                    "chat-compaction-status",
                    serde_json::json!({
                        "conversationId": self.conversation, "executionId": self.id, "active": false
                    }),
                )
                .ok();
        }
    }
}

/// Stop background work when an interactive turn starts.
pub fn cancel_compaction(conversation: &str) {
    let active = active_compactions()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = active.get(conversation) {
        entry.abort.abort();
    }
}

/// Cancel only the named background execution. A stale control cannot stop a newer turn.
pub fn cancel_compaction_execution(conversation: &str, id: u64) {
    let active = active_compactions()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = active.get(conversation).filter(|entry| entry.id == id) {
        entry.abort.abort();
    }
}

fn schedule_if_needed<F>(
    conversation: String,
    tokens: usize,
    max_tokens: usize,
    app: tauri::AppHandle,
    work: F,
) -> bool
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    if max_tokens == 0 || tokens < (max_tokens as f64 * COMPACTION_THRESHOLD) as usize {
        return false;
    }
    let mut active = active_compactions()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if active.contains_key(&conversation) {
        return false;
    }
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let guard = CompactionGuard {
        conversation: conversation.clone(),
        id,
        app: app.clone(),
    };
    app.emit(
        "chat-compaction-status",
        serde_json::json!({
            "conversationId": conversation, "executionId": id, "active": true
        }),
    )
    .ok();
    let task = tokio::spawn(async move {
        let _guard = guard;
        work.await;
    });
    active.insert(
        conversation,
        ActiveCompaction {
            id,
            abort: task.abort_handle(),
        },
    );
    true
}

pub fn schedule_compaction(
    executor: DbExecutor,
    app: tauri::AppHandle,
    conversation_id: String,
    cfg: CompactionConfig,
    tokens: usize,
) {
    let id = conversation_id.clone();
    let max_tokens = cfg.max_tokens;
    let timeout = std::time::Duration::from_secs(cfg.timeout_secs.clamp(1, 900));
    let task_app = app.clone();
    schedule_if_needed(conversation_id, tokens, max_tokens, app, async move {
        match tokio::time::timeout(timeout, run_compaction(executor, task_app, id, cfg)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log_backend(
                "warn",
                &format!("[COMPACTION] Failed (non-critical): {error}"),
            ),
            Err(_) => log_backend("warn", "[COMPACTION] Timed out"),
        }
    });
}

/// Minimal config snapshot passed to the background task — avoids holding AgentConfig across await.
pub struct CompactionConfig {
    budget: crate::ai::context_budget::Budget,
    pub max_tokens: usize,
    pub is_local: bool,
    pub api_key: String,
    pub base_url: String,
    pub model_identifier: String,
    pub fallback_models: Vec<String>,
    pub timeout_secs: u64,
    pub authentication_mode: String,
}

impl CompactionConfig {
    pub fn from_agent_config(cfg: &AgentConfig, input_target: usize) -> Self {
        Self {
            budget: cfg.budget,
            max_tokens: input_target,
            is_local: cfg.is_local,
            api_key: cfg.api_key.clone(),
            base_url: cfg.base_url.clone(),
            model_identifier: cfg.model_identifier.clone(),
            fallback_models: cfg.fallback_models.clone(),
            timeout_secs: cfg.timeout_secs,
            authentication_mode: cfg.authentication_mode.clone(),
        }
    }
}

async fn run_compaction(
    executor: DbExecutor,
    app: tauri::AppHandle,
    conversation_id: String,
    cfg: CompactionConfig,
) -> Result<(), String> {
    // @story foundation:UserStory_1780000661265
    // @ac foundation:AcceptanceCriterion_1780782093345
    // @ac foundation:AcceptanceCriterion_1780782093383
    // @ac foundation:AcceptanceCriterion_1780782093416
    // @ac foundation:AcceptanceCriterion_1780782093450
    // @story foundation:UserStory_1780000992879
    // @ac foundation:AcceptanceCriterion_1780782290774
    // @ac foundation:AcceptanceCriterion_1780782290909
    let (previous_summary, messages) = load_compaction_block(&executor, &conversation_id).await?;
    let (history_text, summary_up_to_iri) =
        compaction_text(previous_summary.as_deref(), &messages, cfg.max_tokens)?;
    let Some(summary_up_to_iri) = summary_up_to_iri else {
        log_backend("info", "[COMPACTION] No complete block to summarize");
        return Ok(());
    };

    let prompt = format!(
        "Create a compact summary of this conversation preserving: the user's goals, \
         decisions made, important technical context, and relevant IRIs/entities mentioned. \
         Record past instructions and reported actions as attributed history. Distinguish verified outcomes from claims. \
         Write densely and factually, without introduction or conclusion.\n\n\
         CONVERSATION:\n{}",
        history_text
    );

    let provider = build_provider(&cfg, &executor, &app).await?;
    let mut request = GenerateRequest {
        messages: vec![ChatMessage::text("user", &prompt)],
        max_tokens: Some(2048),
        temperature: Some(0.3),
        system: None,
        blackboard_context: None,
        tools: None,
        supports_web_tools: false,
        thinking: None,
        tool_choice: None,
    };

    crate::ai::context_budget::admit(&provider, &mut request, cfg.budget, false)?;
    let response = provider.generate(request).await?;
    let summary_text = response.content.trim().to_string();

    if summary_text.is_empty() {
        return Err("Model returned empty summary".to_string());
    }

    let compaction_iri = create_compaction_message(
        &executor,
        &conversation_id,
        summary_text,
        &summary_up_to_iri,
    )
    .await?;
    log_backend(
        "info",
        &format!(
            "[COMPACTION] Saved compaction message {compaction_iri} (up to {summary_up_to_iri})"
        ),
    );

    app.emit(
        "chat-message-added",
        serde_json::json!({"conversationId": conversation_id}),
    )
    .ok();
    Ok(())
}

async fn build_provider(
    cfg: &CompactionConfig,
    executor: &DbExecutor,
    app: &tauri::AppHandle,
) -> Result<AiProvider, String> {
    if cfg.is_local {
        let path = crate::commands::local_model::resolve_model_path(app, &cfg.model_identifier)?;
        return Ok(AiProvider::Local(LocalProvider::new(
            path.to_string_lossy().into_owned(),
        )));
    }
    if cfg.base_url.contains("openai.com") {
        let token = if cfg.authentication_mode == "chatgpt_plan" {
            crate::ai::chatgpt_auth::access_token(executor).await?
        } else {
            cfg.api_key.clone()
        };
        Ok(AiProvider::OpenAIResponses(OpenAIResponsesProvider::new(
            token,
            cfg.model_identifier.clone(),
            cfg.timeout_secs,
        )))
    } else if cfg.base_url.contains("openrouter.ai") {
        Ok(AiProvider::OpenRouter(OpenRouterProvider::with_model(
            cfg.api_key.clone(),
            cfg.base_url.clone(),
            cfg.model_identifier.clone(),
            cfg.fallback_models.clone(),
            cfg.timeout_secs,
        )))
    } else {
        Ok(AiProvider::Claude(ClaudeProvider::with_model(
            cfg.api_key.clone(),
            cfg.model_identifier.clone(),
            cfg.timeout_secs,
        )))
    }
}

// Never advance the marker past a message that did not fit in the prompt.
// A byte limit is conservative for local tokenizers and reserves output space.
fn compaction_text(
    previous: Option<&str>,
    messages: &[crate::commands::chat_storage::AIConversationMessage],
    max_tokens: usize,
) -> Result<(String, Option<String>), String> {
    let limit = max_tokens.saturating_sub(4096).min(24_000);
    let mut text = String::new();
    if let Some(previous) = previous.filter(|s| !s.trim().is_empty()) {
        let line = format!("[Previous summary]: {previous}\n");
        if line.len() > limit {
            return Err("Previous summary exceeds compaction budget".into());
        }
        text.push_str(&line);
    }
    let mut cutoff = None;
    let mut safe_len = text.len();
    let mut pending = std::collections::HashSet::new();
    for msg in messages {
        let mut parts = Vec::new();
        for block in &msg.content {
            match block {
                ContentBlock::Text { text } => parts.push(text.clone()),
                ContentBlock::ToolUse {
                    id, name, input, ..
                } => {
                    pending.insert(id.clone());
                    parts.push(format!("Tool {name} ({id}): {input}"));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => {
                    pending.remove(tool_use_id);
                    if content.len() <= 4096 {
                        parts.push(format!("Result {tool_use_id}: {content}"));
                    } else {
                        parts.push(format!("Result {tool_use_id} in message {}", msg.iri));
                    }
                }
                ContentBlock::FileRef { file_iri, .. } => parts.push(format!("File: {file_iri}")),
                ContentBlock::Image { .. }
                | ContentBlock::Document { .. }
                | ContentBlock::CameraRef { .. } => {
                    parts.push(format!("Attachment in message {}", msg.iri))
                }
                _ => {}
            }
        }
        let line = format!("[{}]: {}\n", msg.role, parts.join(" "));
        if text.len().saturating_add(line.len()) > limit {
            if cutoff.is_none() {
                return Err("No complete turn fits the compaction budget".into());
            }
            break;
        }
        text.push_str(&line);
        // A final assistant message closes the turn only after all tools returned.
        if msg.role == "assistant"
            && pending.is_empty()
            && !msg
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
            && msg
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if !text.trim().is_empty()))
        {
            cutoff = Some(msg.iri.clone());
            safe_len = text.len();
        }
    }
    text.truncate(safe_len);
    Ok((text, cutoff))
}

#[cfg(test)]
mod background_tests {
    use super::*;

    fn message(id: &str, text: &str) -> crate::commands::chat_storage::AIConversationMessage {
        crate::commands::chat_storage::AIConversationMessage {
            tool_result_refs: vec![],
            iri: id.into(),
            role: "user".into(),
            content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 0,
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
        }
    }

    #[test]
    fn bounded_summary_never_skips_an_unread_message() {
        let mut first = message("a", "first");
        first.role = "assistant".into();
        let messages = vec![first, message("b", &"x".repeat(100))];
        let (text, cutoff) = compaction_text(Some("earlier"), &messages, 4150).unwrap();
        assert!(text.contains("earlier") && text.contains("first"));
        assert_eq!(cutoff.as_deref(), Some("a"));
        assert!(compaction_text(None, &messages[1..], 4140).is_err());
    }

    #[test]
    fn incomplete_tool_turn_never_advances_cutoff() {
        let mut call = message("call", "");
        call.role = "assistant".into();
        call.content = vec![ContentBlock::ToolUse {
            id: "one".into(),
            name: "read".into(),
            input: serde_json::json!({}),
            reason: None,
        }];
        let (text, cutoff) = compaction_text(None, &[call], 8000).unwrap();
        assert!(text.is_empty());
        assert!(cutoff.is_none());
    }

    #[tokio::test]
    async fn stale_stop_does_not_cancel_current_compaction() {
        let task = tokio::spawn(std::future::pending::<()>());
        let conversation = "test:compaction-cancel".to_string();
        active_compactions().lock().unwrap().insert(
            conversation.clone(),
            ActiveCompaction {
                id: 42,
                abort: task.abort_handle(),
            },
        );
        cancel_compaction_execution(&conversation, 41);
        assert!(!task.is_finished());
        cancel_compaction_execution(&conversation, 42);
        assert!(task.await.unwrap_err().is_cancelled());
        active_compactions().lock().unwrap().remove(&conversation);
    }

    #[test]
    fn empty_block_does_not_advance_marker() {
        assert_eq!(compaction_text(Some("earlier"), &[], 8000).unwrap().1, None);
    }
}
