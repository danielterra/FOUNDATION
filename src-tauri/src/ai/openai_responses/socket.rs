//! One Responses socket per live model loop. The local ledger remains
//! authoritative. Only full, terminal responses can advance the cursor.
// @story foundation:UserStory_1798665132487
use super::{
    GenerateResponse, OpenAIResponsesProvider, ResponseStreamAccumulator, StreamEvent, ToolCall,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, time::timeout};
use tokio_websockets::{ClientBuilder, MaybeTlsStream, Message, WebSocketStream};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Hash = [u8; 32];
const ENDPOINT: &str = "wss://api.openai.com/v1/responses";

fn hash(value: impl serde::Serialize) -> Hash {
    Sha256::digest(serde_json::to_vec(&value).expect("serializable Responses input")).into()
}

fn envelope(full: &Value) -> Hash {
    hash(
        full.as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k != "input")
            .collect::<Vec<_>>(),
    )
}

struct Cursor {
    id: String,
    header: Hash,
    len: usize,
    prefix: Hash,
    text: String,
    calls: Vec<ToolCall>,
    omit_temperature: bool,
}

impl Cursor {
    fn new(full: &Value, id: String, output: &GenerateResponse) -> Self {
        Self {
            id,
            header: envelope(full),
            len: full["input"].as_array().unwrap().len(),
            prefix: hash(&full["input"]),
            text: output.content.clone(),
            calls: output.tool_calls.clone(),
            omit_temperature: false,
        }
    }

    // The provider already has its own assistant items, including opaque
    // reasoning. Remove them from the suffix only on a complete match.
    fn suffix<'a>(&self, full: &'a Value) -> Option<&'a [Value]> {
        let input = full["input"].as_array()?;
        if self.calls.is_empty()
            || self.header != envelope(full)
            || self.prefix != hash(input.get(..self.len)?)
        {
            return None;
        }
        let mut items = input.get(self.len..)?;
        if !self.text.is_empty() {
            let first = items.first()?;
            if first["role"] != "assistant" || first["content"] != self.text {
                return None;
            }
            items = &items[1..];
        }
        for call in &self.calls {
            while items.first()?["type"] == "reasoning" {
                items = &items[1..];
            }
            let sent = items.first()?;
            if sent["type"] != "function_call"
                || sent["call_id"] != call.id
                || sent["name"] != call.name
                || serde_json::from_str::<Value>(sent["arguments"].as_str()?).ok()? != call.input
            {
                return None;
            }
            items = &items[1..];
        }
        // Require a bijection. A changed/partial group starts a fresh request.
        if items.len() != self.calls.len()
            || !self.calls.iter().all(|call| {
                items.iter().any(|v| {
                    v["type"] == "function_call_output"
                        && v["call_id"] == call.id
                        && !v["output"].is_null()
                })
            })
        {
            return None;
        }
        Some(items)
    }
}

fn wire(full: &Value, previous: Option<&Cursor>) -> Value {
    // A loop owns a dedicated socket and uses its implicit default stream.
    let mut msg = json!({"type":"response.create"});
    for (key, value) in full.as_object().unwrap() {
        if !matches!(key.as_str(), "stream" | "background" | "input") {
            msg[key] = value.clone();
        }
    }
    if let Some((id, items)) = previous.and_then(|c| Some((&c.id, c.suffix(full)?))) {
        msg["previous_response_id"] = json!(id);
        msg["input"] = json!(items);
    } else {
        msg["input"] = full["input"].clone();
    }
    msg
}

#[derive(Default)]
enum State {
    #[default]
    Off,
    Ready,
    Connected(Box<(Socket, Cursor)>),
    Http,
}

#[derive(Default)]
pub(super) struct Session {
    state: Mutex<State>,
    #[cfg(test)]
    pub(super) test_url: Option<String>,
    #[cfg(test)]
    pub(super) test_http: Option<String>,
}

