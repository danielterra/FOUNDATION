use axum::http::StatusCode;
use axum::{
    extract::State,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use axum_server::tls_rustls::RustlsConfig;
use rcgen::{generate_simple_self_signed, CertifiedKey};
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

use crate::ai::functions::{
    execute_async_tool, execute_read_only_tool, execute_tool, get_available_tools, is_async_tool,
    is_read_only_tool, ToolCall, ToolResult,
};
use crate::eavto::DbExecutor;

const PORT_HTTPS: u16 = 47177;
const PORT_HTTP: u16 = 47178;
const JSONRPC_METHOD_NOT_FOUND: i32 = -32601;
const JSONRPC_INVALID_PARAMS: i32 = -32602;
const JSONRPC_INTERNAL_ERROR: i32 = -32603;

#[derive(Clone)]
struct McpState {
    app: Arc<AppHandle>,
}

async fn write_mcp_operation<F>(executor: &DbExecutor, operation: F) -> Result<String, String>
where
    F: FnOnce(&mut rusqlite::Connection) -> Result<String, String> + Send + 'static,
{
    // Skip work whose request disappeared while it waited in the writer queue.
    // A write past this check finishes and can be reconciled by the client.
    let (cancellation, request_alive) = tokio::sync::oneshot::channel::<()>();
    let result = executor
        .write(move |conn| {
            if cancellation.is_closed() {
                return Err("MCP write canceled before execution".into());
            }
            operation(conn)
        })
        .await;
    drop(request_alive);
    result
}

fn generate_or_load_cert(config_dir: &std::path::Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    let cert_path = config_dir.join("mcp-cert.pem");
    let key_path = config_dir.join("mcp-key.pem");

    if cert_path.exists() && key_path.exists() {
        let cert = std::fs::read(&cert_path).map_err(|e| e.to_string())?;
        let key = std::fs::read(&key_path).map_err(|e| e.to_string())?;
        return Ok((cert, key));
    }

    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .map_err(|e| e.to_string())?;

    let cert_pem = cert.pem();
    let key_pem = signing_key.serialize_pem();

    std::fs::write(&cert_path, &cert_pem).map_err(|e| e.to_string())?;
    std::fs::write(&key_path, &key_pem).map_err(|e| e.to_string())?;

    Ok((cert_pem.into_bytes(), key_pem.into_bytes()))
}

// @story foundation:UserStory_1797091002343
// @ac foundation:AcceptanceCriterion_1797091013055
pub async fn serve(app: AppHandle) {
    let config_dir = match app.path().app_config_dir() {
        Ok(dir) => dir,
        Err(e) => {
            crate::commands::log_backend("error", &format!("MCP: cannot get config dir: {e}"));
            return;
        }
    };

    if let Err(e) = std::fs::create_dir_all(&config_dir) {
        crate::commands::log_backend("error", &format!("MCP: cannot create config dir: {e}"));
        return;
    }

    let (cert_pem, key_pem) = match generate_or_load_cert(&config_dir) {
        Ok(v) => v,
        Err(e) => {
            crate::commands::log_backend("error", &format!("MCP: TLS cert error: {e}"));
            return;
        }
    };

    let tls_config = match RustlsConfig::from_pem(cert_pem, key_pem).await {
        Ok(c) => c,
        Err(e) => {
            crate::commands::log_backend("error", &format!("MCP: TLS config error: {e}"));
            return;
        }
    };

    let state = McpState { app: Arc::new(app) };
    let router = Router::new()
        .route("/mcp", post(handle_mcp))
        .with_state(state);

    let https_addr: std::net::SocketAddr = format!("127.0.0.1:{PORT_HTTPS}").parse().unwrap();
    let http_addr: std::net::SocketAddr = format!("127.0.0.1:{PORT_HTTP}").parse().unwrap();

    crate::commands::log_backend("info", &format!("MCP server listening on https://127.0.0.1:{PORT_HTTPS}/mcp and http://127.0.0.1:{PORT_HTTP}/mcp"));

    let http_router = router.clone();
    tokio::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(http_addr).await {
            Ok(l) => l,
            Err(e) => {
                crate::commands::log_backend("error", &format!("MCP HTTP bind error: {e}"));
                return;
            }
        };
        let _ = axum::serve(listener, http_router).await;
    });

    let _ = axum_server::bind_rustls(https_addr, tls_config)
        .serve(router.into_make_service())
        .await;
}

