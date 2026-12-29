use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use tokio::sync::oneshot;

struct ConvCancel {
    started_at: i64,
    activity: Option<serde_json::Value>,
    cancelled: bool,
    tx: Option<oneshot::Sender<()>>,
}

pub struct AiCancellationState {
    convs: Mutex<HashMap<String, ConvCancel>>,
}

// @story foundation:UserStory_1796701884929
// @ac foundation:AcceptanceCriterion_1796701856234
impl AiCancellationState {
    pub fn new() -> Self {
        Self {
            convs: Mutex::new(HashMap::new()),
        }
    }

    /// Call at the start of a new AI execution for a conversation. Resets the cancelled flag
    /// and returns a receiver that resolves immediately when `cancel()` is called.
    pub fn begin(&self, conv_id: &str) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let mut map = self.convs.lock().unwrap();
        // Replay preparation may hand its live slot over to the engine.
        let started_at = map.get(conv_id)
            .filter(|turn| turn.tx.as_ref().is_some_and(|tx| !tx.is_closed()))
            .map_or_else(|| chrono::Utc::now().timestamp_millis(), |turn| turn.started_at);
        if let Some(old) = map.get_mut(conv_id) {
            old.cancelled = true;
            if let Some(old_tx) = old.tx.take() {
                let _ = old_tx.send(());
            }
        }
        map.insert(
            conv_id.to_string(),
            ConvCancel {
                started_at,
                activity: None,
                cancelled: false,
                tx: Some(tx),
            },
        );
        rx
    }

    pub fn cancel(&self, conv_id: &str) {
        let mut map = self.convs.lock().unwrap();
        if let Some(c) = map.get_mut(conv_id) {
            c.cancelled = true;
            if let Some(tx) = c.tx.take() {
                let _ = tx.send(());
            }
        }
    }

    pub fn has_running_turn(&self, conv_id: &str) -> bool {
        self.convs.lock().unwrap().get(conv_id)
            .and_then(|state| state.tx.as_ref())
            .is_some_and(|sender| !sender.is_closed())
    }

    pub fn is_cancelled(&self, conv_id: &str) -> bool {
        self.convs
            .lock()
            .unwrap()
            .get(conv_id)
            .map_or(false, |c| c.cancelled)
    }
}

/// Tracks which conversations are currently being processed by process_conversation_queue.
/// Prevents concurrent processing loops for the same conversation.
pub struct ConversationProcessingState {
    active: Mutex<HashSet<String>>,
}

impl ConversationProcessingState {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(HashSet::new()),
        }
    }

    /// Mark conversation as active. Returns true if it was idle (caller should start processing).
    pub fn try_acquire(&self, conv_id: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(conv_id.to_string())
    }

    /// Release the active slot for this conversation.
    pub fn release(&self, conv_id: &str) {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(conv_id);
    }

    pub fn is_active(&self, conv_id: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(conv_id)
    }

    // @story foundation:UserStory_1780070472153
    // @ac foundation:AcceptanceCriterion_1798507219817
    // Direct sends, edits and startup recovery run outside the background queue.
    pub(super) fn is_processing(&self, turns: &AiCancellationState, id: &str) -> bool {
        self.is_active(id) || turns.has_running_turn(id)
    }

    // @ac foundation:AcceptanceCriterion_1798507219953
    // A queued initialization (e.g. another view mounted) must not replay a
    // user's Stop. A new explicit turn resets this flag in begin().
    pub(super) fn can_recover(&self, turns: &AiCancellationState, id: &str) -> bool {
        !self.is_processing(turns, id) && !turns.is_cancelled(id)
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;

    #[test]
    fn reopening_recognizes_a_direct_turn_outside_the_queue_and_its_end() {
        let queue = ConversationProcessingState::new();
        let turns = AiCancellationState::new();
        let rx = turns.begin("chat:a");
        assert!(!queue.is_active("chat:a"));
        assert!(queue.is_processing(&turns, "chat:a"));
        assert!(!queue.is_processing(&turns, "chat:b"));
        drop(rx);
        assert!(!queue.is_processing(&turns, "chat:a"));
        assert!(queue.try_acquire("chat:a"));
        assert!(queue.is_processing(&turns, "chat:a"));
        queue.release("chat:a");
        assert!(!queue.is_processing(&turns, "chat:a"));
    }

    #[test]
    fn reopening_never_restarts_a_live_or_explicitly_stopped_turn() {
        let queue = ConversationProcessingState::new();
        let turns = AiCancellationState::new();
        let mut rx = turns.begin("chat:a");
        assert!(!queue.can_recover(&turns, "chat:a"));
        turns.cancel("chat:a");
        assert!(rx.try_recv().is_ok());
        assert!(!queue.is_processing(&turns, "chat:a"));
        assert!(!queue.can_recover(&turns, "chat:a"));
        assert!(queue.can_recover(&turns, "chat:b"));
        let next = turns.begin("chat:a");
        assert!(queue.is_processing(&turns, "chat:a"));
        drop(next);
        assert!(queue.can_recover(&turns, "chat:a"));
        assert!(!ConversationProcessingState::new().is_processing(&AiCancellationState::new(), "chat:a"));
    }
}