impl Session {
    fn put(&self, next: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = next;
    }
    pub(super) fn enter(&self) -> Scope<'_> {
        self.put(State::Ready);
        Scope(self)
    }
    pub(super) fn reset(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*state, State::Connected(_)) {
            *state = State::Ready;
        }
    }

    // Taking ownership before the await ensures cancellation drops the
    // socket (and its previous_response_id) instead of reusing a half-turn.
    pub(super) async fn attempt(
        &self,
        provider: &OpenAIResponsesProvider,
        full: &Value,
        on_text: &mut impl FnMut(&str),
    ) -> Result<Option<GenerateResponse>, String> {
        let prior = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match &*state {
                State::Off | State::Http => return Ok(None),
                _ => std::mem::take(&mut *state),
            }
        };
        if full["input"].as_array().is_some_and(|xs| {
            xs.iter().any(|v| {
                v["type"] == "function_call_output" && super::unconfirmed_output(&v["output"])
            })
        }) {
            // An interrupted effect must follow the existing local recovery path.
            self.put(State::Http);
            return Ok(None);
        }
        #[cfg(test)]
        let endpoint = self.test_url.as_deref().unwrap_or(ENDPOINT);
        #[cfg(not(test))]
        let endpoint = ENDPOINT;

        let exchange = exchange(provider, full, prior, endpoint, on_text);
        let result = if let Some(limit) = provider.deadline {
            timeout(limit, exchange)
                .await
                .map_err(|_| "OpenAI Responses WebSocket deadline exceeded")?
        } else {
            exchange.await
        };
        match result {
            Ok((response, next)) => {
                self.put(next);
                Ok(Some(response))
            }
            Err(Failure::Fallback(reason)) => {
                self.put(State::Http);
                crate::commands::log_backend(
                    "info",
                    &format!("[OPENAI RESPONSES] transport=http fallback={reason}"),
                );
                Ok(None)
            }
            Err(Failure::Stop(error)) => Err(error),
        }
    }
}

pub(crate) struct Scope<'a>(&'a Session);
impl Drop for Scope<'_> {
    fn drop(&mut self) {
        self.0.put(State::Off);
    }
}

