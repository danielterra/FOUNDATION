use super::*;

struct FixtureResident(ResidentModel);

impl Drop for FixtureResident {
    fn drop(&mut self) {
        clear_session_kv_cache();
        self.0.take();
    }
}

#[test]
#[ignore = "Opt-in E4B synthetic tool-loop benchmark; set V22_GEMMA_BENCH_MODEL"]
fn nova_profile_fresh_class_reads() {
    run_nova_profile_fresh_class_reads(false);
}

#[test]
#[ignore = "Opt-in E4B objective-scoped tool-loop benchmark; set V22_GEMMA_BENCH_MODEL"]
fn nova_objective_fresh_class_reads() {
    run_nova_profile_fresh_class_reads(true);
}

fn run_nova_profile_fresh_class_reads(scoped: bool) {
    use std::collections::BTreeSet;
    let path = std::env::var("V22_GEMMA_BENCH_MODEL").expect("explicit model path required");
    let path = benchmark_model_path(std::path::Path::new(&path)).unwrap();
    let excluded = [
        "define_class",
        "define_property",
        "retract_class",
        "retract_property",
        "restore_class",
        "restore_property",
    ];
    let tools: Vec<_> = crate::commands::chat::loop_tools::build_conversation_tools()
        .into_iter()
        .filter(|tool| {
            !tool.name.starts_with("datasync_") && !excluded.contains(&tool.name.as_str())
        })
        .collect();
    assert_eq!(tools.len(), 26);
    let targets = [
        ("fixture:Amber", "âmbar-731"),
        ("fixture:Cobalt", "cobalto-482"),
    ];
    let mut turns = vec![("user", MessageContent::Text(
        "Consulte agora o esquema de fixture:Amber e fixture:Cobalt com describe_class. Use reason em cada chamada. Em uma frase, informe o rótulo de cada classe.".into()
    ))];
    let mut seen = BTreeSet::new();
    let mut resident = FixtureResident(None);
    let mut final_text = None;
    for round in 0..3 {
        let system = "Responda em português brasileiro. Use resultados de ferramentas, sem inventar.";
        let (messages, session) = if scoped {
            let mut request = GenerateRequest {
                messages: turns.iter().map(|(role, content)| match content {
                    MessageContent::Text(text) => ChatMessage::text(*role, text.clone()),
                    MessageContent::ContentBlocks(blocks) => ChatMessage::with_blocks(*role, blocks.clone()),
                }).collect(),
                max_tokens: Some(BENCH_OUTPUT_TOKENS), temperature: None,
                system: Some(system.into()), blackboard_context: None, tools: Some(tools.clone()),
                supports_web_tools: false, thinking: None, tool_choice: None,
            };
            crate::ai::objective_context::prepare(
                &mut request, &["A".into(), "B".into()],
                r#"[{"id":"A"},{"id":"B"},{"id":"C"}]"#, "fixture:nova",
            ).unwrap();
            let (policy, focus) = crate::ai::objective_context::cache_scope(&request.messages).unwrap();
            let session = SessionCacheKey {
                profile: "/synthetic/profile-fixture.sqlite".into(),
                agent_iri: "fixture:nova".into(),
                conversation_iri: "fixture:profile-loop".into(),
                focus: Some(focus.into()), policy: Some(policy.into()), thinking: false,
            };
            let history = LocalHistory::new(request.system, &format_tools_for_prompt(&tools), &request.messages);
            (history.render(context_window::Window { start: 0, summary: false }), session)
        } else {
            (build_turns(system, &tools, turns.clone()), SessionCacheKey {
                profile: "/synthetic/profile-fixture.sqlite".into(),
                agent_iri: "fixture:nova".into(),
                conversation_iri: "fixture:profile-loop".into(),
                focus: None, policy: None, thinking: false,
            })
        };
        let started = Instant::now();
        let mut raw = String::new();
        let mut stream = StreamProcessor::new();
        let mut public_text = String::new();
        let mut first_public = None;
        let stats = run_inference_for_session(
            &mut resident.0,
            &path,
            &messages,
            BENCH_OUTPUT_TOKENS,
            InferenceOptions {
                cache_key: Some(&session),
                deterministic: true,
                ..InferenceOptions::default()
            },
            || false,
            |piece| {
                let (visible, _) = stream.feed(&piece);
                if let Some(visible) = visible {
                    if !visible.trim().is_empty() {
                        first_public.get_or_insert_with(|| started.elapsed());
                    }
                    public_text.push_str(&visible);
                }
                raw.push_str(&piece);
                true
            },
        )
        .unwrap();
        let calls = parse_all_tool_calls_from_output(&raw);
        if let Some(tail) = stream.flush_pending_text() {
            if !tail.trim().is_empty() {
                first_public.get_or_insert_with(|| started.elapsed());
            }
            public_text.push_str(&tail);
        }
        let blocks =
            crate::commands::chat::response_content_to_blocks(&public_text, &calls, &[]).unwrap();
        println!("PROFILE_FIXTURE round={round} prompt={} cached={} generated={} calls={} elapsed_ms={} ttft_ms={:?} first_public_ms={:?}",
            stats.prompt_tokens, stats.cached_prompt_tokens, stats.completion_tokens, calls.len(),
            started.elapsed().as_millis(), stats.ttft.map(|t| t.as_millis()), first_public.map(|t| t.as_millis()));
        if calls.is_empty() {
            final_text = Some(public_text);
            break;
        }
        let mut results = Vec::new();
        for block in &blocks {
            let crate::commands::chat_storage::ContentBlock::ToolUse {
                id,
                name,
                input,
                reason,
            } = block
            else {
                continue;
            };
            assert_eq!(name, "describe_class");
            assert!(
                reason.as_ref().is_some_and(|r| !r.trim().is_empty()),
                "missing reason"
            );
            let iris = input["iris"].as_array().expect("iris array");
            assert!(!iris.is_empty());
            let mut classes = Vec::new();
            for iri in iris {
                let iri = iri.as_str().expect("IRI string");
                let (_, label) = targets
                    .iter()
                    .find(|(target, _)| *target == iri)
                    .expect("unexpected IRI");
                assert!(seen.insert(iri.to_string()), "duplicate lookup");
                classes.push(serde_json::json!({"iri": iri, "label": label}));
            }
            results.push(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: serde_json::json!({"success": true, "result": {"classes": classes}, "error": null}),
                is_error: Some(false),
            });
        }
        assert!(!results.is_empty());
        let msg = crate::commands::chat_storage::AIConversationMessage {
            tool_result_refs: Vec::new(),
            iri: "fixture:assistant".into(),
            role: "assistant".into(),
            content: blocks,
            timestamp: 0,
            token_count: None,
            model: None,
            stop_reason: None,
            input_tokens: None,
            output_tokens: None,
        };
        let api_msg = crate::commands::chat::message_to_api_format(&msg);
        turns.push(("assistant", api_msg.content));
        turns.push(("user", MessageContent::ContentBlocks(results)));
    }
    drop(resident);
    let text = final_text.expect("no final response within three generations");
    assert_eq!(seen.len(), 2);
    assert!(
        targets.iter().all(|(_, label)| text.contains(label)),
        "missing fresh labels: {text}"
    );
    assert!(
        !text.contains("<|")
            && !text.contains("<end_of_turn>")
            && !text.contains("<start_of_turn>")
    );
}

