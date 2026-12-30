use super::*;
use crate::ai::{
    local::LocalProvider,
    openai_responses::OpenAIResponsesProvider,
    providers::{ClaudeProvider, OpenRouterProvider},
};
use serde_json::json;

#[test]
fn native_pdf_budget_counts_content_not_encoded_binary() {
    use base64::Engine;
    use lopdf::{dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"
    });
    let contents = doc.add_object(Stream::new(dictionary! {},
        b"BT /F1 12 Tf 10 10 Td (MARKER_PAGE_731) Tj ET".to_vec()));
    let binary: Vec<u8> = (0..200_000).map(|n| ((n * 73 + n / 7) % 256) as u8).collect();
    let image = doc.add_object(Stream::new(dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => 200_000,
        "Height" => 1, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8
    }, binary));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => contents,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font },
            "XObject" => dictionary! { "Im1" => image } }
    });
    doc.objects.insert(pages, Object::Dictionary(dictionary! {
        "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1
    }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let uri = format!("data:application/pdf;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes));
    let file = json!({"type":"input_file","filename":"document.pdf","file_data":uri});
    let wire = json!({"input":[
        {"role":"user","content":[file.clone()]},
        {"type":"function_call_output","call_id":"page-731","output":[file.clone()]},
        {"type":"function_call","arguments":uri},
        {"role":"user","content":[{"type":"input_text","text":uri}]}
    ]});
    let mut envelope = wire.clone();
    let mut cache = std::collections::HashMap::new();
    let count = measure_responses_pdfs(&mut envelope, &mut cache);
    assert!((4_000..4_100).contains(&count));
    assert_eq!(cache.len(), 1);
    assert_eq!(envelope["input"][0]["content"][0]["file_data"], "");
    assert_eq!(envelope["input"][1]["output"][0]["file_data"], "");
    assert_eq!(envelope["input"][2]["arguments"], wire["input"][2]["arguments"]);
    assert_eq!(envelope["input"][3], wire["input"][3]);
    assert_eq!(wire["input"][0]["content"][0], file);
    assert!(wire.to_string().len() > 200_000);
    assert!(envelope.to_string().len() > 200_000); // Unrelated text remains fully counted.
    let mut pdf_only = json!({"input":[{"role":"user","content":[file]}]});
    assert_eq!(measure_responses_pdfs(&mut pdf_only, &mut cache) * 2, count);
    assert!(pdf_only.to_string().len() < 1_000);
}

#[test]
fn textless_pdf_uses_nonzero_fallback_estimate() {
    use lopdf::{dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let contents = doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => contents,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()]
    });
    doc.objects.insert(pages, Object::Dictionary(dictionary! {
        "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1
    }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    assert!(crate::commands::estimate_native_pdf_tokens(&bytes) >= 2_000);
}

fn adapters() -> Vec<AiProvider> {
    vec![
        AiProvider::OpenAIResponses(OpenAIResponsesProvider::new(
            String::new(),
            "fixture".into(),
            30,
        )),
        AiProvider::Claude(ClaudeProvider::with_model(
            String::new(),
            "fixture".into(),
            30,
        )),
        AiProvider::OpenRouter(OpenRouterProvider::with_model(
            String::new(),
            "https://openrouter.ai/api/v1".into(),
            "fixture".into(),
            Vec::new(),
            30,
        )),
        AiProvider::Local(LocalProvider::new("fixture.gguf".into())),
    ]
}

fn request() -> GenerateRequest {
    GenerateRequest {
        system: Some("Only verified work.".into()),
        tools: Some(
            crate::ai::functions::get_tool_definitions()
                .into_iter()
                .filter(|t| t.name == "read_property_page" || t.name == "search")
                .collect(),
        ),
        thinking: Some(crate::ai::ThinkingConfig::Adaptive),
        max_tokens: Some(512),
        temperature: None,
        tool_choice: None,
        supports_web_tools: false,
        blackboard_context: None,
        messages: vec![ChatMessage::text(
            "user",
            "Verify the records for test:Alpha.",
        )],
    }
}

fn pair(r: &mut GenerateRequest, i: usize, name: &str, text: &str, error: bool) {
    let id = format!("call{i}");
    r.messages.push(ChatMessage::with_blocks(
        "assistant",
        vec![ContentBlock::ToolUse {
            id: id.clone(),
            name: name.into(),
            input: json!({"reason":"fixture"}),
        }],
    ));
    let mut m = ChatMessage::with_blocks(
        "user",
        vec![ContentBlock::ToolResult {
            tool_use_id: id.clone(),
            content: json!(text),
            is_error: Some(error),
        }],
    );
    m.tool_result_refs
        .push((id, format!("anthropic:ToolResultBlock_123_{i}")));
    r.messages.push(m);
}
fn budget(input: u32) -> Budget {
    Budget {
        preference: None,
        limits: Limits {
            input: Some(input),
            ..Default::default()
        },
    }
}
fn view(r: &GenerateRequest) -> String {
    serde_json::to_string(
        &r.messages
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

#[test]
fn separate_shared_unknown_and_route_bounds() {
    let mut b = Budget {
        preference: Some(120000),
        limits: Default::default(),
    };
    assert_eq!(b.input(64000).unwrap(), (120000, None));
    b.limits.input = Some(150000);
    assert_eq!(b.input(64000).unwrap(), (120000, Some(150000)));
    b.limits.shared = Some(180000);
    assert_eq!(b.input(64000).unwrap(), (116000, Some(116000)));
    b.limits = b.limits.constrain(Limits {
        input: Some(80000),
        output: Some(4096),
        shared: None,
    });
    assert!(b.input(64000).is_err());
    assert_eq!(b.input(4096).unwrap(), (80000, Some(80000)));
    b.limits.shared = Some(4096);
    assert!(b.input(4096).is_err());
}

#[test]
fn full_request_and_confirmed_reads_fit_every_adapter_with_replay() {
    let mut r = request();
    let data = json!({"total":45,"snapshot_tx":12,"records":" abcdef".repeat(5200)}).to_string();
    pair(&mut r, 0, "search", &data, false);
    pair(&mut r, 1, "search", &data, false);
    pair(&mut r, 2, "delegate_task", "receipt#123", false);
    pair(&mut r, 3, "assert_individual", "validation failed", true);
    let original = view(&r);
    for p in adapters() {
        for stream in [true, false] {
            let mut attempt = r.clone();
            let meter = Meter::new(&p, stream);
            let stats = admit(&p, &mut attempt, budget(6000), stream).unwrap();
            assert_eq!(stats.pages, 2);
            assert!(stats.before > 6000 && stats.after < 5700);
            assert_eq!(stats.after, meter.measure(&attempt).unwrap());
            assert_eq!(attempt.messages.len(), r.messages.len());
            let wire = view(&attempt);
            for fact in [
                "test:Alpha",
                "read_property_page",
                "ToolResultBlock_123_0",
                "ToolResultBlock_123_1",
                "total",
                "snapshot_tx",
                "receipt#123",
                "validation failed",
            ] {
                assert!(wire.contains(fact), "{fact}");
            }
            let mut replay = r.clone();
            admit(&p, &mut replay, budget(6000), stream).unwrap();
            assert_eq!(view(&replay), wire);
            assert_eq!(
                admit(&p, &mut attempt, budget(6000), stream).unwrap().pages,
                0
            );
            assert_eq!(view(&r), original);
        }
    }
}

#[test]
fn no_replay_no_unsafe_evidence_or_permission_fallback() {
    let provider = adapters().remove(0);
    for mode in ["no_ref", "no_tool", "duplicate", "error", "write", "page"] {
        let mut r = request();
        pair(
            &mut r,
            0,
            match mode {
                "write" => "assert_individual",
                "page" => "read_property_page",
                _ => "search",
            },
            &" evidence".repeat(6800),
            mode == "error",
        );
        if mode == "no_ref" {
            r.messages[2].tool_result_refs.clear();
        }
        if mode == "duplicate" {
            r.messages.push(r.messages[2].clone());
        }
        if mode == "no_tool" {
            r.tools = None;
        }
        if mode == "page" {
            if let MessageContent::ContentBlocks(blocks) = &mut r.messages[1].content {
                if let ContentBlock::ToolUse { input, .. } = &mut blocks[0] {
                    *input = json!({"property_iri":"anthropic:resultContent"});
                }
            }
        }
        let original = view(&r);
        assert!(
            admit(&provider, &mut r, budget(4000), true)
                .unwrap_err()
                .contains("no_further_safe_projection"),
            "{mode}"
        );
        assert_eq!(view(&r), original);
        let soft = Budget {
            preference: Some(4000),
            ..Default::default()
        };
        assert!(admit(&provider, &mut r, soft, true).is_ok());
        assert_eq!(view(&r), original);
    }
}

#[test]
fn prior_decision_and_pending_confirmation_survive_real_serialization() {
    let p = adapters().remove(0);
    let mut req = request();
    req.messages = vec![
        ChatMessage::text(
            "user",
            format!("Decision A {} pending B", " archive".repeat(12000)),
        ),
        ChatMessage::text("assistant", "Accepted scope test:Previous"),
        ChatMessage::text("user", "Prepare action C"),
        ChatMessage::text("assistant", "Confirm C?"),
        ChatMessage::text("user", "ok"),
    ];
    crate::ai::objective_context::attach_index(
        &mut req,
        &[],
        "[]",
        "fixture:A",
        "fixture:C",
        &[],
        None,
    );
    req.blackboard_context = Some(" optional".repeat(5000));
    let report = admit(&p, &mut req, budget(4500), true).unwrap();
    assert_eq!(report.turns, 1);
    assert!(report.optional_removed);
    for x in [
        "Decision A",
        "pending B",
        "test:Previous",
        "Prepare action C",
        "Confirm C?",
        "ok",
    ] {
        assert!(view(&req).contains(x));
    }
    assert!(req.messages.last().unwrap().is_context_continuation);
}

#[test]
fn compare_projection_cost_without_inference() {
    let p = adapters().remove(0);
    let mut request = request();
    pair(&mut request, 0, "search", &" registro".repeat(6500), false);
    let mut old = Vec::new();
    let mut new = Vec::new();
    for i in 0..21 {
        let mut copy = request.clone();
        let t = Instant::now();
        let _ = std::hint::black_box(crate::ai::objective_context::estimate(&copy));
        let old_us = t.elapsed().as_micros();
        let t = Instant::now();
        let report = admit(&p, &mut copy, budget(4500), true).unwrap();
        let new_us = t.elapsed().as_micros();
        assert!(report.pages == 1 && report.after < report.before);
        if i > 0 {
            old.push(old_us);
            new.push(new_us);
        }
    }
    old.sort();
    new.sort();
    eprintln!("context synthetic debug n=20 old_estimate_us p50={} p95={} admission_projection_recount_us p50={} p95={}",old[9],old[18],new[9],new[18]);
}

#[tokio::test]
async fn durable_result_reloads_and_pages_without_replaying_effects() {
    use crate::ai::functions::{execute_agent_read, ToolCall};
    use crate::commands::chat_storage::{
        create_message, create_message_with_result_refs, create_user_message,
        load_conversation_history_preserving_turns, ContentBlock as Stored,
    };
    use crate::owl::DbExecutor;
    let conversation = "test:conversation";
    // Use the same ontology (including the ingestion hook) as a fresh installation.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("messages.db");
    let open = || {
        crate::eavto::connection::initialize_db_with_emit_deferred(
            &path,
            None::<fn(&str, serde_json::Value)>,
        )
        .unwrap()
    };
    let mut conn = open();
    crate::owl::seed_icon_library(&mut conn);
    crate::core_ontology::ingestion::sync_schema(&mut conn).unwrap();
    crate::owl::assert_raw_triples(
        &mut conn,
        &[crate::owl::Triple::new(
            conversation,
            "rdf:type",
            crate::owl::Object::Iri("foundation:AIConversation".into()),
        )],
        "test",
    )
    .unwrap();
    let db = DbExecutor::new(conn, path.clone());
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(3));
    let source = " registro São 🧭".repeat(1700);
    create_user_message(&db, conversation, "consult the synthetic table")
        .await
        .unwrap();
    pause().await;
    create_message(
        &db,
        conversation,
        "assistant",
        vec![Stored::ToolUse {
            id: "r1".into(),
            name: "search".into(),
            input: json!({"query":"synthetic"}),
            reason: None,
        }],
        Some("fixture"),
        Some("tool_use"),
        None,
    )
    .await
    .unwrap();
    pause().await;
    let (_, refs) = create_message_with_result_refs(
        &db,
        conversation,
        "user",
        vec![Stored::ToolResult {
            tool_use_id: "r1".into(),
            content: source.clone(),
            is_error: Some(false),
            duration_ms: Some(70),
        }],
    )
    .await
    .unwrap();
    assert_eq!(refs.len(), 1);
    let block = refs[0].1.clone();
    drop(db);
    let db = DbExecutor::new(open(), path.clone());
    let p = adapters().remove(0);
    for _ in 0..2 {
        let (history, _) = load_conversation_history_preserving_turns(&db, conversation, 50_000)
            .await
            .unwrap();
        let mut r = request();
        r.messages = history
            .iter()
            .map(crate::commands::chat::message_to_api_format)
            .collect();
        assert!(view(&r).contains("São"));
        let report = admit(&p, &mut r, budget(5000), true).unwrap();
        assert_eq!(report.pages, 1);
        assert!(view(&r).contains(&block));
        assert!(!view(&r).contains("São"));
    }
    let (reconstructed, pages) = db
        .read(move |conn| {
            let mut all = String::new();
            for page in 1..=50 {
                let call = ToolCall {
                    name: "read_property_page".into(),
                    arguments: json!({
                        "individual_iri":block,"property_iri":"anthropic:resultContent",
                        "paging":{"mode":"legacy","page":page,"page_size":2000,"value_index":0}
                    }),
                };
                let r = execute_agent_read(conn, &call, false);
                assert!(r.success, "{:?}", r.error);
                let data = r.result.unwrap();
                all.push_str(data["value"].as_str().unwrap());
                if data["has_next_page"] == false {
                    return Ok((all, page));
                }
            }
            Err("Missing final page".into())
        })
        .await
        .unwrap();
    assert_eq!(source, reconstructed);
    assert!(pages > 1);
}
