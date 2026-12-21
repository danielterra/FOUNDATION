//! Aggregate attempts only. No identifiers or content enter this collector.
// @story foundation:UserStory_1796129943147
// @ac foundation:AcceptanceCriterion_1796129963314
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) enum Stage {
    PersistenceAttempt,
    Persisted,
    PersistenceFailed,
    ReceiptProofPassed,
    ReceiptProofFailed,
    PromotionSucceeded,
    PromotionDeferred,
    TransformSucceeded,
    TransformDeferred,
    HookEntered,
    HookAccountFailed,
    HookPreparationFailed,
    HookPersistenceFailed,
    HookCompleted,
    HookItemPersisted,
}

const STAGES: usize = 15;

#[derive(Default)]
struct Window {
    started_at: Option<i64>,
    counts: [u64; STAGES],
}

impl Window {
    fn record(&mut self, minute: i64, stage: Stage) -> bool {
        let start_timer = self.started_at.is_none();
        self.started_at.get_or_insert(minute);
        self.counts[stage as usize] = self.counts[stage as usize].saturating_add(1);
        start_timer
    }

    fn take(&mut self) -> Option<(i64, [u64; STAGES])> {
        self.started_at.take().map(|minute| {
            let counts = std::mem::replace(&mut self.counts, [0; STAGES]);
            (minute, counts)
        })
    }
}

fn window() -> &'static Mutex<Window> {
    static WINDOW: OnceLock<Mutex<Window>> = OnceLock::new();
    WINDOW.get_or_init(|| Mutex::new(Window::default()))
}

fn flush() {
    let previous = window()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some((minute, counts)) = previous {
        crate::diagnostics::log_backend(
            "info",
            &format!(
                "[whatsapp] capture first_event_minute_utc={} persistence_attempt={} persisted={} persistence_failed={} receipt_proof_passed={} receipt_proof_failed={} promotion_succeeded={} promotion_deferred={} transform_succeeded={} transform_deferred={} hook_calls_started={} hook_calls_account_failed={} hook_calls_preparation_failed={} hook_calls_persistence_failed={} hook_calls_completed={} hook_items_staged_ok={}",
                minute * 60,
                counts[0],
                counts[1],
                counts[2],
                counts[3],
                counts[4],
                counts[5],
                counts[6],
                counts[7],
                counts[8], counts[9], counts[10], counts[11], counts[12], counts[13], counts[14]
            ),
        );
    }
}

fn schedule_flush(delay: Duration, action: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("whatsapp-capture-metrics".into())
        .spawn(move || {
            std::thread::sleep(delay);
            action();
        })
        .map(|_| ())
}

pub(crate) fn record(stage: Stage) {
    let minute = chrono::Utc::now().timestamp().div_euclid(60);
    let start_timer = window()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .record(minute, stage);
    if start_timer {
        // One short-lived timer per active window, including a single event.
        if schedule_flush(Duration::from_secs(60), flush).is_err() {
            flush();
        }
    }
}

#[cfg(test)]
pub(crate) fn counts_for_test() -> [u64; STAGES] {
    window()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .counts
}

#[cfg(test)]
mod tests {
    use super::{schedule_flush, Stage, Window};
    use std::time::Duration;

    #[test]
    fn timer_flushes_without_another_record() {
        let mut window = Window::default();
        assert!(window.record(1, Stage::PersistenceAttempt));
        let (sender, receiver) = std::sync::mpsc::channel();
        schedule_flush(Duration::from_millis(5), move || {
            sender.send(window.take().unwrap().1).unwrap();
        })
        .unwrap();
        let counts = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(counts[Stage::PersistenceAttempt as usize], 1);
    }

    #[test]
    fn aggregates_attempts_and_flushes_without_another_event() {
        let mut window = Window::default();
        assert!(window.record(1, Stage::PersistenceAttempt));
        assert!(!window.record(1, Stage::PersistenceAttempt));
        window.record(1, Stage::Persisted);
        window.record(1, Stage::PersistenceFailed);
        window.record(1, Stage::PromotionDeferred);
        let (minute, counts) = window.take().unwrap();
        assert_eq!(minute, 1);
        assert_eq!(counts[Stage::PersistenceAttempt as usize], 2);
        assert_eq!(counts[Stage::Persisted as usize], 1);
        assert_eq!(counts[Stage::PersistenceFailed as usize], 1);
        assert_eq!(counts[Stage::PromotionDeferred as usize], 1);
        assert!(window.take().is_none());
        assert!(window.record(2, Stage::TransformSucceeded));
    }

    #[test]
    fn aggregates_hook_outcomes_separately() {
        let mut window = Window::default();
        for stage in [Stage::HookEntered, Stage::HookEntered, Stage::HookAccountFailed,
            Stage::HookPreparationFailed, Stage::HookPersistenceFailed, Stage::HookCompleted,
            Stage::HookItemPersisted, Stage::HookItemPersisted] {
            window.record(1, stage);
        }
        let (_, counts) = window.take().unwrap();
        assert_eq!(&counts[9..14], &[2, 1, 1, 1, 1]);
        assert_eq!(counts[14], 2);
    }
}
