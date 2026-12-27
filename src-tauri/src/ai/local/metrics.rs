//! Opt-in local inference metrics. Only fixed labels and numeric counters may be logged.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Section {
    pub count: usize,
    pub bytes: usize,
}

impl Section {
    pub fn add(&mut self, bytes: usize) {
        self.count += 1;
        self.bytes += bytes;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sections {
    pub history_target_ctx_tokens: u32,
    pub instructions: Section,
    pub tools: Section,
    pub summary: Section,
    pub recent: Section,
    pub tool_messages: Section,
    pub facts: Section,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum CacheReason {
    NoSession,
    Poisoned,
    Pressure,
    SessionChanged,
    ModelChanged,
    Capacity,
    Growth,
    Allocation,
    PrefixMiss,
    PrefixHit,
    RewindFailed,
    Retry,
    Cold,
}

impl CacheReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoSession => "no_session",
            Self::Poisoned => "poisoned",
            Self::Pressure => "pressure",
            Self::SessionChanged => "session_changed",
            Self::ModelChanged => "model_changed",
            Self::Capacity => "capacity",
            Self::Growth => "growth",
            Self::Allocation => "allocation",
            Self::PrefixMiss => "prefix_miss",
            Self::PrefixHit => "prefix_hit",
            Self::RewindFailed => "rewind_failed",
            Self::Retry => "retry",
            Self::Cold => "cold",
        }
    }
}

pub(super) fn admission_reason(
    session: bool,
    poisoned: bool,
    pressure_normal: bool,
) -> Option<CacheReason> {
    if !session {
        Some(CacheReason::NoSession)
    } else if poisoned {
        Some(CacheReason::Poisoned)
    } else if !pressure_normal {
        Some(CacheReason::Pressure)
    } else {
        None
    }
}

pub(super) fn prefix_reason(prefix: usize, had_prefix: bool, empty: bool) -> CacheReason {
    if prefix > 0 {
        CacheReason::PrefixHit
    } else if had_prefix {
        CacheReason::RewindFailed
    } else if empty {
        CacheReason::Cold
    } else {
        CacheReason::PrefixMiss
    }
}

pub(super) fn capacity_reason(allocated: u32, required: u32) -> CacheReason {
    if required > allocated {
        CacheReason::Growth
    } else {
        CacheReason::Capacity
    }
}

#[derive(Default)]
pub(super) struct Metrics {
    pub reasons: Vec<CacheReason>,
    pub sections: Sections,
    pub required: u32,
    pub allocated: u32,
    pub prompt: usize,
    pub cached: usize,
    pub processed: usize,
    pub ttft: Option<Duration>,
}

pub(super) struct BridgeClock {
    started: Instant,
    pub first_text: Option<Duration>,
}

impl BridgeClock {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            first_text: None,
        }
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn emitted(&mut self, text: &str) {
        if !text.trim().is_empty() && self.first_text.is_none() {
            self.first_text = Some(self.started.elapsed());
        }
    }
}

impl Metrics {
    pub fn line(&self, first_text: Option<Duration>) -> String {
        let ms = |d: Option<Duration>| {
            d.map(|v| v.as_millis().to_string())
                .unwrap_or_else(|| "none".into())
        };
        let reasons = self
            .reasons
            .iter()
            .map(|r| r.label())
            .collect::<Vec<_>>()
            .join(",");
        let s = self.sections;
        format!(
            "ttft_ms={} first_text_ms={} cache_hit={} prompt_tokens={} cached_tokens={} processed_tokens={} required_ctx_tokens={} allocated_ctx_tokens={} history_target_ctx_tokens={} reasons={} instructions_count={} instructions_bytes={} tools_count={} tools_bytes={} summary_count={} summary_bytes={} recent_count={} recent_bytes={} tool_messages_count={} tool_messages_bytes={} facts_count={} facts_bytes={}",
            ms(self.ttft), ms(first_text), self.cached > 0, self.prompt, self.cached, self.processed,
            self.required, self.allocated, s.history_target_ctx_tokens, reasons,
            s.instructions.count, s.instructions.bytes, s.tools.count, s.tools.bytes,
            s.summary.count, s.summary.bytes, s.recent.count, s.recent.bytes,
            s.tool_messages.count, s.tool_messages.bytes, s.facts.count, s.facts.bytes,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_labels_and_units_without_content() {
        let metrics = Metrics {
            reasons: vec![
                CacheReason::Pressure,
                CacheReason::Capacity,
                CacheReason::Retry,
            ],
            prompt: 8192,
            cached: 4096,
            processed: 4096,
            required: 8448,
            allocated: 8704,
            ..Metrics::default()
        };
        let line = metrics.line(None);
        assert!(line.contains("first_text_ms=none"));
        assert!(line.contains("cache_hit=true"));
        assert!(line.contains("reasons=pressure,capacity,retry"));
        assert!(line.contains("allocated_ctx_tokens=8704"));
        assert!(!line.contains('\n'));
    }

    #[test]
    fn bridge_ignores_empty_and_tool_only_output() {
        let mut clock = BridgeClock::new();
        clock.emitted("");
        clock.emitted(" \n\t");
        assert!(clock.first_text.is_none());
        clock.emitted("synthetic");
        let first = clock.first_text;
        clock.emitted("next");
        assert!(first.is_some());
        assert_eq!(clock.first_text, first);
    }

    #[test]
    fn cache_decisions_have_closed_labels() {
        assert_eq!(
            admission_reason(false, false, true).unwrap().label(),
            "no_session"
        );
        assert_eq!(
            admission_reason(true, true, true).unwrap().label(),
            "poisoned"
        );
        assert_eq!(
            admission_reason(true, false, false).unwrap().label(),
            "pressure"
        );
        assert!(admission_reason(true, false, true).is_none());
        assert_eq!(prefix_reason(12, true, false).label(), "prefix_hit");
        assert_eq!(prefix_reason(0, true, false).label(), "rewind_failed");
        assert_eq!(prefix_reason(0, false, true).label(), "cold");
        assert_eq!(prefix_reason(0, false, false).label(), "prefix_miss");
        assert_eq!(capacity_reason(4096, 8192).label(), "growth");
        assert_eq!(capacity_reason(8192, 4096).label(), "capacity");
    }

    #[test]
    fn cold_has_no_hit() {
        let m = Metrics {
            reasons: vec![CacheReason::Cold, CacheReason::PrefixMiss],
            ..Metrics::default()
        };
        assert!(m.line(None).contains("cache_hit=false"));
    }
}
