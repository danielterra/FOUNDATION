use super::*;

#[test]
fn selects_only_verified_capabilities_without_model_substitution() {
    for (chip, os, want) in [
        ("Apple M5", "27.3", true),
        ("Apple M3 Max", "26.4", true),
        ("Apple M2 Ultra", "27.0", false),
        ("Apple M4", "26.3.9", false),
        ("Other", "27.0", false),
        ("Apple M3", "bad", false),
    ] {
        assert_eq!(supported_mac(chip, os), want);
        assert_eq!(
            choose(QWEN, want, true).ok(),
            want.then_some(Backend::Splash)
        );
        assert!(choose(QWEN, want, false).is_err());
        assert_eq!(
            choose(crate::commands::local_model::MODEL_IDENTIFIER, want, true),
            Ok(Backend::Llama)
        );
        assert_eq!(
            choose(
                crate::commands::local_model::MODEL_12B_IDENTIFIER,
                want,
                true
            ),
            Ok(Backend::Llama)
        );
    }
    assert!(choose("unverified-model.gguf", true, true).is_err());
}
#[test]
fn iri_hints_preserve_the_callers_schema_and_never_supply_an_answer() {
    let tools = vec![Tool::new(
        "read",
        "",
        json!({
      "type":"object","additionalProperties":false,"required":["iri"],"properties":{
        "iri":{"type":"string","description":"Resource"},
        "query":{"type":"string"},
        "objective_iri":{"type":["string","null"]}}}),
    )];
    let wire = wire_tools(&tools);
    let params = &wire[0]["function"]["parameters"];
    assert_eq!(wire[0]["function"]["strict"], true);
    assert!(params["properties"]["iri"]["description"]
        .as_str()
        .unwrap()
        .starts_with("Resource"));
    assert!(params["properties"]["iri"]["description"]
        .as_str()
        .unwrap()
        .contains("prefix"));
    assert!(params["properties"]["query"]["description"].is_null());
    assert_eq!(
        params["properties"]["objective_iri"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(params["required"], json!(["iri"]));
    assert!(params["properties"]["iri"]["enum"].is_null());
    assert_eq!(
        json!(tools)[0]["function"]["parameters"]["properties"]["iri"]["description"],
        "Resource"
    );
}

#[test]
fn enforces_scoped_arguments_independently_of_sampler() {
    let tools = [Tool::new(
        "lookup",
        "",
        json!({"type":"object","required":["iri"],"additionalProperties":false,
        "properties":{"iri":{"type":"string","enum":["test:Acao_72","test:Acao_27","qa:Acao_27"]}}}),
    )];
    for (arguments, allowed) in [
        (json!({"iri":"test:Acao_27"}), true),
        (json!({"iri":"qa:Acao_27"}), true),
        (json!({"iri":"Acao_27"}), false),
        (json!({"iri":"test:Acao_27","extra":true}), false),
        (json!({"iri":null}), false),
    ] {
        let mut stream = Stream::default();
        let item = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"one","function":{
            "name":"lookup","arguments":arguments.to_string()}}]},"finish_reason":"tool_calls"}]});
        stream
            .push(
                format!("data: {item}\n\ndata: [DONE]\n\n").as_bytes(),
                |_| {},
            )
            .unwrap();
        assert_eq!(
            stream.finish(&tools).is_ok(),
            allowed,
            "The executor must enforce the declared scope"
        );
    }
}
#[test]
fn stream_reassembles_utf8_tool_call_and_cached_usage() {
    let mut stream = Stream::default();
    let mut output = String::new();
    for line in [
        r#"{"choices":[{"delta":{"reasoning_content":"hidden"}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"abc","function":{"name":"lookup","arguments":"{\"iri\":"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"test:ação\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":121,"completion_tokens":15,"prompt_tokens_details":{"cached_tokens":64}}}"#,
        "[DONE]",
    ] {
        for c in format!("data: {line}\r\n\r\n").as_bytes() {
            stream.push(&[*c], |s| output.push_str(s)).unwrap();
        }
    }
    let tools = vec![Tool::new("lookup", "", json!({"required":["iri"]}))];
    assert!(output.is_empty());
    assert!(stream.clone().finish(&[]).is_err());
    let result = stream.finish(&tools).unwrap();
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].input["iri"], "test:ação");
    assert_eq!(result.tool_calls[0].id, "abc");
    assert_eq!(result.usage.unwrap().cache_read_input_tokens, 64);
    assert_eq!(result.stop_reason.as_deref(), Some("tool_use"));
}
#[test]
fn rejects_partial_arguments_missing_finish_and_malformed_stream() {
    let mut s = Stream::default();
    assert!(s.push(b"data: {broken}\n", |_| {}).is_err());
    let mut s = Stream::default();
    s.push(b"data: [DONE]\n", |_| {}).unwrap();
    assert!(s.finish(&[]).is_err());
    let mut s = Stream::default();
    s.push(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"},\"finish_reason\":\"stop\"}]}\n",
        |_| {},
    )
    .unwrap();
    assert!(s.finish(&[]).is_err());
}

