use super::*;

fn input() -> Value {
    json!({"model":"gpt-6-luna","store":false,"stream":true,"instructions":"Synthetic task",
        "reasoning":{"effort":"high"},"tools":[{"type":"function","name":"lookup"}],
        "input":[{"role":"user","content":"abc".repeat(300)}]})
}

fn previous(first: &Value) -> Cursor {
    let r = OpenAIResponsesProvider::parse_completed(&json!({
        "output":[{"type":"function_call","call_id":"call1","name":"lookup","arguments":"{\"x\":2}"}]
    })).unwrap();
    Cursor::new(first, "resp_a".into(), &r)
}

fn next(first: &Value) -> Value {
    let mut body = first.clone();
    body["input"].as_array_mut().unwrap().extend([
        json!({"type":"function_call","call_id":"call1","name":"lookup","arguments":"{\"x\": 2}"}),
        json!({"type":"function_call_output","call_id":"call1","output":"blue"}),
    ]);
    body
}

// @ac foundation:AcceptanceCriterion_1798665136878
#[test]
fn send_only_verified_suffix_with_unchanged_policy() {
    let first = input();
    let sent = wire(&first, None);
    assert_eq!(sent["type"], "response.create");
    assert!(sent.get("stream").is_none());
    assert!(sent.get("stream_id").is_none());
    let cursor = previous(&first);
    let full = next(&first);
    let delta = wire(&full, Some(&cursor));
    assert_eq!(delta["previous_response_id"], "resp_a");
    assert_eq!(delta["input"], json!([full["input"][2]]));
    for k in ["instructions", "tools", "model", "reasoning", "store"] {
        assert_eq!(delta[k], first[k]);
    }
    assert!(delta.to_string().len() < full.to_string().len());
}

#[test]
fn no_continuation_on_branch_policy_or_pair_change() {
    let first = input();
    let cursor = previous(&first);
    for (path, value) in [
        ("/instructions", "other"),
        ("/tools/0/name", "other"),
        ("/input/0/content", "edited"),
        ("/input/1/arguments", "{}"),
        ("/input/1/name", "other"),
        ("/input/2/call_id", "wrong"),
    ] {
        let mut body = next(&first);
        *body.pointer_mut(path).unwrap() = json!(value);
        let sent = wire(&body, Some(&cursor));
        assert!(sent.get("previous_response_id").is_none(), "{path}");
        assert_eq!(sent["input"], body["input"]);
    }
}