// @story foundation:UserStory_1797091002343
// @ac foundation:AcceptanceCriterion_1797091013055
// @ac foundation:AcceptanceCriterion_1797091013134
// @ac foundation:AcceptanceCriterion_1797091013179
async fn handle_mcp(State(state): State<McpState>, Json(req): Json<Value>) -> Response {
    let executor = state.app.try_state::<DbExecutor>().map(|e| e.inner().clone());
    dispatch_mcp(req, executor, Some((*state.app).clone())).await
}

// Keep the JSON-RPC contract and the database dispatch testable together
// without starting a desktop window or connecting to the live service.
async fn dispatch_mcp(req: Value, executor: Option<DbExecutor>, app: Option<AppHandle>) -> Response {
    let method = req["method"].as_str().unwrap_or("");
    let id = req.get("id").cloned().unwrap_or(Value::Null);

    // Notifications are fire-and-forget — MCP spec requires HTTP 202 with empty body
    if method.starts_with("notifications/") {
        return StatusCode::ACCEPTED.into_response();
    }

    match method {
        "initialize" => {
            let protocol_version = match req["params"]["protocolVersion"].as_str() {
                Some("2025-03-26") => "2025-03-26",
                _ => "2024-11-05",
            };
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": protocol_version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "foundation", "version": env!("CARGO_PKG_VERSION") }
                }
            }))
            .into_response()
        }

        "tools/list" => {
            let tools: Vec<Value> = get_available_tools().into_iter().map(to_mcp_tool).collect();
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            }))
            .into_response()
        }

        "tools/call" => {
            let name = match req["params"]["name"].as_str() {
                Some(n) => n.to_string(),
                None => {
                    return Json(error_response(
                        id,
                        JSONRPC_INVALID_PARAMS,
                        "Missing tool name",
                    ))
                    .into_response()
                }
            };

            let executor = match executor {
                Some(e) => e,
                None => return Json(error_response(
                    id,
                    JSONRPC_INTERNAL_ERROR,
                    "Foundation not initialized yet — please wait for the app to finish loading",
                ))
                .into_response(),
            };

            let call = ToolCall {
                name,
                arguments: req["params"]["arguments"].clone(),
            };

            // Async tools are self-contained and must not run inside executor.write().
            // Read-only tools run via the read pool. All others use the write actor.
            let result_json = if is_async_tool(&call.name) {
                match serde_json::to_string(&execute_async_tool(&call, app.as_ref()).await) {
                    Ok(json) => json,
                    Err(e) => {
                        return Json(error_response(id, JSONRPC_INTERNAL_ERROR, &e.to_string()))
                            .into_response()
                    }
                }
            } else if is_read_only_tool(&call.name) {
                let candidates = if call.name == "search" {
                    crate::ai::functions::individual::prepare_search_candidates(&call.arguments)
                        .await
                } else {
                    None
                };
                match executor
                    .read(move |conn| -> Result<String, String> {
                        let result = match candidates {
                            Some(candidates) => {
                                crate::ai::functions::individual::search_with_candidates(
                                    conn,
                                    &call.arguments,
                                    Some(candidates),
                                )
                            }
                            None => execute_read_only_tool(conn, &call),
                        };
                        serde_json::to_string(&result).map_err(|e| e.to_string())
                    })
                    .await
                {
                    Ok(json) => json,
                    Err(e) => {
                        return Json(error_response(id, JSONRPC_INTERNAL_ERROR, &e)).into_response()
                    }
                }
            } else {
                match write_mcp_operation(&executor, move |conn| {
                    let result = execute_tool(conn, &call, app.as_ref(), None);
                    serde_json::to_string(&result).map_err(|e| e.to_string())
                })
                .await
                {
                    Ok(json) => json,
                    Err(e) => {
                        return Json(error_response(id, JSONRPC_INTERNAL_ERROR, &e)).into_response()
                    }
                }
            };

            let func_result: ToolResult = match serde_json::from_str(&result_json) {
                Ok(r) => r,
                Err(e) => {
                    return Json(error_response(id, JSONRPC_INTERNAL_ERROR, &e.to_string()))
                        .into_response()
                }
            };

            let is_error = !func_result.success;
            let text = serde_json::to_string(&func_result).unwrap_or_default();
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": is_error,
                    "content": [{
                        "type": "text",
                        "text": text
                    }]
                }
            }))
            .into_response()
        }

        _ => Json(error_response(
            id,
            JSONRPC_METHOD_NOT_FOUND,
            "Method not found",
        ))
        .into_response(),
    }
}