#[test]
fn cancellation_does_not_create_a_partial_call_or_false_success() {
    for input in [
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"bad","function":{"name":"lookup","arguments":"{"}}]},"finish_reason":"tool_calls"}]}"#,
        r#"{"choices":[{"delta":{"content":"partial"},"finish_reason":"length"}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"bad","function":{"name":"lookup","arguments":"{}"}}]},"finish_reason":"stop"}]}"#,
    ] {
        let mut stream = Stream::default();
        stream
            .push(
                format!("data: {input}\n\ndata: [DONE]\n").as_bytes(),
                |_| {},
            )
            .unwrap();
        assert!(stream
            .finish(&[Tool::new("lookup", "", json!({}))])
            .is_err());
    }
}

#[test]
fn public_deltas_and_stop_do_not_include_reasoning() {
    let mut stream = Stream::default();
    let mut text = String::new();
    let input="data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hidden\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"Ação\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    for chunk in input.as_bytes().chunks(2) {
        stream.push(chunk, |part| text.push_str(part)).unwrap()
    }
    let result = stream.finish(&[]).unwrap();
    assert_eq!(text, "Ação");
    assert_eq!(result.content, text);
    assert_eq!(result.stop_reason.as_deref(), Some("end_turn"));
    assert!(result.thinking_blocks.is_empty());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
#[ignore = "Uses a verified offline Splash release and Qwen4 package. Run in a separate test process."]
fn local_provider_real_tool_roundtrip() {
    use super::super::{ChatMessage, GenerateRequest, LocalProvider, ToolDefinition};
    use crate::ai::providers::ContentBlock;
    use std::time::Instant;
    let temp = tempfile::tempdir().unwrap();
    foundation_core::paths::configure("Foundation QA", "fixture.db", temp.path().to_str().unwrap());
    foundation_core::paths::set_foundation_dir(temp.path().to_owned());
    let package = std::path::PathBuf::from(std::env::var_os("V22_SPLASH_BUNDLE").unwrap());
    let model = std::path::PathBuf::from(std::env::var_os("V22_SPLASH_GGUF").unwrap());
    assert!(package.is_absolute() && model.is_absolute());
    // Static resident sessions do not get Drop on test-process exit.
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            service::shutdown();
        }
    }
    let _cleanup = Cleanup;
    service::TEST_BUNDLE.set(package).unwrap();
    assert!(service::hardware(), "Mac is not supported");
    assert!(
        available(&model),
        "Package is missing the table or the draft model"
    );
    let provider = LocalProvider::new(model.to_string_lossy().to_string())
        .with_session_cache(Some(temp.path().to_owned()), "test:agent");
    let request=GenerateRequest{
        system:Some("Responda brevemente em português. Consulte o cadastro com lookup antes de responder. No final, informe o valor retornado exatamente.".into()),
        messages:vec![ChatMessage::text("user","Qual o código de test:Acao_27? Consulte somente essa IRI uma vez.")],
        tools:Some(vec![ToolDefinition{name:"lookup".into(),description:"Consulta um cadastro de teste por IRI.".into(),
          input_schema:json!({"type":"object","properties":{"iri":{"type":"string"}},"required":["iri"],"additionalProperties":false})}]),
        temperature:Some(0.0),max_tokens:Some(180),blackboard_context:None,thinking:None,supports_web_tools:false,tool_choice:None
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // First verify exact transport for a scoped reference. This schema
        // contains both a similarly named local ID and another namespace.
        let mut scoped = request.clone();
        scoped.tools.as_mut().unwrap()[0].input_schema["properties"]["iri"]["enum"] =
            json!(["test:Acao_72","test:Acao_27","qa:Acao_27"]);
        let mut pending = request.clone();
        let start=Instant::now();
        let res=provider.generate_stream_inner(scoped.clone(),None,"test:chat").await.unwrap();
        println!("cold_including_launch_ms={} usage={:?}",start.elapsed().as_millis(),res.usage);
        assert_eq!(res.tool_calls.len(),1);
        let mut request=scoped;
        let call = &res.tool_calls[0];
        assert_eq!(call.name, "lookup");
        assert_eq!(call.input, json!({"iri":"test:Acao_27"}));
        assert!(!call.id.trim().is_empty());
        request.messages.push(ChatMessage::with_blocks(
            "assistant",
            vec![ContentBlock::ToolUse {
                id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
            }],
        ));
        request.messages.push(ChatMessage::with_blocks(
            "user",
            vec![ContentBlock::ToolResult {
                tool_use_id: call.id.clone(),
                content: json!({"codigo":"azul-5937"}),
                is_error: Some(false),
            }],
        ));
        let start = Instant::now();

        let final_text = provider
            .generate_stream_inner(request, None, "test:chat")
            .await
            .unwrap();
        println!(
            "warm_ms={} usage={:?}",
            start.elapsed().as_millis(),
            final_text.usage
        );
        assert!(final_text.tool_calls.is_empty());
        assert!(final_text.content.contains("azul-5937"));
        assert_eq!(final_text.stop_reason.as_deref(), Some("end_turn"));
        let cached = final_text.usage.unwrap().cache_read_input_tokens;
        println!("warm_reused_tokens={cached}");
        println!("verified_tool_roundtrip=true executed=1");
        // Probe an open reference separately. A miss is a model error.
        // Do not dispatch a malformed call or replace its argument.
        let mut open = pending.clone();
        open.messages=vec![ChatMessage::text("user","Consulte o código do registro com a IRI completa `foundation:Objective_7308123`.")];
        let lookup=provider.generate_stream_inner(open,None,"test:chat").await.unwrap();
        let open_exact=lookup.tool_calls.len()==1 && lookup.tool_calls[0].name=="lookup"
            && lookup.tool_calls[0].input==json!({"iri":"foundation:Objective_7308123"});
        println!("open_foundation_exact={open_exact} executed=0");
        pending.tools = None;
        pending.system = Some("Responda em português.".into());
        pending.max_tokens = Some(500);
        pending.messages = vec![ChatMessage::text("user","Escreva uma lista numerada de cem cores, sem abreviar.")];
        service::FIRST_DELTA.get_or_init(tokio::sync::Notify::new);
        let initial=service::counts_for_test().await;
        let cancel_at = Instant::now();
        {
            let stream = provider.generate_stream_inner(pending.clone(),None,"test:chat");
            tokio::pin!(stream);
            tokio::select! {
                biased;
                _ = service::FIRST_DELTA.get().unwrap().notified() => {},
                _ = &mut stream => panic!("The live response ended before cancellation"),
                _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => panic!("No live stream")
            }
        }
        assert!(service::has_session_for_test());
        println!("request_to_cancel_on_delta_ms={}",cancel_at.elapsed().as_millis());
        pending.messages=vec![ChatMessage::text("user","Retorne somente a palavra GIRASSOL.")];
        pending.max_tokens=Some(32);
        let start=Instant::now();
        let next=provider.generate_stream_inner(pending,None,"test:chat").await.unwrap();
        assert!(next.tool_calls.is_empty());
        assert_eq!(next.content.trim().trim_matches('.').to_uppercase(),"GIRASSOL");
        println!("after_cancel_verified=true total_ms={}",start.elapsed().as_millis());
        let after=service::counts_for_test().await;
        println!("same_process={} cancellations={} pending={}",initial.0==after.0,after.1.saturating_sub(initial.1),after.2);
        assert_eq!(after,(initial.0,initial.1+1,0));
        super::super::forget_conversation("test:chat");
        assert!(!service::has_session_for_test());
        assert!(cached > 0, "The second round did not reuse the prompt");
        assert!(open_exact, "Unrestricted Foundation IRI was not preserved");
    });
}

