use std::time::Instant;

#[derive(Clone)]
pub(super) struct RetryTrace {
    pub id: String,
    started: Instant,
}

tokio::task_local! { pub(super) static RETRY_TRACE: RetryTrace; }

impl RetryTrace {
    pub fn new(id: String) -> Self {
        Self {
            id,
            started: Instant::now(),
        }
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