#[derive(Debug)]
enum Failure {
    // No provider output released. Return the intact local request to HTTP once.
    Fallback(&'static str),
    Stop(String),
}

async fn connect(url: &str, token: &str) -> Option<Socket> {
    let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    value.set_sensitive(true);
    let client = ClientBuilder::new()
        .uri(url)
        .ok()?
        .add_header(reqwest::header::AUTHORIZATION, value)
        .ok()?;
    let (socket, _) = timeout(Duration::from_secs(10), client.connect())
        .await
        .ok()?
        .ok()?;
    Some(socket)
}

// @ac foundation:AcceptanceCriterion_1798665136884
async fn exchange(
    provider: &OpenAIResponsesProvider,
    full: &Value,
    prior: State,
    endpoint: &str,
    on_text: &mut impl FnMut(&str),
) -> Result<(GenerateResponse, State), Failure> {
    let started = Instant::now();
    let mut msg = wire(
        full,
        match &prior {
            State::Connected(saved) => Some(&saved.1),
            _ => None,
        },
    );
    let delta = msg.get("previous_response_id").is_some();
    let omit_temperature = matches!(&prior, State::Connected(saved) if saved.1.omit_temperature);
    let mut stream = match prior {
        State::Connected(saved) if delta => saved.0,
        _ => connect(endpoint, &provider.bearer_token)
            .await
            .ok_or(Failure::Fallback("upgrade"))?,
    };
    let mut retried_temperature = omit_temperature && delta;
    if retried_temperature {
        msg.as_object_mut().unwrap().remove("temperature");
    }
    let mut issued_id: Option<String> = None;
    let mut total_bytes = 0;
    let mut acc = ResponseStreamAccumulator::default();
    let mut started_output = false;
    let lost = |started| {
        if started {
            Failure::Stop("OpenAI Responses WebSocket interrupted after output".into())
        } else {
            Failure::Fallback("connection_lost")
        }
    };
    'send: loop {
        let data = msg.to_string();
        total_bytes += data.len();
        stream
            .send(Message::text(data))
            .await
            .map_err(|_| lost(false))?;
        while let Some(frame) = stream.next().await {
            let frame = frame.map_err(|_| lost(started_output))?;
            if frame.is_close() {
                return Err(lost(started_output));
            }
            if frame.is_ping() || frame.is_pong() {
                continue;
            }
            let event: Value = serde_json::from_slice(frame.as_payload())
                .map_err(|_| Failure::Stop("Invalid OpenAI WebSocket event".into()))?;
            if event.get("stream_id").and_then(Value::as_str).is_some() {
                return Err(Failure::Stop("Unexpected Responses stream ID".into()));
            }
            let kind = event["type"].as_str().unwrap_or("");
            if kind == "response.created" {
                issued_id = event["response"]["id"].as_str().map(str::to_owned);
            }
            if kind == "response.incomplete" {
                return Err(Failure::Stop(
                    "OpenAI response incomplete. No tools dispatched.".into(),
                ));
            }
            if !started_output && matches!(kind, "error" | "response.failed") {
                let error = event
                    .pointer("/response/error")
                    .or_else(|| event.get("error"))
                    .unwrap_or(&event);
                let code = error["code"].as_str().unwrap_or_default();
                match code {
                    "previous_response_not_found" | "previous_response_id_not_found" if delta => {
                        return Err(Failure::Fallback("missing_previous"))
                    }
                    "websocket_connection_limit_reached" | "websocket_connection_expired" => {
                        return Err(Failure::Fallback("connection_expired"))
                    }
                    _ => {}
                }
                if !retried_temperature
                    && msg.get("temperature").is_some()
                    && ((error["param"] == "temperature" && code == "unsupported_parameter")
                        || OpenAIResponsesProvider::retry_body_without_unsupported_temperature(
                            &msg,
                            reqwest::StatusCode::BAD_REQUEST,
                            &error.to_string(),
                        )
                        .is_some())
                {
                    msg.as_object_mut().unwrap().remove("temperature");
                    retried_temperature = true;
                    continue 'send;
                }
            }
            match OpenAIResponsesProvider::classify_stream_event(&event).map_err(Failure::Stop)? {
                StreamEvent::TextDelta(delta) => {
                    started_output = true;
                    acc.text.push_str(&delta);
                    on_text(&delta);
                }
                StreamEvent::Ignored => {
                    started_output |= kind.starts_with("response.output_")
                        || kind.starts_with("response.function_call");
                }
                StreamEvent::Completed(completed) => {
                    if completed
                        .get("status")
                        .is_some_and(|status| status != "completed")
                    {
                        return Err(Failure::Stop("Nonterminal OpenAI response".into()));
                    }
                    let id = completed["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    // A second terminal frame can remain buffered when the
                    // transport is reused. It must never dispatch a stale tool.
                    if (delta && completed["id"] == msg["previous_response_id"])
                        || (issued_id.is_some() && id != issued_id)
                        || completed["output"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|call| call["type"] == "function_call")
                            .any(|call| {
                                full["input"].as_array().unwrap().iter().any(|v| {
                                    v["type"] == "function_call" && v["call_id"] == call["call_id"]
                                })
                            })
                    {
                        return Err(Failure::Stop(
                            "Stale Responses terminal or reused call ID".into(),
                        ));
                    }
                    acc.completed = Some(completed);
                    let (response, _) = acc.finish(&provider.replay).map_err(Failure::Stop)?;
                    let next = match id {
                        Some(id) if !response.tool_calls.is_empty() => {
                            let mut cursor = Cursor::new(full, id, &response);
                            cursor.omit_temperature = retried_temperature;
                            State::Connected(Box::new((stream, cursor)))
                        }
                        _ => State::Ready,
                    };
                    let bytes = full.to_string().len();
                    crate::commands::log_backend("debug",&format!(
                        "[OPENAI RESPONSES] transport=websocket incremental={delta} json_bytes={total_bytes} full_json_bytes={bytes} elapsed_ms={}",
                        started.elapsed().as_millis()));
                    return Ok((response, next));
                }
            }
        }
        return Err(lost(started_output));
    }
}

#[cfg(test)]
mod tests;
