use std::sync::{Arc, Mutex, Weak};
use wacore::protocol::nack::NackReason;
use wacore::protocol::retry::RetryReason;
use crate::client::Client;
use crate::types::message::MessageInfo;

#[derive(Default)]
struct State {
    closed: bool,
    failed: bool,
    pending_commits: usize,
    ack_requested: bool,
    nack_requested: Option<(NackReason, Option<i32>)>,
    retry_requested: Option<RetryReason>,
    sent: bool,
}

pub(crate) struct StanzaAckGate {
    state: Mutex<State>,
    client: Weak<Client>,
    info: Arc<MessageInfo>,
    status_node: Option<Arc<wacore_binary::OwnedNodeRef>>,
}

impl StanzaAckGate {
    #[cfg(test)]
    pub(super) fn new(client: &Arc<Client>, info: &Arc<MessageInfo>) -> Arc<Self> {
        Self::new_with_status(client, info, None)
    }

    pub(super) fn new_with_status(client: &Arc<Client>, info: &Arc<MessageInfo>, status_node: Option<Arc<wacore_binary::OwnedNodeRef>>) -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(State::default()), client: Arc::downgrade(client), info: info.clone(), status_node })
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        let action = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            f(&mut state);
            if state.closed && !state.failed && !state.sent && state.pending_commits == 0 {
                if let Some(retry) = state.retry_requested.take() {
                    state.sent = true;
                    Some(Action::Retry(retry))
                } else if let Some(nack) = state.nack_requested.take() {
                    state.sent = true;
                    Some(Action::Nack(nack))
                } else if state.ack_requested {
                    state.sent = true;
                    Some(Action::Ack)
                } else { None }
            } else { None }
        };
        if let (Some(client), Some(action)) = (self.client.upgrade(), action) {
            match action {
                Action::Ack => {
                    client.ack_received_message(&self.info);
                    if let Some(node) = self.status_node.clone() {
                        let worker = Arc::clone(&client);
                        client.outbound_flush.spawn(&*client.runtime, async move {
                            worker.spawn_node_transport_ack(node.get()).await;
                        });
                    }
                },
                Action::Nack((reason, failure)) => client.spawn_nack(&self.info, reason, failure),
                Action::Retry(reason) => {
                    if self.status_node.is_some() { client.spawn_decrypt_retry_without_ack(&self.info, reason); }
                    else { client.spawn_decrypt_retry(&self.info, reason); }
                },
            }
        }
    }

    pub(super) fn begin_commit(&self) { self.update(|state| state.pending_commits += 1); }
    pub(super) fn commit(&self) { self.update(|state| { state.pending_commits = state.pending_commits.saturating_sub(1); state.ack_requested = true; }); }
    pub(super) fn request_ack(&self) { self.update(|state| state.ack_requested = true); }
    pub(super) fn request_nack(&self, reason: NackReason, failure: Option<i32>) { self.update(|state| { if self.status_node.is_some() { state.failed = true; } else { state.nack_requested.get_or_insert((reason, failure)); } }); }
    pub(super) fn request_retry(&self, reason: RetryReason) { self.update(|state| { state.retry_requested.get_or_insert(reason); }); }
    pub(super) fn fail(&self) { self.update(|state| state.failed = true); }
    pub(super) fn fail_with_unacknowledged_retry(&self) {
        let reason = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.failed = true;
            state.retry_requested.take().unwrap_or(RetryReason::UnknownError)
        };
        if let Some(client) = self.client.upgrade() { client.spawn_decrypt_retry_without_ack(&self.info, reason); }
    }
    pub(super) fn close(&self) { self.update(|state| state.closed = true); }
}

enum Action { Ack, Nack((NackReason, Option<i32>)), Retry(RetryReason) }

pub(super) struct StanzaAckScope(pub Arc<StanzaAckGate>, bool);

impl StanzaAckScope {
    pub(super) fn new(gate: Arc<StanzaAckGate>) -> Self { Self(gate, false) }
    pub(super) fn finish(mut self) { self.1 = true; self.0.close(); }
}

impl Drop for StanzaAckScope {
    fn drop(&mut self) { if !self.1 { self.0.fail(); } }
}