use crate::ai::{
    providers::{ContentBlock, ToolDefinition},
    AiProvider, ChatMessage, GenerateRequest,
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_websockets::ServerBuilder;

fn fixture_request() -> GenerateRequest {
    GenerateRequest {
        messages: vec![ChatMessage::text("user", "alpha".repeat(400))],
        max_tokens: Some(512),
        temperature: None,
        system: Some("Synthetic test".into()),
        blackboard_context: None,
        tools: Some(
            ["lookup", "scale"]
                .map(|name| ToolDefinition {
                    name: name.into(),
                    description: "Synthetic function".into(),
                    input_schema: json!({"type":"object"}),
                })
                .into(),
        ),
        supports_web_tools: false,
        thinking: None,
        tool_choice: None,
    }
}
fn tool(id: &str, name: &str) -> Value {
    json!({"type":"response.completed","response":{"status":"completed","id":id,
        "output":[{"type":"reasoning","id":format!("r_{id}"),"encrypted_content":"opaque"},
                  {"type":"function_call","name":name,"arguments":"{}","call_id":format!("call_{id}")}]}})
}
fn reply(req: &mut GenerateRequest, answer: &GenerateResponse, value: &str) {
    let c = &answer.tool_calls[0];
    req.messages.push(ChatMessage::with_blocks(
        "assistant",
        vec![ContentBlock::ToolUse {
            id: c.id.clone(),
            name: c.name.clone(),
            input: c.input.clone(),
        }],
    ));
    req.messages.push(ChatMessage::with_blocks(
        "user",
        vec![ContentBlock::ToolResult {
            tool_use_id: c.id.clone(),
            content: json!(value),
            is_error: Some(false),
        }],
    ));
}

async fn server(script: Vec<Vec<Value>>) -> (AiProvider, JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/v1/responses", listener.local_addr().unwrap());
    let mut p = OpenAIResponsesProvider::new("test-only".into(), "gpt-6-luna".into(), 3)
        .with_effort(Some("high".into()));
    p.socket.test_url = Some(url);
    let server = tokio::spawn(async move {
        let (conn, _) = listener.accept().await.unwrap();
        let (handshake, mut stream) = ServerBuilder::new().accept(conn).await.unwrap();
        assert_eq!(handshake.headers()["authorization"], "Bearer test-only");
        let mut events = vec![];
        for responses in script {
            let request = stream.next().await.unwrap().unwrap();
            events.push(serde_json::from_str(request.as_text().unwrap()).unwrap());
            for event in responses {
                stream.send(Message::text(event.to_string())).await.unwrap();
            }
        }
        events
    });
    (AiProvider::OpenAIResponses(p), server)
}

fn get(p: &AiProvider) -> &OpenAIResponsesProvider {
    let AiProvider::OpenAIResponses(provider) = p else {
        panic!()
    };
    provider
}

#[tokio::test]
async fn two_tools_authoritative_stream_and_isolated_specialists() {
    let run = |key: &'static str| async move {
        let done = json!({"type":"response.completed","response":{"id":"final","status":"completed","output":[]}});
        let (active, record) = server(vec![
            vec![
                json!({"type":"response.function_call_arguments.delta","delta":"ignored"}),
                tool(key, "lookup"),
            ],
            vec![tool("second", "scale")],
            vec![
                json!({"type":"response.output_text.delta","delta":"51"}),
                done,
            ],
        ])
        .await;
        let _scope = super::super::enter_generation(&active);
        let provider = get(&active);
        let mut r = fixture_request();
        let mut bytes = 0;
        for (name, result) in [("lookup", "17"), ("scale", "51")] {
            let body = provider.request_body(&r).unwrap();
            bytes += body.to_string().len();
            let response = provider
                .socket
                .attempt(provider, &body, &mut |_| {})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(response.tool_calls.len(), 1);
            assert_eq!(response.tool_calls[0].name, name);
            reply(&mut r, &response, result);
        }
        let mut text = String::new();
        let body = provider.request_body(&r).unwrap();
        bytes += body.to_string().len();
        let result = provider
            .socket
            .attempt(provider, &body, &mut |s| text.push_str(s))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text, "51");
        assert_eq!(result.content, "51");
        assert!(result.tool_calls.is_empty());
        let events = record.await.unwrap();
        assert_eq!(events[1]["previous_response_id"], key);
        assert_eq!(events[2]["previous_response_id"], "second");
        for evt in &events {
            assert_eq!(evt["input"].as_array().unwrap().len(), 1);
            assert_eq!(evt["store"], false);
            assert_eq!(evt["reasoning"]["effort"], "high");
            assert_eq!(evt["tools"], events[0]["tools"]);
        }
        assert!(events.iter().map(|e| e.to_string().len()).sum::<usize>() < bytes);
    };
    tokio::join!(run("specialist_A"), run("specialist_B"));
}

