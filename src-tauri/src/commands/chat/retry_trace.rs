use crate::ai::functions::delegation::retry::{manual_grant, ManualGrant};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

#[derive(Clone)]
pub(super) struct RetryTrace {
    pub id: String,
    started: Instant,
    dispatch: Arc<OnceLock<ManualGrant>>,
}

tokio::task_local! { pub(super) static RETRY_TRACE: RetryTrace; }

impl RetryTrace {
    pub fn new(id: String) -> Self {
        Self {
            id,
            started: Instant::now(),
            dispatch: Arc::default(),
        }
    }
    // Only the explicit retry command enters RETRY_TRACE. Resolve the human
    // turn under the history writer rather than trusting a tool or UI origin.
    pub(super) fn capture_dispatch(
        &self,
        conn: &crate::owl::Connection,
        conversation: &str,
    ) -> Result<(), String> {
        let state = super::focus::load(conn, conversation)?;
        if state.dispatch_attempts.is_empty() {
            return Ok(());
        }
        if let Some(user) = super::recovery::human_message_at(conn, conversation, &state, 0)? {
            if let Some(grant) = manual_grant(conn, conversation, &user, &self.id)? {
                self.dispatch
                    .set(grant)
                    .map_err(|_| "Retry already prepared".to_string())?;
            }
        }
        Ok(())
    }

    pub fn mark(&self, stage: &str, duration: Instant) {
        crate::commands::log_backend(
            "info",
            &format!(
                "[RETRY_TRACE] id={} stage={} duration_ms={} elapsed_ms={}",
                self.id,
                stage,
                duration.elapsed().as_millis(),
                self.started.elapsed().as_millis()
            ),
        );
    }
}

pub(super) fn current() -> Option<RetryTrace> {
    RETRY_TRACE.try_with(Clone::clone).ok()
}

pub(super) fn current_dispatch() -> Option<ManualGrant> {
    RETRY_TRACE
        .try_with(|trace| trace.dispatch.get().cloned())
        .ok()
        .flatten()
}