// @ac foundation:AcceptanceCriterion_1798508675442
#[test]
fn agent_pages_preserve_the_native_and_splash_tool_contract() {
    let tools = crate::commands::chat::loop_tools::build_conversation_tools();
    let native = tools.iter().filter(|t| matches!(t.name.as_str(),"describe_individual"|"read_property_page"))
        .map(|t| Tool::new(&t.name, &t.description, t.input_schema.clone())).collect::<Vec<_>>();
    assert_eq!(native.len(), 2);
    for wire in [json!(native), wire_tools(&native)] {
        let schema = |name: &str| &wire.as_array().unwrap().iter().find(|t|
            t["function"]["name"] == name).unwrap()["function"]["parameters"];
        let first = schema("describe_individual");
        assert_eq!(first["properties"]["property_iris"]["items"]["type"],"string");
        assert!(first["properties"].get("include_metadata").is_some());
        for key in ["cursor","snapshot_tx","property_iri","individual_iri"] {
            assert!(first["properties"].get(key).is_none());
        }
        assert_eq!(first["properties"]["iris"]["items"]["type"],"string");
        assert_eq!(first["properties"]["reason"]["type"],"string");
        let page = schema("read_property_page");
        let expected = &tools.iter().find(|t| t.name == "read_property_page").unwrap().input_schema;
        assert_eq!(page["additionalProperties"], false);
        assert_eq!(page["required"], expected["required"]);
        assert_eq!(page["properties"]["paging"], expected["properties"]["paging"]);
        let modes = &page["properties"]["paging"]["anyOf"];
        assert_eq!(modes[0]["properties"]["cursor"]["properties"]["snapshot_tx"]["type"], "integer");
        assert_eq!(modes[1]["properties"]["text_ref"]["type"], "string");
        assert_eq!(modes[2]["properties"]["page_size"]["maximum"], 2000);
    }
}