#[tokio::test]
async fn lost_handle_or_disconnect_returns_intact_local_results_for_one_http_fallback() {
    for terminal in [
        vec![],
        vec![json!({"type":"error","error":{"code":"previous_response_not_found"}})],
    ] {
        let (active, record) = server(vec![vec![tool("first", "lookup")], terminal]).await;
        let _scope = super::super::enter_generation(&active);
        let p = get(&active);
        let mut req = fixture_request();
        let r = p
            .socket
            .attempt(p, &p.request_body(&req).unwrap(), &mut |_| {})
            .await
            .unwrap()
            .unwrap();
        reply(&mut req, &r, "durable receipt");
        let body = p.request_body(&req).unwrap();
        assert!(p
            .socket
            .attempt(p, &body, &mut |_| {})
            .await
            .unwrap()
            .is_none());
        assert!(matches!(*p.socket.state.lock().unwrap(), State::Http));
        assert_eq!(
            body["input"].as_array().unwrap().last().unwrap()["output"],
            "durable receipt"
        );
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(record.await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn no_replay_after_partial_text_provisional_action_or_incomplete() {
    for frame in [
        json!({"type":"response.output_text.delta","delta":"half"}),
        json!({"type":"response.output_item.added","item":{"type":"function_call"}}),
        json!({"type":"response.incomplete"}),
        json!({"type":"error","error":{"code":"invalid_api_key"}}),
    ] {
        let (active, record) = server(vec![vec![frame]]).await;
        let _scope = super::super::enter_generation(&active);
        let p = get(&active);
        assert!(p.socket.attempt(p, &input(), &mut |_| {}).await.is_err());
        assert_eq!(record.await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn missing_receipt_cannot_be_used_as_confirmed_increment() {
    let (active, record) = server(vec![vec![tool("a", "lookup")]]).await;
    let _scope = super::super::enter_generation(&active);
    let p = get(&active);
    let mut req = fixture_request();
    let r = p
        .socket
        .attempt(p, &p.request_body(&req).unwrap(), &mut |_| {})
        .await
        .unwrap()
        .unwrap();
    reply(&mut req, &r, "removed");
    req.messages.pop();
    let body = p.request_body(&req).unwrap();
    assert!(p
        .socket
        .attempt(p, &body, &mut |_| {})
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        body["input"].as_array().unwrap().last().unwrap()["output"],
        super::super::INTERRUPTED_OUTPUT
    );
    assert_eq!(record.await.unwrap().len(), 1);
}

#[tokio::test]
async fn generation_reset_and_scope_exit_drop_live_cursor() {
    let (active, record) = server(vec![vec![tool("a", "lookup")], vec![]]).await;
    let p = get(&active);
    let scope = super::super::enter_generation(&active);
    let r = p
        .socket
        .attempt(p, &input(), &mut |_| {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.tool_calls.len(), 1);
    assert!(matches!(
        *p.socket.state.lock().unwrap(),
        State::Connected(_)
    ));
    p.reset_generation();
    assert!(matches!(*p.socket.state.lock().unwrap(), State::Ready));
    drop(scope);
    assert!(matches!(*p.socket.state.lock().unwrap(), State::Off));
    record.abort();
}

#[tokio::test]
async fn interrupted_result_variants_never_use_the_handle() {
    for label in [
        "Tool result unavailable (conversation was interrupted)",
        "Tool execution was interrupted before its result could be confirmed.",
    ] {
        let (active, record) = server(vec![vec![tool("a", "lookup")]]).await;
        let _s = super::super::enter_generation(&active);
        let p = get(&active);
        let mut req = fixture_request();
        let r = p
            .socket
            .attempt(p, &p.request_body(&req).unwrap(), &mut |_| {})
            .await
            .unwrap()
            .unwrap();
        reply(&mut req, &r, label);
        assert!(p
            .socket
            .attempt(p, &p.request_body(&req).unwrap(), &mut |_| {})
            .await
            .unwrap()
            .is_none());
        assert_eq!(record.await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn duplicate_terminal_or_stale_invocation_cannot_repeat_an_action() {
    for id in ["a", "new_response"] {
        let mut duplicate = tool("a", "lookup");
        duplicate["response"]["id"] = json!(id);
        let (active, record) = server(vec![vec![tool("a", "lookup")], vec![duplicate]]).await;
        let _s = super::super::enter_generation(&active);
        let p = get(&active);
        let mut req = fixture_request();
        let r = p
            .socket
            .attempt(p, &p.request_body(&req).unwrap(), &mut |_| {})
            .await
            .unwrap()
            .unwrap();
        reply(&mut req, &r, "verified");
        let error = p
            .socket
            .attempt(p, &p.request_body(&req).unwrap(), &mut |_| {})
            .await
            .unwrap_err();
        assert!(error.contains("Stale"));
        assert_eq!(record.await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn cancel_before_terminal_drops_pending_transport() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut p = OpenAIResponsesProvider::new("test-only".into(), "gpt-6-luna".into(), 5);
    p.socket.test_url = Some(format!("ws://{}", listener.local_addr().unwrap()));
    let _s = p.socket.enter();
    let (sent, arrived) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (conn, _) = listener.accept().await.unwrap();
        let (_, mut socket) = ServerBuilder::new().accept(conn).await.unwrap();
        socket.next().await.unwrap().unwrap();
        sent.send(()).unwrap();
        assert!(!matches!(socket.next().await,Some(Ok(m)) if m.is_text()));
    });
    let body = input();
    let mut ignore = |_: &str| {};
    tokio::select! {
        _=arrived=>{},
        _=p.socket.attempt(&p,&body,&mut ignore)=>panic!("provider completed before cancellation"),
    }
    assert!(matches!(*p.socket.state.lock().unwrap(), State::Off));
    timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn real_dispatch_reconnects_statelessly_with_one_durable_result() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut active, record) = server(vec![
        vec![tool("first", "lookup")],
        vec![json!({"type":"error","error":{"code":"previous_response_not_found"}})],
    ])
    .await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let AiProvider::OpenAIResponses(ref mut provider) = active else {
        panic!()
    };
    provider.socket.test_http = Some(format!(
        "http://{}/v1/responses",
        listener.local_addr().unwrap()
    ));
    let sse = tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut buf = vec![];
        let body: Value = loop {
            assert!(conn.read_buf(&mut buf).await.unwrap() > 0);
            if let Some(split) = buf.windows(4).position(|s| s == b"\r\n\r\n") {
                if let Ok(v) = serde_json::from_slice(&buf[split + 4..]) {
                    break v;
                }
            }
        };
        let msg = json!({"type":"response.completed","response":{"status":"completed","id":"recovered","output":[{"type":"message","content":[{"type":"output_text","text":"confirmed"}]}]}});
        let data = format!("data: {msg}\n\n");
        conn.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).as_bytes()).await.unwrap();
        body
    });
    let _scope = super::super::enter_generation(&active);
    let p = get(&active);
    let mut req = fixture_request();
    let r = p.generate(req.clone()).await.unwrap();
    reply(&mut req, &r, "receipt:one");
    let expected = p.request_body(&req).unwrap();
    let recovered = p.generate(req).await.unwrap();
    assert_eq!(recovered.content, "confirmed");
    assert!(recovered.tool_calls.is_empty());
    let body = sse.await.unwrap();
    assert_eq!(expected, body);
    assert_eq!(body["store"], false);
    assert_eq!(body.to_string().matches("receipt:one").count(), 1);
    assert!(body.get("previous_response_id").is_none());
    assert_eq!(record.await.unwrap().len(), 2);
}

#[tokio::test]
async fn unsupported_temperature_is_removed_once_per_chain() {
    let (active, record) = server(vec![
        vec![json!({"type":"error","error":{
            "code":"unsupported_parameter","param":"temperature"
        }})],
        vec![tool("a", "lookup")],
        vec![tool("b", "scale")],
    ])
    .await;
    let _s = super::super::enter_generation(&active);
    let p = get(&active);
    let mut req = fixture_request();
    req.temperature = Some(0.4);
    let result = p.generate(req.clone()).await.unwrap();
    reply(&mut req, &result, "17");
    let r = p.generate(req).await.unwrap();
    assert_eq!(r.tool_calls[0].name, "scale");
    let seen = record.await.unwrap();
    assert!(seen[0].get("temperature").is_some());
    for v in &seen[1..] {
        assert!(v.get("temperature").is_none());
    }
    assert_eq!(seen[2]["previous_response_id"], "a");
}