impl AiCancellationState {
    // @ac foundation:AcceptanceCriterion_1780782291170
    // Store only the sanitized event, on the live cancellation slot. No content
    // is added to history, and a finished/cancelled attempt cannot be revived.
    pub(super) fn activity(
        &self,
        id: &str,
        phase: &str,
        status: &str,
        reason: Option<&str>,
        avatar: Option<&str>,
    ) -> Option<serde_json::Value> {
        self.publish(id, phase, status, avatar, reason, None)
    }

    // @ac foundation:AcceptanceCriterion_1798553558110
    pub(super) fn generation(
        &self,
        id: &str,
        avatar: &str,
        intent: Option<super::step_intent::Purpose>,
    ) -> Option<serde_json::Value> {
        self.publish(id, "llm", "Waiting for response...", Some(avatar), None, intent)
    }

    fn publish(
        &self,
        id: &str,
        phase: &str,
        status: &str,
        avatar: Option<&str>,
        reason: Option<&str>,
        intent: Option<super::step_intent::Purpose>,
    ) -> Option<serde_json::Value> {
        let caption = reason.and_then(|text| super::step_intent::action(status, text));
        let mut map = self.convs.lock().unwrap();
        let turn = map.get_mut(id)?;
        if turn.tx.as_ref()?.is_closed() {
            return None;
        }
        let payload = serde_json::json!({
            "conversationId":id, "phase":phase, "status":status, "avatarPhase":avatar,
            "startedAt":turn.started_at, "actionLabel":caption, "intent":intent,
        });
        turn.activity = Some(payload.clone());
        Some(payload)
    }

    pub(super) fn current_activity(&self, id: &str) -> Option<serde_json::Value> {
        let map = self.convs.lock().unwrap();
        let turn = map.get(id)?;
        if turn.tx.as_ref()?.is_closed() {
            return None;
        }
        turn.activity.clone()
    }
}

#[cfg(test)]
mod caption_tests {
    use super::super::tool_execution::safe_action_label;
    use super::*;
    // @ac foundation:AcceptanceCriterion_1780782291101
    #[test]
    fn caption_never_discloses_payload_and_preserves_intent() {
        for (reason, label) in [
            ("Buscar projeto v22", "Buscando o projeto V22"),
            ("Detalhar projeto V22", "Detalhando o projeto V22"),
            (
                "Ler objetivos do projeto V22",
                "Lendo os objetivos do projeto V22",
            ),
            (
                "Inspecionar arquivo de planejamento V22",
                "Inspecionando o arquivo de planejamento V22",
            ),
            (
                "Delegar organização das entregas V22",
                "Delegando a organização das entregas V22",
            ),
        ] {
            assert_eq!(safe_action_label(reason).as_deref(), Some(label));
        }
        for bad in [
            "",
            "describe_individual",
            "Ler cpf 1234",
            "Ler Maria Silva",
            "Usuário nome@exemplo.org",
            "Buscar foundation:ThisUser",
            "Ver conteúdo\nprivado",
            "Ler /arquivo/real",
            "Ver uma frase longa com muitas palavras demais",
        ] {
            assert_eq!(safe_action_label(bad), None);
        }
    }

    // @ac foundation:AcceptanceCriterion_1780782291170
    #[test]
    fn caption_recovery_is_scoped_to_the_active_execution() {
        let state = AiCancellationState::new();
        let first = state.begin("x");
        let a = state
            .activity(
                "x",
                "llm",
                "Waiting for response...",
                None,
                Some("thinking"),
            )
            .unwrap();
        let b = state
            .activity("x", "tool", "search", Some("Buscar projeto V22"), None)
            .unwrap();
        assert_eq!(a["startedAt"], b["startedAt"]);
        assert_eq!(b["actionLabel"], "Buscando o projeto V22");
        assert_eq!(state.current_activity("x"), Some(b));
        assert_eq!(state.current_activity("y"), None);
        state.cancel("x");
        assert_eq!(state.current_activity("x"), None);
        assert!(state.activity("x", "tool", "search", None, None).is_none());
        drop(first);
        let next = state.begin("x");
        assert_eq!(state.current_activity("x"), None);
        state
            .activity("x", "tool", "search", Some("Ver Maria Silva"), None)
            .unwrap();
        assert!(!state
            .current_activity("x")
            .unwrap()
            .to_string()
            .contains("Maria"));
        drop(next);
        assert_eq!(state.current_activity("x"), None);
    }
}