fn to_mcp_tool(f: crate::ai::functions::ToolTemplate) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();

    for param in f.parameters {
        // Expose the same nested arguments for tools with a typed batch contract.
        let mut schema = if matches!(
            f.name.as_str(),
            "retract_individuals_bulk" | "assert_individual" | "define_property"
        ) {
            param.schema.unwrap_or_else(|| json!({ "type": param.param_type }))
        } else {
            json!({ "type": param.param_type })
        };
        schema.as_object_mut().expect("parameter schema must be an object")
            .insert("description".into(), json!(param.description));
        properties.insert(
            param.name.clone(),
            schema,
        );
        if param.required {
            required.push(param.name);
        }
    }

    let item_schema = json!({
        "type": "object",
        "properties": properties,
        "required": required,
    });

    let input_schema = if f.array_mode {
        json!({
            "type": "object",
            "properties": {
                "operations": {
                    "type": "array",
                    "items": item_schema,
                    "minItems": 1,
                }
            },
            "required": ["operations"],
        })
    } else {
        item_schema
    };

    json!({
        "name": f.name,
        "description": f.description,
        "inputSchema": input_schema
    })
}

#[cfg(test)]
mod typed_default_tests {
    use super::*;

    async fn rpc(executor: Option<DbExecutor>, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params});
        let response = dispatch_mcp(request, executor, None).await;
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["id"], 1);
        assert!(body.get("error").is_none(), "{body}");
        body["result"].clone()
    }

    async fn call(db: &DbExecutor, name: &str, ops: Value) -> ToolResult {
        let params = json!({"name":name, "arguments":{"operations":ops}});
        let envelope = rpc(Some(db.clone()), "tools/call", params).await;
        let result: ToolResult =
            serde_json::from_str(envelope["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(envelope["isError"], !result.success);
        result
    }

    async fn one(db: &DbExecutor, name: &str, op: Value) -> Value {
        let result = call(db, name, json!([op])).await;
        assert!(result.success, "{name}: {:?}", result.error);
        result.result.unwrap()["results"][0].clone()
    }

    // @story foundation:UserStory_1798649316758
    // @ac foundation:AcceptanceCriterion_1798649316266
    #[tokio::test]
    async fn typed_default_schema_matches_agent_contract() {
        let list = rpc(None, "tools/list", json!({})).await;
        let tool = list["tools"].as_array().unwrap().iter()
            .find(|t| t["name"] == "define_property").unwrap();
        let agent = crate::ai::functions::get_tool_definitions().into_iter()
            .find(|t| t.name == "define_property").unwrap();
        assert_eq!(tool["inputSchema"], agent.input_schema);
    }

    // @story foundation:UserStory_1798649316758
    // @ac foundation:AcceptanceCriterion_1798649316266
    // @ac foundation:AcceptanceCriterion_1798649316428
    // @ac foundation:AcceptanceCriterion_1798649316459
    #[tokio::test]
    async fn typed_default_mcp_round_trip_preserves_explicit_values_and_schema() {
        const FIELD: &str = "test:reading";
        const CLASS: &str = "test:Gauge";
        const EXACT: &str = "1.234567890123456789";
        const ICON: &str = "https://example.com/icon.svg";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("defaults.db");
        let conn = crate::eavto::connection::initialize_db_with_emit_deferred(
            &path, None::<fn(&str, Value)>,
        ).unwrap();
        let db = DbExecutor::new(conn, path);
        one(&db, "define_class", json!({
            "iri":CLASS, "label":"Gauge", "icon":ICON, "super_classes":["owl:Thing"]
        })).await;
        let instance = |label: &str| json!({"class_iri":CLASS, "label":label, "icon":ICON});
        let old = one(&db, "assert_individual", instance("Existing")).await;
        let definition = one(&db, "define_property", json!({
            "iri":FIELD, "label":"Reading", "property_type":"datatype", "range":"xsd:decimal",
            "domains":[CLASS], "unit":"unit:Meter", "comment":"Sample", "default_value":0
        })).await;
        assert_eq!(definition["backfilled"], 1);
        let key = json!({"iri":FIELD});
        let before = one(&db, "describe_property", key.clone()).await;
        assert_eq!(before["default_value"], "0");
        assert_eq!(before["default_eligible"], true);
        assert_eq!(before["domains"], json!([CLASS]));
        assert_eq!(before["unit"], "unit:Meter");
        // Generic fact mutation tools cannot bypass define_property validation.
        for method in [
            "add_property_values",
            "replace_property_values",
            "remove_property_values",
            "clear_property",
        ] {
            let mut op = json!({"iri":FIELD, "property_iri":crate::owl::defaults::PREDICATE});
            if method != "clear_property" {
                op["values"] = json!(["0"]);
            }
            let denied = call(&db, method, json!([op])).await;
            assert!(!denied.success, "{method} must reject direct metadata writes");
        }
        assert_eq!(one(&db, "describe_property", key.clone()).await, before);

        one(&db, "define_class", json!({
            "iri":CLASS, "property_restrictions":[{
                "property_iri":FIELD, "cardinality_min":1, "cardinality_max":1
            }]
        })).await;
        let mut explicit = instance("Explicit");
        explicit["properties"] = json!([{"property_iri":FIELD, "values":["7"]}]);
        let supplied = one(&db, "assert_individual", explicit).await;
        let edit = one(&db, "define_property", json!({"iri":FIELD, "default_value":EXACT})).await;
        assert_eq!(edit["backfilled"], 0);
        one(&db, "define_property", json!({"iri":FIELD, "default_value":null})).await;
        one(&db, "define_property", key.clone()).await;
        let mut expected = before;
        expected["default_value"] = json!(EXACT);
        assert_eq!(one(&db, "describe_property", key.clone()).await, expected);

        // A later invalid change must also roll back the first operation.
        let batch = call(&db, "define_property", json!([
            {"iri":FIELD, "default_value":2}, {"iri":FIELD, "default_value":"invalid"}
        ])).await;
        assert!(!batch.success);
        for invalid in [
            json!({"iri":FIELD, "default_value":2, "clear_default":true}),
            json!({"iri":FIELD, "clear_default":"true"}),
            json!({"iri":FIELD, "default_value":[0]}),
        ] {
            assert!(!call(&db, "define_property", json!([invalid])).await.success);
        }
        assert_eq!(one(&db, "describe_property", key.clone()).await, expected);
        one(&db, "define_property", json!({"iri":FIELD, "default_value":"2.5"})).await;
        let auto = one(&db, "assert_individual", instance("Defaulted")).await;
        let cleared = one(&db, "define_property", json!({"iri":FIELD, "clear_default":true})).await;
        assert_eq!(cleared["backfilled"], 0);
        expected["default_value"] = Value::Null;
        assert_eq!(one(&db, "describe_property", key).await, expected);
        let missing = call(&db, "assert_individual", json!([instance("No default")])).await;
        assert!(!missing.success && missing.error.unwrap().contains(FIELD));
        db.read(move |conn| {
            for (item, value) in [(old, "0"), (supplied, "7"), (auto, "2.5")] {
                let iri = item["iri"].as_str().unwrap();
                let facts = crate::owl::get_all_literal_properties(conn, iri, FIELD).unwrap();
                assert_eq!(facts, vec![value]);
            }
            Ok(String::new())
        }).await.unwrap();
    }
}

#[cfg(test)]
mod bulk_retract_schema_tests {
    #[test]
    fn mcp_assert_contract_explains_conditional_status_and_exposes_property_entries() {
        let template = crate::ai::functions::get_available_tools().into_iter()
            .find(|tool| tool.name == "assert_individual").unwrap();
        let provider = template.to_tool_definition();
        let mcp = super::to_mcp_tool(template);
        assert_eq!(mcp["description"], provider.description);
        assert_eq!(mcp["inputSchema"], provider.input_schema);
        let operation = &mcp["inputSchema"]["properties"]["operations"]["items"];
        assert_eq!(operation["required"], serde_json::json!(["class_iri", "label"]));
        let properties = &operation["properties"]["properties"];
        assert_eq!(properties["items"]["required"], serde_json::json!(["property_iri", "values"]));
        let description = properties["description"].as_str().unwrap();
        assert!(description.contains("Objective") && description.contains("foundation:Pending"));
    }

    #[test]
    fn mcp_requires_explicit_class_and_individual_lists() {
        let tool = crate::ai::functions::get_available_tools()
            .into_iter()
            .find(|tool| tool.name == "retract_individuals_bulk")
            .expect("bulk retract tool must be exposed");
        let schema = super::to_mcp_tool(tool);
        let input = &schema["inputSchema"];
        assert_eq!(input["required"], serde_json::json!(["classes", "iris"]));
        for key in ["classes", "iris"] {
            assert_eq!(input["properties"][key]["type"], "array");
            assert_eq!(input["properties"][key]["items"]["type"], "string");
            assert_eq!(input["properties"][key]["minItems"], 1);
        }
    }
}

fn error_response(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::test_helpers::setup_test_db;
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    use std::time::Duration;
    use tokio::sync::oneshot;

    fn fixture_executor() -> DbExecutor {
        if let Ok(log_dir) = std::env::var("FOUNDATION_MCP_QUEUE_FIXTURE_LOG_DIR") {
            foundation_core::paths::configure("Foundation MCP queue fixture", "test.db", &log_dir);
        }
        DbExecutor::new_in_memory(setup_test_db())
    }

    fn define_fixture_class(
        conn: &mut rusqlite::Connection,
        iri: &str,
    ) -> Result<String, String> {
        let result = execute_tool(
            conn,
            &ToolCall {
                name: "define_class".into(),
                arguments: json!({"operations": [{
                    "iri": iri, "label": "Synthetic class", "icon": "star",
                    "super_classes": ["owl:Thing"]
                }]}),
            },
            None,
            None,
        );
        if result.success {
            Ok(String::new())
        } else {
            Err(result.error.unwrap_or_default())
        }
    }

    async fn assert_class_count(executor: &DbExecutor, iri: &'static str, expected: i64) {
        let observed = executor.write(move |conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM triples WHERE subject=?1 AND predicate='rdf:type'
                 AND object='owl:Class' AND is_current=1 AND retracted=0",
                [iri],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count.to_string())
            .map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(observed, expected.to_string());
    }

    #[tokio::test]
    async fn mcp_timeout_skips_queued_write_and_reconciles_started_write() {
        let executor = fixture_executor();
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let mut started = Box::pin(write_mcp_operation(&executor, move |conn| {
            let _ = started_tx.send(());
            release_rx.blocking_recv().map_err(|error| error.to_string())?;
            define_fixture_class(conn, "foundation:FixtureStartedMcpWrite")
        }));
        tokio::select! {
            result = &mut started => panic!("writer returned before deadline: {result:?}"),
            signaled = started_rx => signaled.unwrap(),
        }

        let mut queued = Box::pin(write_mcp_operation(&executor, |conn| {
            define_fixture_class(conn, "foundation:FixtureQueuedMcpWrite")
        }));
        poll_fn(|context| {
            assert!(queued.as_mut().poll(context).is_pending());
            Poll::Ready(())
        }).await;
        assert!(tokio::time::timeout(Duration::ZERO, &mut queued).await.is_err());
        drop(queued);
        assert!(tokio::time::timeout(Duration::ZERO, &mut started).await.is_err());
        drop(started);
        release_tx.send(()).unwrap();

        assert_class_count(&executor, "foundation:FixtureQueuedMcpWrite", 0).await;
        assert_class_count(&executor, "foundation:FixtureStartedMcpWrite", 1).await;
    }

    #[tokio::test]
    async fn mcp_http_disconnect_discards_queued_write() {
        use tokio::io::AsyncWriteExt;

        let executor = fixture_executor();
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let mut head = Box::pin(executor.write(move |_conn| {
            let _ = started_tx.send(());
            release_rx.blocking_recv().map_err(|error| error.to_string())?;
            Ok(String::new())
        }));
        tokio::select! {
            result = &mut head => panic!("writer returned before release: {result:?}"),
            signal = started_rx => signal.unwrap(),
        }

        let (queued_tx, queued_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let signals = Arc::new(std::sync::Mutex::new(Some((queued_tx, done_tx))));
        let router = Router::new().route("/mcp", post({
            let executor = executor.clone();
            move || async move {
                let (queued, _request_alive) = signals.lock().unwrap().take().unwrap();
                let mut write = Box::pin(write_mcp_operation(&executor, |conn| {
                    define_fixture_class(conn, "foundation:FixtureDisconnectedMcpWrite")
                }));
                poll_fn(|context| {
                    assert!(write.as_mut().poll(context).is_pending());
                    Poll::Ready(())
                }).await;
                let _ = queued.send(());
                write.await.unwrap();
                StatusCode::OK
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut socket = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        socket.write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")
            .await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), queued_rx).await.unwrap().unwrap();
        drop(socket);
        // The response future dropped while the head of the writer is still held.
        assert!(tokio::time::timeout(Duration::from_secs(2), done_rx).await.unwrap().is_err());
        release_tx.send(()).unwrap();
        head.await.unwrap();
        assert_class_count(&executor, "foundation:FixtureDisconnectedMcpWrite", 0).await;
        server.abort();
    }

    #[tokio::test]
    async fn mcp_queue_interleaves_schema_and_short_writes_with_execution_metrics() {
        use std::time::Instant;

        let executor = fixture_executor();
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let mut head = Box::pin(executor.write(move |_conn| {
            let _ = started_tx.send(());
            release_rx.blocking_recv().map_err(|error| error.to_string())?;
            Ok(String::new())
        }));
        tokio::select! {
            result = &mut head => panic!("writer returned before release: {result:?}"),
            signal = started_rx => signal.unwrap(),
        }

        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut writers = Vec::new();
        for index in 0..16 {
            let iri = format!("foundation:FixtureQueueClass{}", index / 2);
            let submitted = Instant::now();
            let observed = Arc::clone(&order);
            let mut request = Box::pin(write_mcp_operation(&executor, move |conn| {
                let running = Instant::now();
                let result = if index % 2 == 0 {
                    define_fixture_class(conn, &iri)
                } else {
                    let short_write = execute_tool(
                        conn,
                        &ToolCall {
                            name: "replace_property_values".into(),
                            arguments: json!({"operations": [{
                                "iri": iri, "property_iri": "rdfs:label",
                                "values": ["Label from the short write"]
                            }]}),
                        },
                        None,
                        None,
                    );
                    if short_write.success {
                        Ok(String::new())
                    } else {
                        Err(short_write.error.unwrap_or_default())
                    }
                };
                observed.lock().unwrap().push((index, running - submitted, running.elapsed()));
                result
            }));
            poll_fn(|context| {
                assert!(request.as_mut().poll(context).is_pending());
                Poll::Ready(())
            }).await;
            writers.push(request);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        release_tx.send(()).unwrap();
        head.await.unwrap();
        for request in writers {
            request.await.unwrap();
        }
        let persisted = executor.write(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM triples WHERE subject LIKE 'foundation:FixtureQueueClass%'
                 AND predicate='rdfs:label' AND object_value='Label from the short write'
                 AND is_current=1 AND retracted=0",
                [],
                |row| row.get::<_, i64>(0),
            ).map(|count| count.to_string()).map_err(|error| error.to_string())
        }).await.unwrap();
        assert_eq!(persisted, "8");
        let order = order.lock().unwrap();
        assert_eq!(order.iter().map(|(index, _, _)| *index).collect::<Vec<_>>(),
                   (0..16).collect::<Vec<_>>());
        for (index, wait, execution) in order.iter() {
            println!("fixture_operation={index} fixture_depth={} queue_wait_us={} write_us={}",
                     index + 1, wait.as_micros(), execution.as_micros());
        }
    }

}