// @solution foundation:Solution_1798560751913
#[test]
fn structured_question_preserves_strict_schema_and_accepts_legacy_text_frames() {
    use crate::commands::{chat, chat_storage::ContentBlock};
    let definition = chat::loop_tools::build_conversation_tools()
        .into_iter()
        .find(|t| t.name == "ask_question")
        .unwrap();
    let tools = [Tool::new(
        &definition.name,
        &definition.description,
        definition.input_schema,
    )];
    let wire = wire_tools(&tools);
    let function = &wire[0]["function"];
    assert_eq!(function["strict"], true);
    assert_eq!(function["parameters"], *tools[0].parameters());
    let schema = &function["parameters"];
    assert!(schema["required"]
        .as_array()
        .unwrap()
        .contains(&json!("options")));
    assert_eq!(
        schema["properties"]["options"]["type"],
        json!(["array", "null"])
    );
    assert_eq!(schema["additionalProperties"], false);

    let decode = |args: serde_json::Value| {
        let mut stream = Stream::default();
        let args = args.to_string();
        let (first, rest) = args.split_at(4);
        for frame in [
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"q1",
              "function":{"name":"ask_question","arguments":first}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,
              "function":{"arguments":rest}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5}}),
        ] {
            for byte in format!("data: {frame}\n\n").as_bytes() {
                stream
                    .push(&[*byte], |_| panic!("no partial text"))
                    .unwrap();
            }
        }
        stream.push(b"data: [DONE]\n\n", |_| panic!()).unwrap();
        stream.finish(&tools)
    };
    let text = json!({"type":"text","question":"Qual ação?","reason":"Escolher ação"});
    for value in [Some(json!(null)), Some(json!([])), None] {
        let mut args = text.clone();
        if let Some(v) = value {
            args["options"] = v;
        }
        let response = decode(args.clone()).unwrap();
        assert!(tools[0].accepts("ask_question", &args));
        let blocks = chat::response_content_to_blocks("", &response.tool_calls, &[]).unwrap();
        let [ContentBlock::ToolUse {
            id,
            name,
            input,
            reason,
        }] = blocks.as_slice()
        else {
            panic!("one complete question expected")
        };
        assert_eq!(id, "q1");
        assert_eq!(name, "ask_question");
        assert_eq!(*input, json!({"type":"text","question":"Qual ação?"}));
        assert_eq!(reason.as_deref(), Some("Escolher ação"));
    }
    for key in ["question", "type", "reason"] {
        let mut incomplete = text.clone();
        incomplete.as_object_mut().unwrap().remove(key);
        assert!(decode(incomplete).is_err(), "{key}");
    }
    for mode in ["single", "multi", "unknown"] {
        let mut other = text.clone();
        other["type"] = json!(mode);
        assert!(decode(other).is_err(), "{mode}");
    }
    let unrelated = Tool::new("other", "", schema.clone());
    assert!(!unrelated.accepts("other", &text));
    assert!(!unrelated.accepts("ask_question", &text));
    assert_eq!(wire, wire_tools(&tools));
}

// @solution foundation:Solution_1798562175571
#[test]
fn agent_paging_keeps_the_nested_object_on_the_splash_stream() {
    let page = crate::commands::chat::loop_tools::build_conversation_tools()
        .into_iter()
        .find(|t| t.name == "read_property_page")
        .unwrap();
    let tools = [Tool::new(&page.name, &page.description, page.input_schema)];
    let input = json!({"individual_iri":"test:i","property_iri":"test:p","reason":"Ler página",
        "paging":{"mode":"text","text_ref":"test:preview","start_line":1,"end_line":null,"find":"ação","page":null}});
    let frame = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"p1",
        "function":{"name":page.name,"arguments":input.to_string()}}]},"finish_reason":"tool_calls"}]});
    let mut stream = Stream::default();
    for b in format!("data: {frame}\n\ndata: [DONE]\n").bytes() {
        stream
            .push(&[b], |_| panic!("unexpected public text"))
            .unwrap();
    }
    let reply = stream.finish(&tools).unwrap();
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.tool_calls[0].input, input);
}
