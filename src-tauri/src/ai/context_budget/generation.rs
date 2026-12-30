//! One loop owns one generation. Only the admitted view is frozen. The raw
//! ledger stays available for summaries, authorization checks and recovery.
// @story foundation:UserStory_1798665132378
use super::{project, AiProvider, Budget, ChatMessage, GenerateRequest, Report};
use sha2::{Digest, Sha256};

/// Compare before injecting temporary dates, attachments and optional context.
/// Include identity and storage references, which are not serialized on the wire.
pub(crate) struct Source(Vec<[u8; 32]>);
impl Source {
    pub fn capture(messages: &[ChatMessage], ids: &[&str]) -> Self {
        Self(
            messages
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let bytes = serde_json::to_vec(&(
                        ids.get(i),
                        &m.role,
                        &m.content,
                        &m.tool_result_refs,
                        m.is_context_summary,
                        m.is_context_continuation,
                    ))
                    .expect("serializable chat message");
                    Sha256::digest(bytes).into()
                })
                .collect(),
        )
    }
}

#[derive(Default)]
pub(crate) struct Generation {
    sent: Option<(Source, usize, GenerateRequest)>,
}

impl Generation {
    pub fn active(&self) -> bool {
        self.sent.is_some()
    }

    pub fn reset(&mut self, provider: &AiProvider, reason: &'static str) {
        if self.sent.take().is_some() {
            crate::commands::log_backend("debug", &format!("[CONTEXT] new_generation={reason}"));
            if let AiProvider::OpenAIResponses(p) = provider {
                p.reset_generation();
            }
        }
    }

    /// Return the number of immutable messages. Source and admitted offsets
    /// differ when old turns were compressed in the first request.
    pub fn resume(
        &mut self,
        provider: &AiProvider,
        source: &Source,
        request: &mut GenerateRequest,
    ) -> usize {
        let Some((old, consumed, sent)) = &self.sent else {
            return 0;
        };
        if !source.0.starts_with(&old.0) || request.messages.len() < *consumed {
            self.reset(provider, "history");
            return 0;
        }
        if request.system != sent.system
            || request.supports_web_tools != sent.supports_web_tools
            || request.tool_choice != sent.tool_choice
            || serde_json::to_vec(&(&request.tools, &request.thinking)).ok()
                != serde_json::to_vec(&(&sent.tools, &sent.thinking)).ok()
        {
            self.reset(provider, "policy");
            return 0;
        }
        request
            .blackboard_context
            .clone_from(&sent.blackboard_context);
        request
            .messages
            .splice(..*consumed, sent.messages.iter().cloned());
        sent.messages.len()
    }

    pub fn admit(
        &mut self,
        provider: &AiProvider,
        request: &mut GenerateRequest,
        budget: Budget,
        stream: bool,
        source: Source,
        raw_len: usize,
        preflight: Option<Report>,
    ) -> Result<Report, String> {
        let (locked, consumed) = match &self.sent {
            Some((_, consumed, sent)) => (
                sent.messages.len(),
                consumed + (request.messages.len() - sent.messages.len()),
            ),
            None => (0, raw_len),
        };
        let report = match preflight {
            Some(report) if locked == 0 => report,
            _ => super::require(project(provider, request, budget, stream, false, locked)?)?,
        };
        self.sent = Some((source, consumed, request.clone()));
        Ok(report)
    }
}