// This opt-in test does not use application data or a provider connection.
#[test]
#[ignore = "Opt-in E4B scoped-cache benchmark; set V22_GEMMA_BENCH_MODEL"]
fn nova_objective_cache_returns_to_prior_scope() {
    let path = std::env::var("V22_GEMMA_BENCH_MODEL").expect("explicit model path required");
    let path = benchmark_model_path(std::path::Path::new(&path)).unwrap();
    let mut resident = FixtureResident(None);
    let mut prior_a_cached = false;
    for round in 0..12 {
        let focus = if round % 2 == 0 { "A" } else { "B" };
        let label = if focus == "A" { "âmbar-731" } else { "cobalto-482" };
        // C is global, and changes only in the dynamic tail.
        let c_state = if round < 4 { "aguardando" } else { "concluído" };
        let mut request = GenerateRequest {
            messages: vec![ChatMessage::text("user", format!(
                "Fato do objetivo {focus}: o rótulo é {label}. Qual é o rótulo do objetivo {focus}?"
            ))],
            max_tokens: Some(128), temperature: None,
            system: Some("Responda em português usando somente o fato fornecido.".into()),
            blackboard_context: None, tools: None, supports_web_tools: false,
            thinking: None, tool_choice: None,
        };
        let index = serde_json::json!([
            {"id":"A"}, {"id":"B"}, {"id":"C","state":c_state}
        ]).to_string();
        crate::ai::objective_context::prepare(&mut request, &[focus.into()], &index, "fixture:nova").unwrap();
        let (policy, scope) = crate::ai::objective_context::cache_scope(&request.messages).unwrap();
        let session = SessionCacheKey {
            profile: "/synthetic/profile-fixture.sqlite".into(),
            agent_iri: "fixture:nova".into(),
            conversation_iri: "fixture:objective-cache".into(),
            focus: Some(scope.into()),
            policy: Some(policy.into()), thinking: false,
        };
        let history = LocalHistory::new(request.system, "", &request.messages);
        let messages = history.render(context_window::Window { start: 0, summary: false });
        let started = Instant::now();
        let mut text = String::new();
        let stats = run_inference_for_session(
            &mut resident.0, &path, &messages, 128,
            InferenceOptions { cache_key: Some(&session), deterministic: true, ..InferenceOptions::default() },
            || false, |piece| { text.push_str(&piece); true },
        ).unwrap();
        let admitted = SESSION_KV_CACHE.lock().unwrap_or_else(|p| p.into_inner())
            .as_ref().is_some_and(|entry| entry.key == session);
        println!("OBJECTIVE_CACHE round={round} focus={focus} admitted={admitted} prompt={} reused={} new={} allocated={} elapsed_ms={} ttft_ms={:?}",
            stats.prompt_tokens, stats.cached_prompt_tokens,
            stats.prompt_tokens.saturating_sub(stats.cached_prompt_tokens),
            stats.context_tokens, started.elapsed().as_millis(), stats.ttft.map(|t| t.as_millis()));
        assert!(text.contains(label), "missing synthetic scoped value: {text}");
        let other = if focus == "A" { "cobalto-482" } else { "âmbar-731" };
        assert!(!text.contains(other), "cross-scope synthetic value");
        if round >= 2 && admitted && (focus != "A" || prior_a_cached) {
            assert!(stats.cached_prompt_tokens > 0, "resident scope did not reuse prefix");
        }
        if focus == "A" { prior_a_cached = admitted; }
    }
}
