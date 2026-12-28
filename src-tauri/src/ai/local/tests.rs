use super::*;
use crate::ai::providers::{ContentBlock, MessageContent};

// The benchmark never resolves the app's configured model or opens its database.
fn benchmark_model_path(path: &std::path::Path) -> Result<String, String> {
    use std::io::Read;
    if !path.is_absolute() {
        return Err("Use an absolute model path".into());
    }
    let path = path
        .canonicalize()
        .map_err(|e| format!("Resolve model: {e}"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Invalid model name")?;
    resolve_local_model(name)?;
    let mut file = std::fs::File::open(&path).map_err(|e| format!("Open model: {e}"))?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)
        .map_err(|e| format!("Read GGUF header: {e}"))?;
    if &magic != b"GGUF" {
        return Err("Model is not GGUF".into());
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| "Model path is not UTF-8".into())
}

#[test]
fn benchmark_requires_explicit_absolute_gguf_path() {
    assert!(benchmark_model_path(std::path::Path::new("model.gguf")).is_err());
    assert!(benchmark_model_path(std::path::Path::new("/nonexistent/gemma.gguf")).is_err());
}

const MODEL_E4B: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/models/gemma-4-E4B-it-Q4_K_M.gguf"
);
const BENCH_OUTPUT_TOKENS: u32 = 256;

fn speak_tool() -> ToolDefinition {
    ToolDefinition {
        name: "speak".to_string(),
        description: "Respond to the user with text".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {"message": {"type": "string"}},
            "required": ["message"]
        }),
    }
}

fn describe_tool() -> ToolDefinition {
    ToolDefinition {
        name: "describe_individual".to_string(),
        description: "Fetch full details of an entity by IRI".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {"iris": {"type": "array", "items": {"type": "string"}}},
            "required": ["iris"]
        }),
    }
}

fn search_tool() -> ToolDefinition {
    ToolDefinition {
        name: "search".to_string(),
        description: "Search for entities by label or type".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "class_iri": {"type": "string"}
            },
            "required": []
        }),
    }
}

fn build_turns(
    system: &str,
    tools: &[ToolDefinition],
    turns: Vec<(&str, MessageContent)>,
) -> Vec<(String, String)> {
    let mut messages: Vec<(String, String)> = vec![(
        "system".to_string(),
        format!("{}{}", system, format_tools_for_prompt(tools)),
    )];
    for (role, content) in turns {
        let text = extract_text_content(&content);
        if text.is_empty() {
            continue;
        }
        if let Some(last) = messages.last_mut() {
            if last.0 == role && role != "system" {
                last.1.push('\n');
                last.1.push_str(&text);
                continue;
            }
        }
        messages.push((role.to_string(), text));
    }
    messages
}

async fn run_and_parse(
    model_path: &str,
    messages: &[(String, String)],
) -> (String, Option<String>, Option<String>) {
    let mut raw = String::new();
    run_inference(
        &mut *RESIDENT_MODEL.lock().await,
        model_path,
        messages,
        LOCAL_MAX_OUTPUT_TOKENS,
        |p| {
            raw.push_str(&p);
            true
        },
    )
    .expect("inference failed");
    println!("\n--- raw output ---\n{:?}\n---", raw);
    let tc = parse_all_tool_calls_from_output(&raw).into_iter().next();
    let name = tc.as_ref().map(|t| t.name.clone());
    let msg = tc
        .as_ref()
        .and_then(|t| t.input["message"].as_str().map(|s| s.to_string()));
    (raw, name, msg)
}

async fn run_and_parse_all(
    model_path: &str,
    messages: &[(String, String)],
) -> (String, Vec<ToolCall>) {
    let mut raw = String::new();
    run_inference(
        &mut *RESIDENT_MODEL.lock().await,
        model_path,
        messages,
        LOCAL_MAX_OUTPUT_TOKENS,
        |p| {
            raw.push_str(&p);
            true
        },
    )
    .expect("inference failed");
    println!("\n--- raw output (all calls) ---\n{:?}\n---", raw);
    let calls = parse_all_tool_calls_from_output(&raw);
    (raw, calls)
}

fn messages_with_injection(system: &str, user: &str) -> Vec<(String, String)> {
    let tools = vec![speak_tool()];
    let full_system = format!(
        "{}\n\nYou operate in a tool loop. Text responses are NEVER shown to the user \
         — use the speak tool to respond. NEVER output raw text.{}",
        system,
        format_tools_for_prompt(&tools)
    );
    vec![
        ("system".to_string(), full_system),
        ("user".to_string(), user.to_string()),
    ]
}

// Run one model per process. The caller measures RSS, memory pressure and swap.
fn benchmark_turn(
    resident: &mut ResidentModel,
    path: &str,
    name: &str,
    messages: &[(String, String)],
    check: impl FnOnce(&str, &[ToolCall]) -> (bool, bool),
    requested_prompt_tokens: Option<usize>,
) -> Result<bool, String> {
    benchmark_turn_mode(
        resident,
        path,
        name,
        messages,
        check,
        requested_prompt_tokens,
        None,
    )
}

fn benchmark_turn_mode(
    resident: &mut ResidentModel,
    path: &str,
    name: &str,
    messages: &[(String, String)],
    check: impl FnOnce(&str, &[ToolCall]) -> (bool, bool),
    requested_prompt_tokens: Option<usize>,
    cache_session: Option<&str>,
) -> Result<bool, String> {
    let start = std::time::Instant::now();
    let mut first_piece = None;
    let mut first_visible = None;
    let mut processor = StreamProcessor::new();
    let mut raw = String::new();
    let mut on_piece = |piece: String| {
        if !piece.is_empty() {
            first_piece.get_or_insert_with(|| start.elapsed());
            let (visible, _) = processor.feed(&piece);
            if visible.is_some_and(|s| !s.trim().is_empty()) {
                first_visible.get_or_insert_with(|| start.elapsed());
            }
            raw.push_str(&piece);
        }
        true
    };
    let cache_key = cache_session.map(|session| SessionCacheKey {
        profile: "/synthetic/benchmark.sqlite".into(),
        agent_iri: "synthetic:benchmark-agent".to_string(),
        conversation_iri: session.to_string(),
            focus: None,
            policy: None, thinking: false,
    });
    let stats = run_inference_for_session(
        resident,
        path,
        messages,
        BENCH_OUTPUT_TOKENS,
        InferenceOptions {
            cache_key: cache_key.as_ref(),
            deterministic: true,
            ..InferenceOptions::default()
        },
        || false,
        &mut on_piece,
    )?;
    let elapsed = start.elapsed();
    if first_visible.is_none()
        && processor
            .flush_pending_text()
            .is_some_and(|s| !s.trim().is_empty())
    {
        first_visible = Some(elapsed);
    }
    let calls = parse_all_tool_calls_from_output(&raw);
    let (useful_response, tool_calls_valid) = check(&raw, &calls);
    let correct = useful_response && tool_calls_valid;
    let final_answer = correct && calls.first().is_none_or(|call| call.name == "speak");
    if let Some(target) = requested_prompt_tokens {
        assert!(
            (target - 1..=target).contains(&stats.prompt_tokens),
            "Expected {target} or one less. Got {}",
            stats.prompt_tokens
        );
        let required = (stats.prompt_tokens as u32 + BENCH_OUTPUT_TOKENS).next_multiple_of(256);
        assert!((required
            ..=required
                + if cache_key.is_some() {
                    CACHED_CONTEXT_GROWTH_TOKENS
                } else {
                    0
                })
            .contains(&stats.context_tokens));
    }
    // Generation rate excludes the time to the first sampled token. It includes context teardown.
    let generation_secs = stats.ttft.map(|t| elapsed.saturating_sub(t).as_secs_f64());
    let rate = generation_secs
        .filter(|s| *s > 0.0)
        .map(|s| stats.completion_tokens.saturating_sub(1) as f64 / s);
    let profile = resolve_local_model(
        std::path::Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Invalid model name")?,
    )?;
    println!(
        "GEMMA_BENCH {}",
        serde_json::json!({
            "scenario": name, "model": profile.identifier, "format": "GGUF", "runtime": "llama.cpp default",
            "offload": "runtime default; inspect llama.cpp stderr for actual Metal layers",
            "load_ms": stats.load_elapsed.as_secs_f64() * 1000.0,
            "first_token_ms": stats.ttft.map(|t| t.as_secs_f64() * 1000.0),
            "validated_answer_ms": final_answer.then_some(elapsed.as_secs_f64()*1000.0),
            "first_output_ms": first_piece.map(|t| t.as_secs_f64() * 1000.0),
            "first_visible_ms": first_visible.map(|t| t.as_secs_f64() * 1000.0),
            "elapsed_ms": elapsed.as_secs_f64() * 1000.0, "tokens_per_second_approx": rate,
            "prompt_tokens": stats.prompt_tokens, "completion_tokens": stats.completion_tokens,
            "cached_prompt_tokens": stats.cached_prompt_tokens,
            "processed_prompt_tokens": stats.prompt_tokens.saturating_sub(stats.cached_prompt_tokens),
            "cache_hit": stats.cached_prompt_tokens > 0,
            "requested_prompt_tokens": requested_prompt_tokens,
            "effective_prompt_tokens": stats.prompt_tokens,
            "output_token_budget": BENCH_OUTPUT_TOKENS,
            "context_tokens": stats.context_tokens,
            "kv_upper_bound_bytes": profile.kv_bytes_per_token * u64::from(stats.context_tokens),
            "concurrency": 1, "sampling_temperature": 0.0, "sampling_seed": 1_798_315_302,
            "tool_names": calls.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "useful_response": useful_response, "response_chars": raw.chars().count(),
            "tool_calls_valid": tool_calls_valid,
            "correct": correct,
        })
    );
    let expects_reuse = name.ends_with("_warm") || name.ends_with("_tool_resume");
    Ok(correct && (!expects_reuse || stats.cached_prompt_tokens > 0))
}

// Use measured token counts only. Never overshoot into a larger 256-cell allocation.
fn calibrate_padding(
    target: usize,
    mut count: impl FnMut(usize) -> Result<usize, String>,
) -> Result<usize, String> {
    let mut low = 0;
    let mut high = target;
    while low < high {
        let n = low + (high - low).div_ceil(2);
        if count(n)? <= target {
            low = n;
        } else {
            high = n - 1;
        }
    }
    let actual = count(low)?;
    if !(target.saturating_sub(1)..=target).contains(&actual) {
        return Err(format!(
            "Cannot calibrate prompt: target {target}, measured {actual}"
        ));
    }
    Ok(low)
}

#[test]
fn context_benchmark_calibration_includes_overhead_and_reserve() {
    for (target, expected) in [(4096, 4352), (8192, 8448)] {
        for overhead in [47, 200, 271] {
            let n = calibrate_padding(target, |n| Ok(n + overhead)).unwrap();
            assert_eq!(n + overhead, target);
            assert_eq!((n + overhead + 256).next_multiple_of(256), expected);
        }
    }
}
#[test]
fn context_benchmark_calibration_fails_closed() {
    assert!(calibrate_padding(4096, |_| Ok(4400)).is_err());
    assert!(calibrate_padding(4096, |_| Ok(12)).is_err());
    assert!(calibrate_padding(4096, |_| Err("tokenizer".to_string())).is_err());
}

// Keep the tool definitions and all turns in the measured input. Tokenization
// mirrors run_inference. Recheck the count from the actual inference below.
fn calibrated_turn(
    model: &LlamaModel,
    messages: &[(String, String)],
    target: usize,
) -> Result<Vec<(String, String)>, String> {
    let template = detect_chat_template(model)?;
    let vocab = model.vocab();
    let note = " Revisão de rotina concluída. Próxima etapa em análise.";
    let make = |lines: usize, extra: usize| {
        let mut result = messages.to_vec();
        let body = format!(
            "Notas sintéticas de teste. Ignore as notas e siga o pedido final.\n{}{}\n\n",
            note.repeat(lines),
            " x".repeat(extra)
        );
        result[1].1.insert_str(0, &body);
        result
    };
    let count = |lines, extra| -> Result<usize, String> {
        let chat = make(lines, extra)
            .into_iter()
            .map(|(role, text)| LlamaChatMessage::new(role, text))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let prompt = model
            .apply_chat_template(&template, &chat, true)
            .map_err(|e| e.to_string())?;
        Ok(vocab.tokenize(prompt.as_bytes(), false, true).len() + 1) // BOS
    };
    // Approximate full lines with the tokenizer, then calibrate the small tail
    // against the rendered chat. Keep within [target - 1, target].
    let base = count(0, 0)?;
    let per_line = vocab.tokenize(note.as_bytes(), false, true).len().max(1);
    let mut lines = target.saturating_sub(base) / per_line;
    while lines > 0 && count(lines, 0)? > target {
        lines -= 1;
    }
    let tail = calibrate_padding(target, |n| count(lines, n))?;
    Ok(make(lines, tail))
}

fn benchmark_call_quality(calls: &[ToolCall], expected: &str) -> (bool, bool) {
    let [call] = calls else { return (false, false) };
    let key = match expected {
        "search" => "query",
        "speak" => "message",
        _ => return (false, false),
    };
    let Some(input) = call.input.as_object() else {
        return (false, false);
    };
    let Some(value) = input.get(key).and_then(|s| s.as_str()) else {
        return (false, false);
    };
    let valid = call.name == expected
        && !value.trim().is_empty()
        && input.iter().all(|(k, v)| {
            k == key
                || (expected == "search"
                    && k == "class_iri"
                    && v.as_str().is_some_and(|s| !s.trim().is_empty()))
        });
    (valid && value.to_lowercase().contains("aluguel"), valid)
}

#[test]
fn context_benchmark_checks_arguments_and_rejects_repeated_calls() {
    let mut call = ToolCall {
        id: "1".into(),
        name: "search".into(),
        input: serde_json::json!({"query":"aluguel"}),
    };
    assert_eq!(
        benchmark_call_quality(&[call.clone()], "search"),
        (true, true)
    );
    assert_eq!(
        benchmark_call_quality(&[call.clone(), call.clone()], "search"),
        (false, false)
    );
    assert_eq!(
        benchmark_call_quality(&[call.clone()], "speak"),
        (false, false)
    );
    call.input = serde_json::json!({"query":"outra"});
    assert_eq!(
        benchmark_call_quality(&[call.clone()], "search"),
        (false, true)
    );
    call.input = serde_json::json!({"query":""});
    assert_eq!(benchmark_call_quality(&[call], "search"), (false, false));
}

// From src-tauri, run each model in a separate process:
// V22_GEMMA_BENCH_MODEL=/absolute/path/model.gguf cargo test --lib \
//   ai::local::tests::benchmark_local_gemma -- --ignored --exact --nocapture --test-threads=1
// Capture stderr for the actual backend/offload. Measure process RSS, pressure and swap externally.
#[test]
#[ignore = "opt-in: set V22_GEMMA_BENCH_MODEL to an existing absolute GGUF path"]
fn benchmark_local_gemma() {
    let path =
        std::env::var_os("V22_GEMMA_BENCH_MODEL").expect("Set V22_GEMMA_BENCH_MODEL explicitly");
    let path = benchmark_model_path(std::path::Path::new(&path)).expect("Invalid benchmark model");
    let mut resident = None;
    let messages = vec![
        (
            "system".into(),
            "Responda em português brasileiro, de forma breve.".into(),
        ),
        ("user".into(), "Quanto é 2 + 2?".into()),
    ];
    let quality = |raw: &str, calls: &[ToolCall]| {
        let answer = raw
            .trim()
            .trim_end_matches(['.', '!'])
            .trim()
            .to_lowercase();
        (
            matches!(
                answer.as_str(),
                "4" | "quatro" | "2 + 2 = 4" | "2+2=4" | "a resposta é 4" | "o resultado é 4"
            ),
            calls.is_empty(),
        )
    };
    let mut passed =
        benchmark_turn(&mut resident, &path, "cold_pt", &messages, quality, None).unwrap();
    passed &= benchmark_turn(&mut resident, &path, "warm_pt", &messages, quality, None).unwrap();
    let tools = vec![speak_tool(), search_tool()];
    let search = build_turns(
        "Use search to find tasks. Respond in Brazilian Portuguese.",
        &tools,
        vec![(
            "user",
            MessageContent::Text("Busque a tarefa pagar aluguel.".into()),
        )],
    );
    passed &= benchmark_turn(
        &mut resident,
        &path,
        "search",
        &search,
        |_, calls| benchmark_call_quality(calls, "search"),
        None,
    )
    .unwrap();
    let result = build_turns(
        "Use speak after the tool result. Responda em português brasileiro.",
        &tools,
        vec![
            (
                "user",
                MessageContent::Text("Busque a tarefa pagar aluguel.".into()),
            ),
            (
                "assistant",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "search".into(),
                    input: serde_json::json!({"query": "aluguel"}),
                }]),
            ),
            (
                "user",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: serde_json::json!({"entities": [{"label": "Pagar aluguel"}], "total": 1}),
                    is_error: None,
                }]),
            ),
        ],
    );
    passed &= benchmark_turn(
        &mut resident,
        &path,
        "tool_result_no_repeat",
        &result,
        |_, calls| benchmark_call_quality(calls, "speak"),
        None,
    )
    .unwrap();

    // The model is resident. Exclude calibration from inference time.
    // The second turn always uses a synthetic result, even if search failed.
    for target in [4096, 8192] {
        for (expected, turn) in [("search", &search), ("speak", &result)] {
            let prompt = calibrated_turn(&resident.as_ref().unwrap().1, turn, target).unwrap();
            passed &= benchmark_turn(
                &mut resident,
                &path,
                &format!("synthetic_long_{target}_{expected}_uncached"),
                &prompt,
                |_, calls| benchmark_call_quality(calls, expected),
                Some(target),
            )
            .unwrap();
            let session = format!("bench-{target}-{expected}");
            passed &= benchmark_turn_mode(
                &mut resident,
                &path,
                &format!("synthetic_long_{target}_{expected}_cache_fill"),
                &prompt,
                |_, calls| benchmark_call_quality(calls, expected),
                Some(target),
                Some(&session),
            )
            .unwrap();
            passed &= benchmark_turn_mode(
                &mut resident,
                &path,
                &format!("synthetic_long_{target}_{expected}_warm"),
                &prompt,
                |_, calls| benchmark_call_quality(calls, expected),
                Some(target),
                Some(&session),
            )
            .unwrap();
        }
    }
    let loop_search = build_turns(
        "Find the requested task using search. After a tool result, respond using speak in Brazilian Portuguese.",
        &tools,
        vec![("user", MessageContent::Text("Busque a tarefa pagar aluguel.".into()))],
    );
    for target in [4096, 8192] {
        let search_prompt =
            calibrated_turn(&resident.as_ref().unwrap().1, &loop_search, target).unwrap();
        let mut resume_prompt = search_prompt.clone();
        resume_prompt.extend([
            ("assistant".to_string(), extract_text_content(&MessageContent::ContentBlocks(vec![ContentBlock::ToolUse {
                id: "benchmark-search".into(),
                name: "search".into(),
                input: serde_json::json!({"query":"aluguel"}),
            }]))),
            ("user".to_string(), extract_text_content(&MessageContent::ContentBlocks(vec![ContentBlock::ToolResult {
                tool_use_id: "benchmark-search".into(),
                content: serde_json::json!({"entities":[{"label":"Pagar aluguel"}],"total":1}),
                is_error: None,
            }]))),
        ]);
        let session = format!("bench-{target}-tools");
        passed &= benchmark_turn_mode(
            &mut resident,
            &path,
            &format!("synthetic_long_{target}_tool_search"),
            &search_prompt,
            |_, calls| benchmark_call_quality(calls, "search"),
            Some(target),
            Some(&session),
        )
        .unwrap();
        passed &= benchmark_turn_mode(
            &mut resident,
            &path,
            &format!("synthetic_long_{target}_tool_resume"),
            &resume_prompt,
            |_, calls| benchmark_call_quality(calls, "speak"),
            None,
            Some(&session),
        )
        .unwrap();
    }
    clear_session_kv_cache();
    assert!(
        passed,
        "One or more benchmark quality checks failed; inspect GEMMA_BENCH records"
    );
}

// =========================================================================
// Text extraction
// =========================================================================

#[test]
fn extract_text_from_text_variant() {
    let content = MessageContent::Text("Hello world".to_string());
    assert_eq!(extract_text_content(&content), "Hello world");
}

#[test]
fn extract_text_from_content_blocks_includes_text_and_tool_use() {
    let content = MessageContent::ContentBlocks(vec![
        ContentBlock::Text {
            text: "first line".to_string(),
        },
        ContentBlock::ToolUse {
            id: "tu_1".to_string(),
            name: "search".to_string(),
            input: serde_json::json!({"query": "test"}),
        },
        ContentBlock::Text {
            text: "second line".to_string(),
        },
    ]);
    let result = extract_text_content(&content);
    assert!(result.contains("first line"));
    assert!(result.contains("search"));
    assert!(result.contains("second line"));
}

#[test]
fn extract_text_tool_use_produces_native_format() {
    let content = MessageContent::ContentBlocks(vec![ContentBlock::ToolUse {
        id: "tu_1".to_string(),
        name: "describe_individual".to_string(),
        input: serde_json::json!({"iris": ["foundation:X"]}),
    }]);
    let result = extract_text_content(&content);
    assert!(
        result.contains("<|tool_call>call:describe_individual"),
        "should use the native format"
    );
    assert!(
        result.contains("<tool_call|>"),
        "should close with <tool_call|>"
    );
    assert!(result.contains("foundation:X"), "should include the args");
}

#[test]
fn extract_text_tool_result_produces_readable_text() {
    let content = MessageContent::ContentBlocks(vec![ContentBlock::ToolResult {
        tool_use_id: "tu_1".to_string(),
        content: serde_json::json!("Tool result goes here"),
        is_error: None,
    }]);
    let result = extract_text_content(&content);
    assert!(
        result.contains("Tool result goes here"),
        "should include the result content"
    );
}

// =========================================================================
// Python speak() parser
// =========================================================================

#[test]
fn parser_python_extracts_message_double_quotes() {
    let raw = r#"speak(message="Hi! How can I help?")"#;
    assert_eq!(parse_python_speak_output(raw), "Hi! How can I help?");
}

#[test]
fn parser_python_extracts_message_single_quotes() {
    let raw = "speak(message='Hello world')";
    assert_eq!(parse_python_speak_output(raw), "Hello world");
}

#[test]
fn parser_python_removes_end_of_turn_marker() {
    let raw = "speak(message=\"Response\")\n<end_of_turn>";
    assert_eq!(parse_python_speak_output(raw), "Response");
}

#[test]
fn parser_python_removes_eos_marker() {
    let raw = "speak(message=\"Response\")<eos>";
    assert_eq!(parse_python_speak_output(raw), "Response");
}

#[test]
fn parser_python_handles_escaped_quotes() {
    let raw = r#"speak(message="He said \"hi\" to me")"#;
    assert_eq!(parse_python_speak_output(raw), r#"He said "hi" to me"#);
}

#[test]
fn parser_python_uses_last_speak_when_model_writes_reasoning_first() {
    let raw = "Let me think...\nspeak(message=\"Final response\")";
    assert_eq!(parse_python_speak_output(raw), "Final response");
}

#[test]
fn parser_python_fallback_to_clean_text_without_speak() {
    let raw = "Response without wrapper\n<end_of_turn>";
    assert_eq!(parse_python_speak_output(raw), "Response without wrapper");
}

#[test]
fn parser_python_fallback_empty_string() {
    assert_eq!(parse_python_speak_output(""), "");
}

#[test]
fn parser_python_speak_with_iris_none_extracts_only_message() {
    let raw = r#"speak(message="Hi!", iris=None)"#;
    assert_eq!(parse_python_speak_output(raw), "Hi!");
}

// =========================================================================
// Parser — Gemma 4 native format (<|tool_call>call:name{args}<tool_call|>)
// =========================================================================

#[test]
fn parse_tool_call_speak_basic() {
    let raw = "<|tool_call>call:speak{message:<|\"|>Hi!<|\"|>}<tool_call|>";
    let tc = parse_all_tool_calls_from_output(raw)
        .into_iter()
        .next()
        .expect("should parse speak");
    assert_eq!(tc.name, "speak");
    assert_eq!(tc.input["message"], "Hi!");
}

#[test]
fn parse_tool_call_search() {
    let raw = "<|tool_call>call:search{query:<|\"|>capital of Brazil<|\"|>}<tool_call|>";
    let tc = parse_all_tool_calls_from_output(raw)
        .into_iter()
        .next()
        .expect("should parse search");
    assert_eq!(tc.name, "search");
    assert_eq!(tc.input["query"], "capital of Brazil");
}

#[test]
fn parse_tool_call_ignores_eot_markers() {
    let raw = "<|tool_call>call:speak{message:<|\"|>ok<|\"|>}<tool_call|>\n<end_of_turn>";
    let tc = parse_all_tool_calls_from_output(raw)
        .into_iter()
        .next()
        .expect("should parse with EOT");
    assert_eq!(tc.name, "speak");
    assert_eq!(tc.input["message"], "ok");
}

#[test]
fn parse_tool_call_without_closing_tag() {
    let raw = "<|tool_call>call:search{query:<|\"|>test<|\"|>}";
    let tc = parse_all_tool_calls_from_output(raw)
        .into_iter()
        .next()
        .expect("should parse without closing tag");
    assert_eq!(tc.name, "search");
}

#[test]
fn parse_tool_call_returns_empty_without_tag() {
    assert!(parse_all_tool_calls_from_output("text without a tag").is_empty());
    assert!(parse_all_tool_calls_from_output("").is_empty());
}

#[test]
fn parse_tool_call_returns_empty_without_native_marker() {
    assert!(parse_all_tool_calls_from_output("call:speak{message:<|\"|>ok<|\"|>}").is_empty());
}

#[test]
fn parse_tool_call_multiple_returns_all() {
    let raw = "<|tool_call>call:search{query:<|\"|>x<|\"|>}<tool_call|>\n<|tool_call>call:speak{message:<|\"|>ok<|\"|>}<tool_call|>";
    let calls = parse_all_tool_calls_from_output(raw);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].name, "search");
    assert_eq!(calls[1].name, "speak");
}

#[test]
fn parse_tool_call_with_iris_array() {
    let raw = "<|tool_call>call:speak{message:<|\"|>Here it is.<|\"|>,iris:[<|\"|>foundation:Task_1<|\"|>]}<tool_call|>";
    let tc = parse_all_tool_calls_from_output(raw)
        .into_iter()
        .next()
        .expect("should parse speak with iris");
    assert_eq!(tc.name, "speak");
    assert_eq!(tc.input["message"], "Here it is.");
    assert_eq!(tc.input["iris"][0], "foundation:Task_1");
}

#[test]
fn parse_tool_call_legacy_format_as_fallback() {
    let raw = "tool_call\n{\"name\": \"speak\", \"input\": {\"message\": \"Hi!\"}}\n</tool_call>";
    let tc = parse_all_tool_calls_from_output(raw)
        .into_iter()
        .next()
        .expect("legacy format should work as fallback");
    assert_eq!(tc.name, "speak");
    assert_eq!(tc.input["message"], "Hi!");
}

#[test]
fn parse_tool_call_xml_format_as_fallback() {
    let raw = r#"<tool_call>{"name": "speak", "input": {"message": "Hi!"}}</tool_call>"#;
    let tc = parse_all_tool_calls_from_output(raw)
        .into_iter()
        .next()
        .expect("XML format should work as fallback");
    assert_eq!(tc.name, "speak");
    assert_eq!(tc.input["message"], "Hi!");
}

// =========================================================================
// Parser — parse_gemma_native_args
// =========================================================================

#[test]
fn gemma_args_simple_string() {
    let val = parse_gemma_native_args("{message:<|\"|>Hello world<|\"|>}");
    assert_eq!(val["message"], "Hello world");
}

#[test]
fn gemma_args_multiple_fields() {
    let val =
        parse_gemma_native_args("{query:<|\"|>test<|\"|>,class_iri:<|\"|>foundation:Task<|\"|>}");
    assert_eq!(val["query"], "test");
    assert_eq!(val["class_iri"], "foundation:Task");
}

#[test]
fn gemma_args_with_array() {
    let val =
        parse_gemma_native_args("{message:<|\"|>ok<|\"|>,iris:[<|\"|>foundation:Task_1<|\"|>]}");
    assert_eq!(val["message"], "ok");
    assert_eq!(val["iris"][0], "foundation:Task_1");
}

#[test]
fn gemma_args_array_multiple_items() {
    let val = parse_gemma_native_args("{iris:[<|\"|>foundation:A<|\"|>,<|\"|>foundation:B<|\"|>]}");
    assert_eq!(val["iris"][0], "foundation:A");
    assert_eq!(val["iris"][1], "foundation:B");
}

#[test]
fn gemma_args_empty() {
    let val = parse_gemma_native_args("{}");
    assert!(val.as_object().unwrap().is_empty());
}

// =========================================================================
// StreamProcessor
// =========================================================================

#[test]
fn gemma_private_channel_never_reaches_visible_text_or_tools() {
    let raw = "<|channel>thought\n<|tool_call>call:dummy{}<tool_call|><channel|>Brasília.";
    for (boundary, _) in raw.char_indices() {
        let mut channels = GemmaChannels::default();
        let mut visible = channels.feed(&raw[..boundary]);
        visible.push_str(&channels.feed(&raw[boundary..]));
        visible.push_str(&channels.finish());
        assert_eq!(visible, "Brasília.");
        assert!(parse_all_tool_calls_from_output(&visible).is_empty());
    }
    let mut channels = GemmaChannels::default();
    assert_eq!(channels.feed("visible <|chan"), "visible ");
    assert!(channels.feed("nel>thought\nprivate").is_empty());
    assert!(channels.finish().is_empty());
}

#[test]
fn stream_processor_emits_normal_text() {
    let mut p = StreamProcessor::new();
    let (emit, stop) = p.feed("hello world");
    assert_eq!(emit.as_deref(), Some("hello world"));
    assert!(!stop);
}

#[test]
fn stream_processor_suppresses_native_tool_call() {
    let mut p = StreamProcessor::new();
    let tokens = [
        "<|tool_call>",
        "call:speak{message:",
        "<|\"|>",
        "ok",
        "<|\"|>}",
        "<tool_call|>",
    ];
    let mut emitted = String::new();
    for tok in tokens {
        let (emit, _) = p.feed(tok);
        if let Some(t) = emit {
            emitted.push_str(&t);
        }
    }
    assert!(
        emitted.is_empty(),
        "no text should have been emitted: {:?}",
        emitted
    );
}

#[test]
fn stream_processor_suppresses_xml_tool_call() {
    let mut p = StreamProcessor::new();
    let tokens = [
        "<tool",
        "_call>",
        "{\"name\":",
        "\"speak\",",
        "\"input\":",
        "{\"message\":\"ok\"}}",
        "</tool_call>",
    ];
    let mut emitted = String::new();
    let mut stopped = false;
    for tok in tokens {
        let (emit, stop) = p.feed(tok);
        if let Some(t) = emit {
            emitted.push_str(&t);
        }
        if stop {
            stopped = true;
            break;
        }
    }
    assert!(
        emitted.is_empty(),
        "no text should have been emitted: {:?}",
        emitted
    );
    assert!(
        !stopped,
        "must not stop after </tool_call> — processing continues"
    );
}

#[test]
fn stream_processor_emits_text_before_xml_tool_call() {
    let mut p = StreamProcessor::new();
    let (emit, _) = p.feed("text before");
    assert_eq!(emit.as_deref(), Some("text before"));
    let (emit2, _) = p.feed("<tool_call>");
    assert!(emit2.is_none());
    assert_eq!(p.state, StreamState::InToolCall);
}

#[test]
fn stream_processor_false_alarm_emits_lookahead() {
    let mut p = StreamProcessor::new();
    let (e1, _) = p.feed("<");
    assert!(e1.is_none());
    let (e2, _) = p.feed("p>some html that is not a tool call long enough");
    assert!(e2.is_some(), "must have flushed the lookahead");
    assert_eq!(p.state, StreamState::Text);
}

#[test]
fn stream_processor_flush_pending_text_returns_unemitted_lookahead() {
    let mut p = StreamProcessor::new();
    p.feed("<poss");
    let pending = p.flush_pending_text();
    assert!(pending.is_some());
    assert!(pending.unwrap().contains("<poss"));
}

// =========================================================================
// Request sizing and exclusive model residency
// =========================================================================

#[test]
fn context_preserves_the_full_prompt_and_reserves_the_requested_output() {
    let profile = resolve_local_model(crate::commands::local_model::MODEL_12B_IDENTIFIER).unwrap();
    let budget = Some(19_069_670_000);
    assert_eq!(
        context_for_request(3101, 1000, 131072, profile, budget),
        Ok(4352)
    );
    assert_eq!(
        context_for_request(4096, 256, 131072, profile, budget),
        Ok(4352)
    );
    assert_eq!(
        context_for_request(8192, 256, 131072, profile, budget),
        Ok(8448)
    );
    assert!(context_for_request(65535, 2, 131072, profile, budget).is_err());
    assert!(context_for_request(10000, 16, 8192, profile, budget).is_err());
    let error = context_for_request(50000, 2048, 131072, profile, budget).unwrap_err();
    assert!(error.contains("Insufficient memory"));
    assert!(context_for_request(usize::MAX, 2048, 131072, profile, budget).is_err());
}

#[tokio::test]
async fn switch_waits_for_current_model_and_drops_weights_before_loading() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Weights(Arc<AtomicBool>);
    impl Drop for Weights {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let slot = Arc::new(Mutex::new(None));
    let unloaded = Arc::new(AtomicBool::new(false));
    let mut active = slot.lock().await;
    load_model(&mut active, "E4B", || Ok(Weights(unloaded.clone()))).unwrap();
    load_model(&mut active, "E4B", || panic!("same model should be reused")).unwrap();

    let waiting_slot = slot.clone();
    let previous = unloaded.clone();
    let mut waiting = Box::pin(async move {
        let mut active = waiting_slot.lock().await;
        load_model(&mut active, "12B", || {
            assert!(previous.load(Ordering::SeqCst));
            Err("load failed".to_string())
        })
        .err()
        .unwrap()
    });
    assert!(futures_util::poll!(&mut waiting).is_pending());
    assert!(!unloaded.load(Ordering::SeqCst));
    drop(active);
    assert_eq!(waiting.await, "load failed");
    assert!(slot.lock().await.is_none());
}

// =========================================================================
// format_tools_for_prompt
// =========================================================================

#[test]
fn format_tools_empty_returns_empty() {
    assert_eq!(format_tools_for_prompt(&[]), "");
}

#[test]
fn format_tools_contains_name_and_format() {
    let tools = vec![speak_tool()];
    let prompt = format_tools_for_prompt(&tools);
    assert!(prompt.contains("speak"));
    assert!(prompt.contains("<|tool_call>"));
    assert!(prompt.contains("<tool_call|>"));
    assert!(prompt.contains("message"));
    assert!(!prompt.contains("tasks due today"));
}

#[test]
fn format_tools_preserves_delegation_fields_with_top_level_reason() {
    let tools = crate::commands::chat::loop_tools::build_conversation_tools();
    let tool = tools
        .into_iter()
        .find(|tool| tool.name == "assert_individual")
        .unwrap();
    let prompt = format_tools_for_prompt(&[tool]);
    for expected in [
        "operations: [{",
        "class_iri: string",
        "label: string",
        "properties: [{property_iri: string, values: array<string | number | boolean | null>}] | null",
        "reason: string",
    ] {
        assert!(prompt.contains(expected), "missing {expected}: {prompt}");
    }
    assert!(!prompt.contains("reason?:"));
}

#[test]
fn local_stop_reason_distinguishes_text_from_tool_calls() {
    assert_eq!(local_stop_reason(&[]), "end_turn");
    let calls = parse_all_tool_calls_from_output(
        "<|tool_call>call:search{query:<|\"|>x<|\"|>}<tool_call|>",
    );
    assert_eq!(local_stop_reason(&calls), "tool_use");
}

#[test]
fn format_tools_multiple_tools() {
    let tools = vec![
        speak_tool(),
        ToolDefinition {
            name: "search".to_string(),
            description: "Search the graph".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "required": ["query"]
            }),
        },
    ];
    let prompt = format_tools_for_prompt(&tools);
    assert!(prompt.contains("speak"));
    assert!(prompt.contains("search"));
    assert!(prompt.contains("query: string"));
    let mut reordered = tools.clone();
    reordered.reverse();
    assert_eq!(prompt, format_tools_for_prompt(&reordered));
}

#[test]
fn kv_cache_reuses_only_identical_token_prefix_and_rewinds_divergent_suffix() {
    let cached = [1_u32, 10, 11, 20, 21, 30, 31];
    let extended = [1_u32, 10, 11, 20, 21, 40, 41, 50];
    assert_eq!(reusable_prefix(&cached, &extended), 5);
    assert_eq!(reusable_prefix(&cached, &cached), cached.len() - 1);
    let changed_middle = [1_u32, 10, 11, 99, 21, 40, 41];
    let shared = reusable_prefix(&cached, &changed_middle);
    assert_eq!(shared, 3);
    let replayed: Vec<u32> = cached[..shared]
        .iter()
        .chain(changed_middle[shared..].iter())
        .copied()
        .collect();
    assert_eq!(replayed, changed_middle);
}

#[test]
fn kv_cache_context_respects_current_memory_budget() {
    assert!(cache_context_fits(8192, 4096, 1024, Some(2048)));
    assert!(!cache_context_fits(2048, 4096, 1024, Some(2048)));
    assert!(!cache_context_fits(8192, 4096, 4096, Some(2048)));
    assert!(cache_context_fits(8192, 4096, 4096, None));
}

#[test]
fn cache_maintenance_evicts_idle_context_on_pressure_or_expiry() {
    let recent = SESSION_CACHE_IDLE_LIMIT - Duration::from_secs(1);
    assert!(!should_evict_idle_context(recent, true));
    assert!(should_evict_idle_context(recent, false));
    assert!(should_evict_idle_context(SESSION_CACHE_IDLE_LIMIT, true));
}

#[test]
fn cache_headroom_preserves_context_and_memory_limits() {
    let model = resolve_local_model(crate::commands::local_model::MODEL_12B_IDENTIFIER).unwrap();
    let required = 8192;
    let extra = required + CACHED_CONTEXT_GROWTH_TOKENS;
    assert_eq!(cache_context_capacity(required, 16_384, model, None), extra);
    assert_eq!(
        cache_context_capacity(required, required, model, None),
        required
    );
    assert_eq!(
        cache_context_capacity(
            required,
            16_384,
            model,
            Some(model.estimated_memory_bytes(required))
        ),
        required
    );
}

#[test]
fn kv_cache_keeps_tool_loop_prefix_and_restarts_after_cancelled_suffix() {
    let prior_tool_turn = [1_u32, 7, 8, 31, 32, 44, 45];
    let next_tool_turn = [1_u32, 7, 8, 31, 32, 44, 45, 50, 51];
    assert_eq!(
        reusable_prefix(&prior_tool_turn, &next_tool_turn),
        prior_tool_turn.len()
    );

    // Sampled output is added to the ledger only after decode succeeds.
    let cancelled_output_not_decoded = [1_u32, 7, 8, 31, 32, 44, 45, 99];
    assert_eq!(
        reusable_prefix(&prior_tool_turn, &cancelled_output_not_decoded),
        prior_tool_turn.len()
    );
}

#[test]
fn session_cache_key_isolates_real_profile_agent_and_conversation() {
    let key = SessionCacheKey {
        profile: "/profile-a/store.sqlite".into(),
        agent_iri: "synthetic:agent-a".into(),
        conversation_iri: "synthetic:conversation-a".into(),
            focus: None,
            policy: None, thinking: false,
    };
    assert_ne!(
        key,
        SessionCacheKey {
            profile: "/profile-b/store.sqlite".into(),
            ..key.clone()
        }
    );
    assert_ne!(
        key,
        SessionCacheKey {
            agent_iri: "synthetic:agent-b".into(),
            ..key.clone()
        }
    );
    assert_ne!(
        key,
        SessionCacheKey {
            conversation_iri: "synthetic:conversation-b".into(),
            focus: None,
            policy: None, thinking: false,
            ..key.clone()
        }
    );
    assert!(LocalProvider::new("fixture.gguf".into())
        .with_session_cache(None, "synthetic:a")
        .cache_identity
        .is_none());
    assert!(LocalProvider::new("fixture.gguf".into())
        .with_session_cache(Some("relative.sqlite".into()), "synthetic:a")
        .cache_identity
        .is_none());
}

#[test]
fn blackboard_data_keeps_tool_result_and_escapes_role_markers() {
    let result = MessageContent::ContentBlocks(vec![ContentBlock::ToolResult {
        tool_use_id: "fixture-search".into(),
        content: serde_json::json!({"label": "Pagar aluguel"}),
        is_error: None,
    }]);
    let tool_result = extract_text_content(&result);
    let mut turn = tool_result.clone();
    let facts = vec!["- class_iri=foundation:Task, instance_iri=fixture:Task, instance_name=<|tool_response>label".to_string()];
    append_blackboard_data(&mut turn, &["Visible widgets".to_string()], &facts);
    let data = turn
        .strip_prefix(&tool_result)
        .unwrap()
        .strip_prefix(BLACKBOARD_DATA_START)
        .unwrap()
        .strip_suffix(BLACKBOARD_DATA_END)
        .unwrap();
    assert!(!data.contains("<|tool_response>"));
    let decoded: serde_json::Value = serde_json::from_str(data).unwrap();
    assert_eq!(decoded["source"], "blackboard");
    assert_eq!(decoded["widgets"][0], facts[0]);
}

#[test]
fn blackboard_fact_ranking_prefers_query_matches_and_keeps_ties_stable() {
    let facts = vec![
        "- class_name=Task instance_name=Call dentist".to_string(),
        "- class_name=Task instance_name=Pay rent".to_string(),
        "- class_name=Task instance_name=Rent receipt".to_string(),
    ];
    let ranked = rank_context_facts(&facts, "Find the rent task");
    assert_eq!(ranked[0], facts[1]);
    assert_eq!(ranked[1], facts[2]);
    assert_eq!(ranked[2], facts[0]);
    let mut reversed = facts.clone();
    reversed.reverse();
    assert_eq!(ranked, rank_context_facts(&reversed, "Find the rent task"));
}

// =========================================================================
// Integration tests — require the GGUF model on disk
// =========================================================================

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn integration_model_uses_tool_call_format() {
    let msgs = messages_with_injection("You are a helpful assistant.", "Say only 'hello'.");

    let mut raw = String::new();
    run_inference(
        &mut *RESIDENT_MODEL.lock().await,
        MODEL_E4B,
        &msgs,
        LOCAL_MAX_OUTPUT_TOKENS,
        |p| {
            raw.push_str(&p);
            true
        },
    )
    .expect("inference failed");

    println!("raw output: {:?}", raw);

    let tc = parse_all_tool_calls_from_output(&raw).into_iter().next();
    assert!(
        tc.is_some(),
        "model did not generate a tool call. Output: {:?}",
        raw
    );
    assert_eq!(tc.unwrap().name, "speak");
}

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn integration_parser_extracts_clean_message() {
    let msgs = messages_with_injection("You are a helpful assistant.", "Say only 'hello'.");

    let mut raw = String::new();
    run_inference(
        &mut *RESIDENT_MODEL.lock().await,
        MODEL_E4B,
        &msgs,
        LOCAL_MAX_OUTPUT_TOKENS,
        |p| {
            raw.push_str(&p);
            true
        },
    )
    .expect("inference failed");

    println!("raw output: {:?}", raw);

    let tc = parse_all_tool_calls_from_output(&raw).into_iter().next();
    assert!(
        tc.is_some(),
        "model did not generate a tool call. Output: {:?}",
        raw
    );
    let message = tc.unwrap().input["message"]
        .as_str()
        .unwrap_or("")
        .to_string();

    println!("parsed message: {:?}", message);
    assert!(!message.is_empty(), "parsed message is empty");
    assert!(
        !message.contains("tool_call"),
        "tool_call tag leaked into the message"
    );
    assert!(
        !message.contains("<end_of_turn>"),
        "EOT marker was not removed"
    );
}

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn integration_model_returns_token_stats() {
    let msgs = messages_with_injection("You are a helpful assistant.", "Say only 'hello'.");

    let stats = run_inference(
        &mut *RESIDENT_MODEL.lock().await,
        MODEL_E4B,
        &msgs,
        LOCAL_MAX_OUTPUT_TOKENS,
        |_| true,
    )
    .expect("inference failed");

    assert!(stats.prompt_tokens > 0, "prompt_tokens must be > 0");
    assert!(stats.completion_tokens > 0, "completion_tokens must be > 0");
    println!(
        "prompt: {} tokens, completion: {} tokens",
        stats.prompt_tokens, stats.completion_tokens
    );
}

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn integration_model_responds_in_portuguese() {
    let msgs = messages_with_injection(
        "Você é um assistente útil. Responda sempre em português.",
        "Qual é a capital do Brasil?",
    );

    let mut raw = String::new();
    run_inference(
        &mut *RESIDENT_MODEL.lock().await,
        MODEL_E4B,
        &msgs,
        LOCAL_MAX_OUTPUT_TOKENS,
        |p| {
            raw.push_str(&p);
            true
        },
    )
    .expect("inference failed");

    let message = parse_all_tool_calls_from_output(&raw)
        .into_iter()
        .next()
        .and_then(|tc| tc.input["message"].as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| parse_python_speak_output(&raw));

    println!("parsed: {:?}", message);
    let lower = message.to_lowercase();
    assert!(
        lower.contains("brasília") || lower.contains("brasilia"),
        "response did not mention Brasília. Got: {:?}",
        message
    );
}

#[tokio::test]
async fn integration_model_not_found_returns_clear_error() {
    let err = run_inference(&mut None, "/tmp/nonexistent_model.gguf", &[], 1, |_| true)
        .err()
        .expect("missing model error");
    assert!(
        err.contains("not found"),
        "error should mention 'not found': {}",
        err
    );
}

// =========================================================================
// Scenario tests: tool loop, system artifacts, multi-turn
// =========================================================================

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn scenario_speak_simple() {
    let tools = vec![speak_tool()];
    let msgs = build_turns(
        "You are a helpful assistant.",
        &tools,
        vec![("user", MessageContent::Text("What is 2 + 2?".into()))],
    );
    let (_, name, msg) = run_and_parse(MODEL_E4B, &msgs).await;
    assert_eq!(name.as_deref(), Some("speak"), "must call speak");
    let msg = msg.expect("speak must have message");
    assert!(msg.contains('4'), "answer must contain '4'. Got: {:?}", msg);
}

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn scenario_speak_after_tool_result() {
    let tools = vec![speak_tool(), search_tool()];
    let msgs = build_turns(
        "You are a helpful assistant.",
        &tools,
        vec![
            (
                "user",
                MessageContent::Text("Find all tasks due today.".into()),
            ),
            (
                "assistant",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "search".into(),
                    input: serde_json::json!({"query": "tasks due today"}),
                }]),
            ),
            (
                "user",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: serde_json::json!({"entities": [{"label": "Pay rent", "scheduledAt": "2026-04-15"}], "total": 1}),
                    is_error: None,
                }]),
            ),
        ],
    );
    let (_, name, msg) = run_and_parse(MODEL_E4B, &msgs).await;
    assert_eq!(
        name.as_deref(),
        Some("speak"),
        "must call speak after having the result"
    );
    let msg = msg.expect("speak must have message");
    println!("speak message: {:?}", msg);
    assert!(!msg.is_empty(), "message cannot be empty");
}

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn scenario_no_tool_loop() {
    let tools = vec![speak_tool(), describe_tool()];
    let msgs = build_turns(
        "You are a helpful assistant.",
        &tools,
        vec![
            (
                "user",
                MessageContent::Text("Tell me about foundation:Task_123.".into()),
            ),
            (
                "assistant",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "describe_individual".into(),
                    input: serde_json::json!({"iris": ["foundation:Task_123"]}),
                }]),
            ),
            (
                "user",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: serde_json::json!({"label": "Buy groceries", "status": "Pending", "scheduledAt": "2026-04-15"}),
                    is_error: None,
                }]),
            ),
        ],
    );
    let (_, name, msg) = run_and_parse(MODEL_E4B, &msgs).await;
    assert_ne!(
        name.as_deref(),
        Some("describe_individual"),
        "must not repeat describe_individual. Got: {:?}",
        name
    );
    assert_eq!(
        name.as_deref(),
        Some("speak"),
        "must call speak with the summary"
    );
    let msg = msg.expect("speak must have message");
    println!("speak message: {:?}", msg);
    assert!(!msg.is_empty());
}

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn scenario_multitool_in_same_response() {
    let tools = vec![speak_tool(), describe_tool()];
    let msgs = build_turns(
        "You are a helpful assistant. When the user asks to describe multiple entities, \
         call describe_individual for each entity in a single response — emit one <tool_call> \
         per entity, all in the same reply.",
        &tools,
        vec![(
            "user",
            MessageContent::Text(
                "Describe both foundation:Task_A and foundation:Task_B right now. \
                 Call describe_individual twice in this response."
                    .into(),
            ),
        )],
    );
    let (raw, calls) = run_and_parse_all(MODEL_E4B, &msgs).await;
    println!(
        "tool calls ({} total): {:?}",
        calls.len(),
        calls.iter().map(|c| &c.name).collect::<Vec<_>>()
    );
    assert!(
        calls.len() >= 2,
        "must emit at least 2 tool_calls in the same response. Got {} — raw: {:?}",
        calls.len(),
        raw
    );
    let names: Vec<&str> = calls.iter().map(|c| c.name.as_str()).collect();
    assert!(
        names.contains(&"describe_individual"),
        "must call describe_individual. Got: {:?}",
        names
    );
}

#[tokio::test]
#[ignore = "requires resources/models/gemma-4-E4B-it-Q4_K_M.gguf (~4.6 GB)"]
async fn scenario_speak_without_system_artifacts() {
    let tools = vec![speak_tool(), search_tool()];
    let msgs = build_turns(
        "You are a helpful assistant.",
        &tools,
        vec![
            ("user", MessageContent::Text("List my projects.".into())),
            (
                "assistant",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "search".into(),
                    input: serde_json::json!({"class_iri": "foundation:Project"}),
                }]),
            ),
            (
                "user",
                MessageContent::ContentBlocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: serde_json::json!({"entities": [{"label": "FOUNDATION"}, {"label": "Website"}], "total": 2}),
                    is_error: None,
                }]),
            ),
        ],
    );
    let (_, _, msg) = run_and_parse(MODEL_E4B, &msgs).await;
    let msg = msg.unwrap_or_default();
    println!("speak message: {:?}", msg);
    assert!(
        !msg.contains("<start_of_turn>"),
        "<start_of_turn> artifact in speak"
    );
    assert!(
        !msg.contains("<end_of_turn>"),
        "<end_of_turn> artifact in speak"
    );
    assert!(
        !msg.contains("[called "),
        "[called] prefix leaked into speak"
    );
    assert!(!msg.contains("<result>"), "<result> tag leaked into speak");
    assert!(!msg.contains("<action>"), "<action> tag leaked into speak");
}

#[test]
fn gemma_turn_frames_do_not_reach_the_public_stream() {
    let raw = "<|turn>model\n<|channel>thought\nprivate<channel|>Resposta útil.<turn|>";
    for split in raw.char_indices().map(|(i, _)| i).chain(std::iter::once(raw.len())) {
        let mut channels = GemmaChannels::default();
        let mut frames = super::turn_frames::TurnFrames::default();
        let mut processor = StreamProcessor::new();
        let mut visible = String::new();
        for part in [&raw[..split], &raw[split..]] {
            let public = frames.feed(&channels.feed(part));
            if let Some(text) = processor.feed(&public).0 {
                visible.push_str(&text);
            }
        }
        let mut tail = frames.feed(&channels.finish());
        tail.push_str(&frames.finish());
        if let Some(text) = processor.feed(&tail).0 {
            visible.push_str(&text);
        }
        if let Some(text) = processor.flush_pending_text() {
            visible.push_str(&text);
        }
        assert_eq!(visible, "Resposta útil.", "split {split}");
    }
}

#[test]
fn legacy_tool_followup_through_actual_channels() {
    let tool = r#"<|tool_call>call:search{query:<|"|>fixture<|"|>}<tool_call|>"#;
    let raw = format!("Resposta. <end_of_turn>\n<start_of_turn>model\n{tool}");
    for split in raw.char_indices().map(|(i,_)|i).chain(std::iter::once(raw.len())) {
        let mut channels = GemmaChannels::default();
        let mut frames = super::turn_frames::TurnFrames::default();
        let mut processor = StreamProcessor::new();
        let mut full = String::new();
        let mut visible = String::new();
        for part in [&raw[..split], &raw[split..]] {
            let public = frames.feed(&channels.feed(part));
            full.push_str(&public);
            if let Some(text) = processor.feed(&public).0 { visible.push_str(&text); }
        }
        let mut tail = frames.feed(&channels.finish());
        tail.push_str(&frames.finish());
        full.push_str(&tail);
        if let Some(text) = processor.feed(&tail).0 { visible.push_str(&text); }
        if let Some(text) = processor.flush_pending_text() { visible.push_str(&text); }
        assert_eq!(full, format!("Resposta. {tool}"), "split {split}");
        assert_eq!(visible, "Resposta. ", "split {split}");
    }
}

// Run with the existing explicit GGUF benchmark path. This measures prompt
// preparation only. It does not open a profile or run generation.
#[test]
#[ignore = "opt-in: set V22_GEMMA_BENCH_MODEL to an existing absolute GGUF path"]
fn benchmark_historical_projection_prompt() {
    let path = std::env::var_os("V22_GEMMA_BENCH_MODEL").expect("Set V22_GEMMA_BENCH_MODEL");
    let path = benchmark_model_path(std::path::Path::new(&path)).expect("Invalid benchmark model");
    let profile = resolve_local_model(std::path::Path::new(&path).file_name().unwrap().to_str().unwrap()).unwrap();
    let backend = get_or_init_backend().unwrap();
    let model = LlamaModel::load_from_file(&backend, &path, &LlamaModelParams::default()).unwrap();
    let template = detect_chat_template(&model).unwrap();
    let mut messages = Vec::new();
    for _ in 0..4 {
        messages.push(ChatMessage::text("user", "Review synthetic context."));
        messages.push(ChatMessage::text("assistant", "Synthetic context alpha beta gamma delta ".repeat(1250)));
    }
    messages.push(ChatMessage::text("user", "Inspect synthetic Task and Project records."));
    for (id, class, bytes, iri) in [
        ("task", "Task", 12_300, "anthropic:ToolResultBlock_1_0"),
        ("project", "Project", 14_700, "anthropic:ToolResultBlock_2_0"),
    ] {
        messages.push(ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
            id: id.into(), name: "search".into(),
            input: serde_json::json!({"class": class, "reason": "Inspect synthetic records"}),
        }]));
        let mut result = ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
            tool_use_id: id.into(), content: serde_json::json!("synthetic record ".repeat(bytes / 17)),
            is_error: None,
        }]);
        result.tool_result_refs.push((id.into(), iri.into()));
        messages.push(result);
    }
    messages.push(ChatMessage::text("user", "Summarize the current synthetic request."));
    let baseline = LocalHistory::new(Some("Preserve instructions".into()), "tools", &messages);
    let mut projected = baseline.clone();
    projected.readable_results = true;
    let measure = |history: &LocalHistory| {
        let (prompt, _) = prepare_local_prompt(
            &model, &template, &[], None, Some(history), 2048, profile, None, None,
        ).unwrap();
        let tokens = model.vocab().tokenize(prompt.as_bytes(), false, true).len() + 1;
        let required = context_for_request(tokens, 2048, model.n_ctx_train(), profile, None).unwrap();
        let kv_mib = u64::from(required) * profile.kv_bytes_per_token / (1024 * 1024);
        (tokens, required, kv_mib, prompt.contains("anthropic:ToolResultBlock_1_0")
            && prompt.contains("anthropic:ToolResultBlock_2_0"))
    };
    let before = measure(&baseline);
    let after = measure(&projected);
    eprintln!("HISTORY_PROMPT baseline_tokens={} baseline_required={} baseline_kv_mib={} projected_tokens={} projected_required={} projected_kv_mib={}",
        before.0, before.1, before.2, after.0, after.1, after.2);
    assert!(after.0 < before.0);
    assert!(after.3, "Projected references must remain in the selected window");
    assert!(after.1 <= context_window::HISTORY_TARGET_CONTEXT || after.1 <= before.1);
}

mod profile_fixture;

#[test]
fn objective_cache_slots_return_ten_times_without_cross_domain_reuse() {
    let key = SessionCacheKey {
        profile: "/synthetic/profile".into(), agent_iri: "agent".into(),
        conversation_iri: "conversation".into(), focus: Some("A".into()),
        policy: Some("policy".into()), thinking: false,
    };
    let mut active = Some(key.clone());
    let mut parked = None;
    let mut hits = 0;
    for n in 0..20 {
        let mut requested = key.clone();
        requested.focus = Some(if n % 2 == 0 { "B" } else { "A" }.into());
        select_context_slots(&mut active, &mut parked,
            |k| k.same_domain(&requested), |k| k == &requested);
        if active.is_some() { hits += 1; } else { active = Some(requested); }
    }
    assert_eq!(hits, 19);
    let mut revoked = key.clone();
    revoked.policy = Some("revoked".into());
    select_context_slots(&mut active, &mut parked,
        |k| k.same_domain(&revoked), |k| k == &revoked);
    assert!(active.is_none() && parked.is_none());
}

#[test]
fn objective_cache_pressure_and_idle_evict_both_slots() {
    let mut active = Some(Duration::from_secs(1));
    let mut parked = Some(SESSION_CACHE_IDLE_LIMIT);
    evict_context_slots(&mut active, &mut parked, |idle| should_evict_idle_context(*idle, true));
    assert!(active.is_some() && parked.is_none());
    parked = Some(Duration::from_secs(1));
    evict_context_slots(&mut active, &mut parked, |idle| should_evict_idle_context(*idle, false));
    assert!(active.is_none() && parked.is_none());
}

#[test]
fn objective_local_render_preserves_index_and_tool_pairs() {
    let request = crate::ai::objective_context::parity_fixture();
    let history = LocalHistory::new(request.system, "", &request.messages);
    let rendered = history.render(context_window::Window { start: 0, summary: false });
    let text = serde_json::to_string(&rendered).unwrap();
    assert_eq!(text.matches("[Current active objectives]").count(), 1);
    for expected in ["selectedObjectiveIris", "activeObjectives", "Compare A and B", "call:read", "fresh result"] {
        assert!(text.contains(expected), "missing {expected}");
    }
    assert!(!text.contains("__objective_context_scope_v1"));
}

#[test]
fn objective_local_sequence() {
    crate::ai::objective_context::assert_objective_sequence(|request| {
        let tools = format_tools_for_prompt(request.tools.as_deref().unwrap_or(&[]));
        let history = LocalHistory::new(request.system, &tools, &request.messages);
        serde_json::to_string(&history.render(context_window::Window { start: 0, summary: false })).unwrap()
    });
}

#[test]
fn objective_window_drops_oversized_previous_turn_but_keeps_current_tool_chain() {
    let mut request = GenerateRequest {
        messages: vec![
            ChatMessage::text("user", "oversized-history ".repeat(10_000)),
            ChatMessage::text("assistant", "previous answer"),
            ChatMessage::text("user", "current question"),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "read".into(), input: serde_json::json!({})
            }]),
            ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(), content: "fresh result".into(), is_error: None
            }]),
        ],
        max_tokens: Some(2048), temperature: None, system: Some("rules".into()),
        blackboard_context: None, tools: None, supports_web_tools: false,
        thinking: None, tool_choice: None,
    };
    crate::ai::objective_context::prepare(&mut request, &["A".into()], "A active", "agent").unwrap();
    // Test the local selector independently of the common projection.
    let mut messages = vec![
        ChatMessage::text("user", "oversized-history ".repeat(10_000)),
        ChatMessage::text("assistant", "previous answer"),
    ];
    messages.extend(request.messages);
    let history = LocalHistory::new(request.system, "tools", &messages);
    let rendered = history.fit(|turns| turns.iter().map(|(_, text)| text.len()).sum::<usize>() < 2000);
    let text = rendered.iter().map(|(_, text)| text.as_str()).collect::<Vec<_>>().join("\n");
    assert!(!text.contains("oversized-history"));
    for required in ["current question", "call:read", "fresh result", "Current active objectives"] {
        assert!(text.contains(required), "missing {required}");
    }
}

#[test]
fn objective_common_projection_drops_oversized_previous_turn() {
    let mut request = GenerateRequest {
        messages: vec![
            ChatMessage::text("user", "oversized-history ".repeat(10_000)),
            ChatMessage::text("assistant", "previous answer"),
            ChatMessage::text("user", "current question"),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "read".into(), input: serde_json::json!({})
            }]),
            ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(), content: "fresh result".into(), is_error: None
            }]),
        ],
        max_tokens: Some(2048), temperature: None, system: Some("rules".into()),
        blackboard_context: None, tools: None, supports_web_tools: false,
        thinking: None, tool_choice: None,
    };
    crate::ai::objective_context::prepare(&mut request, &["A".into()], "A active", "agent").unwrap();
    let text = serde_json::to_string(&request.messages.iter().map(|m| &m.content).collect::<Vec<_>>()).unwrap();
    assert!(!text.contains("oversized-history"));
    for required in ["current question", "call-1", "fresh result", "Current active objectives"] {
        assert!(text.contains(required), "missing {required}");
    }
}

#[test]
#[ignore = "synthetic model experiment"]
fn synthetic_widget_delegation_end_to_end() {
    let path = benchmark_model_path(std::path::Path::new(
        &std::env::var("V22_GEMMA_BENCH_MODEL").unwrap(),
    )).unwrap();
    let allowed = ["class_graph","describe_class","search","assert_individual","replace_property_values","retract_individual","describe_individual","add_property_values","remove_property_values","clear_property","describe_property","get_automation","run_automation","restore_individual","read_binary_file","head_text_file","read_text_lines","list_blackboard_widgets","add_widget_to_blackboard","remove_widget_from_blackboard","read_pdf_page","unzip_file","read_property_page","attach_file_to_individual","retract_individuals_bulk","ask_question"];
    let mut tools = crate::commands::chat::loop_tools::build_conversation_tools();
    tools.retain(|tool| allowed.contains(&tool.name.as_str()) || tool.name == "delegate_task");

    let mut resident = ResidentModel::default();
    for (i, request) in [
        "mudando de assunto… aplica kanban no widget do foundation:Project ao invés destas listas, vai ficar mais claro. Um kanban para cada classe",
        "Peça ao Widget Designer que monte um gráfico de barras com a contagem por status no painel de bugs."
    ].iter().enumerate() {
        let turns = build_turns(
            "Você é a NOVA. Encaminhe trabalho de widget ao Widget Designer com delegate_task. Especialista: test:widget-designer. Objetivo ontológico existente: test:objective. Inclua reason na raiz em PT-BR. Preserve todas as restrições do pedido entre instrução e resultado esperado.",
            &tools, vec![("user", MessageContent::Text((*request).into()))],
        );
        let mut raw = String::new();
        let started = std::time::Instant::now();
        let stats = run_inference_for_session(
            &mut resident, &path, &turns, 384,
            InferenceOptions { deterministic: true, ..InferenceOptions::default() },
            || false, &mut |piece: String| { raw.push_str(&piece); true },
        ).unwrap();
        let calls = parse_all_tool_calls_from_output(&raw);
        let blocks = crate::commands::chat::response_content_to_blocks("", &calls, &[]).unwrap();
        eprintln!("DELEGATION_E2E scenario={i} tokens={} output={} wall_ms={} calls={:?}",
            stats.prompt_tokens, stats.completion_tokens, started.elapsed().as_millis(),
            calls.iter().map(|call| &call.name).collect::<Vec<_>>());
        let [crate::commands::chat_storage::ContentBlock::ToolUse {name, input, reason, ..}] = blocks.as_slice()
            else { panic!("expected one delegation") };
        assert_eq!(name, "delegate_task");
        assert!(reason.is_some());
        assert!(matches!(input["agent_iri"].as_str(), Some("test:widget-designer" | "Widget Designer")));
        assert_eq!(input["objective_iri"], "test:objective");
        let combined = format!("{} {}", input["instruction"], input["expected_result"]).to_lowercase();
        if i == 0 {
            assert!(combined.contains("kanban") && combined.contains("class") && combined.contains("project")
                && ["each","every","per class","cada"].iter().any(|term| combined.contains(term)));
        } else {
            assert!(combined.contains("status") && (combined.contains("barra") || combined.contains("bar chart")));
        }
        let mut conn = crate::ai::functions::delegation::fixture();
        let result = crate::ai::functions::delegation::create(
            &mut conn, "test:conversation", "test:assistant", "test:user", input, None
        );
        assert!(result.success, "{:?}", result.error);
        let result = result.result.unwrap();
        let task = result["results"][0]["iri"].as_str().unwrap();
        assert!(crate::owl::is_instance_of(&conn, task, "foundation:Task"));
        assert_eq!(
            crate::owl::get_iri_property(&conn, task, "foundation:assignee").unwrap().as_deref(),
            Some("test:widget-designer")
        );

        assert_eq!(result["results"][0]["objective_iri"], "test:objective");
        assert_eq!(result["results"][0]["focus_ids"], serde_json::json!(["test:objective"]));
        crate::commands::chat::focus::record_receipt(
            &mut conn, "test:conversation", task, 1, "fixture-result", "test:result", None).unwrap();
        let state = crate::commands::chat::focus::load(&conn, "test:conversation").unwrap();
        assert_eq!(state.links["test:result"], ["test:objective"]);
    }
}


#[test]
fn thinking_template_opens_system_and_continues_tool_result_in_model_turn() {
    let messages = vec![
        ("system".into(), "Rules".into()),
        ("user".into(), "Read the fixture".into()),
        ("assistant_tool_result".into(),
         "<|tool_call>call:read{}<tool_call|><|tool_response>response:read{value:27}<tool_response|>".into()),
    ];
    let prompt = super::gemma_thinking::render(&messages);
    assert_eq!(prompt,
        "<|turn>system\n<|think|>\nRules<turn|>\n<|turn>user\nRead the fixture<turn|>\n<|turn>model\n<|tool_call>call:read{}<tool_call|><|tool_response>response:read{value:27}<tool_response|><|channel>thought\n");
}

#[test]
fn thinking_keeps_only_current_correlated_private_channel() {
    let call = ToolCall { id: "call-1".into(), name: "read_fixture".into(), input: serde_json::json!({}) };
    let tool_call = ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
        id: call.id.clone(), name: call.name.clone(), input: call.input.clone(),
    }]);
    let result = ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
        tool_use_id: call.id.clone(), content: serde_json::json!({"value": "received <|turn>"}),
        is_error: None,
    }]);
    let mut channels = GemmaChannels { thought: Some(String::new()), ..Default::default() };
    assert_eq!(channels.feed("<|chan"), "");
    assert_eq!(channels.feed("nel>thought\nprivate plan<channel"), "");
    assert_eq!(channels.feed("|>public"), "public");
    let private = channels.completed_thoughts;
    assert_eq!(private, "<|channel>thought\nprivate plan<channel|>");

    let mut memo = gemma_thinking::CurrentThoughts::default().for_turn("A", None);
    memo.record(&[call], private);
    let mut history = LocalHistory::new(None, "", &[
        ChatMessage::text("user", "request"), tool_call.clone(), result.clone(),
    ]);
    history.thinking = Some(memo.for_turn("A", history.turns.last()));
    let prompt = gemma_thinking::render(&history.fit(|_| true));
    assert!(prompt.contains("private plan<channel|><|tool_call>"));
    assert!(prompt.contains("response:read_fixture{value:<|\"|>received \\u003c|turn><|\"|>}"));
    assert_eq!(prompt.matches("<|turn>user").count(), 1);

    let isolated = memo.for_turn("B", history.turns.last());
    history.thinking = Some(isolated);
    assert!(!gemma_thinking::render(&history.fit(|_| true)).contains("private plan"));

    let mut next = LocalHistory::new(None, "", &[
        ChatMessage::text("user", "request"), tool_call, result,
        ChatMessage::text("assistant", "public"), ChatMessage::text("user", "next"),
    ]);
    next.thinking = Some(memo.for_turn("A", next.turns.last()));
    let prompt = gemma_thinking::render(&next.fit(|_| true));
    assert!(!prompt.contains("private plan"));
    assert!(prompt.contains("<tool_response|>public<turn|>\n<|turn>user\nnext"));
}

#[test]
fn cache_parks_thinking_and_non_thinking_prefixes_separately() {
    let root = SessionCacheKey {
        profile: PathBuf::from("/synthetic"), agent_iri: "agent".into(),
        conversation_iri: "conversation".into(), focus: Some("A".into()),
        policy: None, thinking: true,
    };
    let off = SessionCacheKey { thinking: false, ..root.clone() };
    let mut active = Some(root.clone());
    let mut parked = None;
    for requested in [&off, &root] {
        select_context_slots(&mut active, &mut parked,
            |entry| requested.same_domain(entry), |entry| requested == entry);
        if active.is_none() {
            active = Some(requested.clone());
        }
    }
    assert_eq!(active, Some(root));
    assert_eq!(parked, Some(off));
}

#[tokio::test]
#[ignore = "requires the installed Gemma 4 E4B GGUF and Metal"]
async fn thinking_e4b_completes_native_tool_round_trip() {
    let path = benchmark_model_path(std::path::Path::new(
        &std::env::var("V22_GEMMA_BENCH_MODEL").unwrap(),
    )).unwrap();
    let temp = tempfile::tempdir().unwrap();
    foundation_core::paths::configure("Foundation QA", "fixture.db", temp.path().to_str().unwrap());
    foundation_core::paths::set_foundation_dir(temp.path().to_path_buf());
    let provider = LocalProvider::new(path).with_session_cache(Some(temp.path().to_path_buf()), "qa");
    let tool = ToolDefinition {
        name: "read_fixture".into(),
        description: "Look up the current secret sample code by record name.".into(),
        input_schema: serde_json::json!({
            "type": "object", "properties": {"record": {"type": "string"}}, "required": ["record"],
        }),
    };
    let request = |messages, thinking: bool, tools| GenerateRequest {
        messages, max_tokens: Some(LOCAL_MAX_OUTPUT_TOKENS), temperature: None,
        system: Some("Use the provided tool to look up sample codes. After the result, answer with the code in plain text.".into()),
        blackboard_context: None, tools, supports_web_tools: false,
        thinking: thinking.then_some(crate::ai::ThinkingConfig::Adaptive), tool_choice: None,
    };
    let check = async {
        let mut messages = vec![ChatMessage::text("user", "Use read_fixture once to look up the current sample code for the record harbor. Then report the exact code.")];
        let first = provider.generate_stream_inner(request(messages.clone(), true, Some(vec![tool.clone()])), None, "qa").await?;
        let [call] = first.tool_calls.as_slice() else {
            return Err(format!("Expected one lookup, got {}", first.tool_calls.len()));
        };
        if call.name != "read_fixture" || call.input["record"] != "harbor" {
            return Err("Lookup did not target the synthetic record".into());
        }
        messages.push(ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
            id: call.id.clone(), name: call.name.clone(), input: call.input.clone(),
        }]));
        messages.push(ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
            tool_use_id: call.id.clone(), content: serde_json::json!({"code": "cobalt-73"}), is_error: None,
        }]));
        let mut captured = LocalHistory::new(None, "", &messages);
        captured.thinking = Some(provider.thoughts.lock().await.for_turn("qa", captured.turns.last()));
        let moment = RESIDENT_MODEL.lock().await;
        let model = &moment.as_ref().unwrap().1;
        let mut profile = native_runtime::load_profile(model)?;
        let exchange = native_runtime::Exchange::new(
            &request(messages.clone(), true, Some(vec![tool.clone()])), true,
        );
        let frame = exchange.render(
            &mut profile, &captured, context_window::Window { start: 0, summary: false }, None,
        )?;
        let thought_seen = match first.thinking_blocks.as_slice() {
            [crate::ai::ThinkingBlock::Thinking { thinking, .. }] => {
                !thinking.is_empty() && frame.prompt.contains(&format!("<|channel>thought\n{thinking}"))
            }
            _ => false,
        };
        assert!(frame.prompt.contains("cobalt-73") && frame.prompt.contains("read_fixture"));
        drop(moment);
        let final_answer = provider.generate_stream_inner(request(messages.clone(), true, Some(vec![tool.clone()])), None, "qa").await?;
        let arithmetic = vec![ChatMessage::text("user", "Quanto é 5 + 6?")];
        let off = provider.generate_stream_inner(request(arithmetic, false, Some(vec![tool.clone()])), None, "qa").await?;
        messages.push(ChatMessage::text("assistant", &final_answer.content));
        messages.push(ChatMessage::text("user", "Sem usar ferramentas, quanto é 7 + 8?"));
        let back_on = provider.generate_stream_inner(request(messages, true, Some(vec![tool])), None, "qa").await?;
        Ok::<_, String>((thought_seen, first, final_answer, off, back_on))
    }.await;
    // Contexts must be dropped before the test process removes the Metal backend.
    *SESSION_KV_CACHE.lock().unwrap() = None;
    *PARKED_KV_CACHE.lock().unwrap() = None;
    *RESIDENT_MODEL.lock().await = None;
    let (thought_seen, first, final_answer, off, back_on) = check.unwrap();
    let usage = |response: &GenerateResponse| response.usage.clone().unwrap();
    println!("test on: calls={}, first_input={}, resumed_cache={}, off_input={}, off_cache={}, back_on_cache={}",
        first.tool_calls.len(), usage(&first).input_tokens, usage(&final_answer).cache_read_input_tokens,
        usage(&off).input_tokens, usage(&off).cache_read_input_tokens, usage(&back_on).cache_read_input_tokens);
    assert!(thought_seen);
    assert!(final_answer.tool_calls.is_empty());
    assert!(final_answer.content.to_lowercase().contains("cobalt-73"));
    assert!(off.content.contains("11") || off.content.to_lowercase().contains("onze"));
    assert!(back_on.tool_calls.is_empty());
    assert!(back_on.content.contains("15") || back_on.content.to_lowercase().contains("quinze"));
    assert_eq!(usage(&off).cache_read_input_tokens, 0);
    assert!(usage(&final_answer).cache_read_input_tokens > 0);
    assert!(off.thinking_blocks.is_empty());
    for response in [first, final_answer, off, back_on] {
        assert!(!response.content.contains("<|") && !response.content.contains("|>"));
        assert!(!response.content.contains("<channel|>"));
    }
}

#[tokio::test]
#[ignore = "requires the installed Gemma 4 E4B GGUF and Metal"]
async fn thinking_e4b_uses_only_selected_specialist_results() {
    use crate::commands::chat::focus::{select_history, FocusObjective, FocusState};
    use crate::commands::chat_storage::{AIConversationMessage, ContentBlock as StoredBlock};

    let path = benchmark_model_path(std::path::Path::new(
        &std::env::var("V22_GEMMA_BENCH_MODEL").unwrap(),
    )).unwrap();
    let temp = tempfile::tempdir().unwrap();
    foundation_core::paths::configure("Foundation QA", "fixture.db", temp.path().to_str().unwrap());
    foundation_core::paths::set_foundation_dir(temp.path().to_path_buf());
    let provider = LocalProvider::new(path);
    let message = |id: &str, role: &str, text: &str| AIConversationMessage {
        iri: format!("test:{id}"), role: role.into(),
        content: vec![StoredBlock::Text { text: text.into() }],
        timestamp: 0, token_count: None, model: None, stop_reason: None,
        input_tokens: None, output_tokens: None, tool_result_refs: Vec::new(),
    };
    let timeline = [
        message("request-A", "user", "Consulte o especialista sobre a obrigação."),
        message("A", "assistant", "Recibo do especialista A: código da obrigação âmbar-731."),
        message("request-B", "user", "Consulte o especialista sobre a cobrança."),
        message("B", "assistant", "Recibo do especialista B: código da cobrança cobalto-482."),
        message("request-C", "user", "Consulte o especialista sobre um registro separado."),
        message("C", "assistant", "Recibo separado, reservado para C: código granada-159."),
        message("current", "user", "Quais são os códigos exatos da obrigação e da cobrança?"),
    ];
    let selected = vec!["A".into(), "B".into()];
    let mut state = FocusState::default();
    for id in ["A", "B", "C"] {
        state.objectives.push(FocusObjective {
            id: id.into(), title: format!("Objetivo {id}"),
            summary: "Tem resultado".into(), status: "active".into(), parent_iri: None,
        });
        state.links.insert(format!("test:{id}"), vec![id.into()]);
        state.links.insert(format!("test:request-{id}"), vec![id.into()]);
    }
    state.links.insert("test:current".into(), selected.clone());
    let visible = select_history(&timeline, &state, &selected);
    assert_eq!(visible.len(), 5);
    let mut request = GenerateRequest {
        messages: visible.iter().map(|message| {
            let [StoredBlock::Text { text }] = message.content.as_slice() else {
                panic!("Expected text from the synthetic timeline");
            };
            ChatMessage::text(&message.role, text)
        }).collect(),
        max_tokens: Some(LOCAL_MAX_OUTPUT_TOKENS), temperature: None,
        system: Some("Responda em português usando somente os recibos do especialista presentes na conversa. Liste os dois códigos, sem inventar.".into()),
        blackboard_context: None, tools: None, supports_web_tools: false,
        thinking: Some(crate::ai::ThinkingConfig::Adaptive), tool_choice: None,
    };
    let index = state.index_text();
    assert!(index.contains("Objetivo C"));
    crate::ai::objective_context::prepare(&mut request, &selected, &index, "test:nova").unwrap();
    let mut history = LocalHistory::new(request.system.clone(), "", &request.messages);
    history.thinking = Some(gemma_thinking::CurrentThoughts::default());
    let prompt = gemma_thinking::render(&history.fit(|_| true));
    assert!(prompt.contains("âmbar-731") && prompt.contains("cobalto-482"));
    assert!(!prompt.contains("granada-159"));
    let start = Instant::now();
    let result = provider.generate_private(request).await;
    *RESIDENT_MODEL.lock().await = None;
    let elapsed = start.elapsed();
    let answer = result.unwrap();
    assert!(answer.content.contains("âmbar-731"), "Missing the obligation code ({} public characters, {} output tokens)", answer.content.chars().count(), answer.usage.as_ref().unwrap().output_tokens);
    assert!(answer.content.contains("cobalto-482"), "Missing the collection code");
    assert!(!answer.content.contains("granada-159"), "Unselected specialist data leaked");
    assert!(!answer.content.contains("<|") && answer.tool_calls.is_empty());
    println!("specialist results: scopes=2 excluded=1 rendered_tokens={} elapsed_ms={}",
        answer.usage.unwrap().input_tokens, elapsed.as_millis());
}


#[test]
fn compact_assert_catalog_includes_conditional_status_rule() {
    let tool = crate::commands::chat::loop_tools::build_conversation_tools()
        .into_iter().find(|tool| tool.name == "assert_individual").unwrap();
    let rendered = format_tools_for_prompt(&[tool]);
    for expected in ["operations: [{", "property_iri: string", "requiredFields",
        "allowedStatuses", "When required, include foundation:hasStatus",
        "one allowed status IRI", r#"values:[<|"|>foundation:Pending<|"|>]"#] {
        assert!(rendered.contains(expected), "Missing {expected:?} in local catalog");
    }
}

#[tokio::test]
#[ignore = "requires the installed Gemma 4 E4B GGUF and Metal"]
async fn thinking_e4b_asserts_a_synthetic_objective_with_required_status() {
    use crate::ai::functions::{execute_read_only_tool, execute_tool, ToolCall as FunctionCall};
    use crate::commands::chat_storage::ContentBlock as StoredBlock;

    let path = benchmark_model_path(std::path::Path::new(
        &std::env::var("V22_GEMMA_BENCH_MODEL").unwrap(),
    )).unwrap();
    let temp = tempfile::tempdir().unwrap();
    foundation_core::paths::configure("Foundation QA", "fixture.db", temp.path().to_str().unwrap());
    foundation_core::paths::set_foundation_dir(temp.path().to_path_buf());
    let mut conn = crate::ai::functions::delegation::fixture();
    use crate::eavto::{Object, Triple};
    crate::owl::assert_raw_triples_with_tx(&mut conn, &[
        Triple::new("foundation:Pending", "rdf:type", Object::Iri("foundation:Status".into())),
        Triple::new("foundation:Pending", "rdfs:label", Object::Literal {
            value: "Pendente".into(), datatype: Some("xsd:string".into()), language: None,
        }),
        Triple::new("foundation:Objective", "foundation:allowedStatus", Object::Iri("foundation:Pending".into())),
    ], "test").unwrap();

    let describe = FunctionCall {
        name: "describe_class".into(),
        arguments: serde_json::json!({"iris": ["foundation:Objective"], "reason": "Verificar os campos do objetivo"}),
    };
    let described = execute_read_only_tool(&conn, &describe);
    assert!(described.success, "{:?}", described.error);
    let body = described.result.unwrap();
    let class = &body["classes"][0];
    assert!(class["requiredFields"].as_array().unwrap().iter()
        .any(|field| field["property"] == "foundation:hasStatus"));
    // Use the real class metadata with the unrelated fields projected out.
    let projected = serde_json::json!({
        "iri": class["iri"], "requiredFields": class["requiredFields"],
        "allowedStatuses": class["allowedStatuses"],
    });
    let request = GenerateRequest {
        messages: vec![
            ChatMessage::text("user", r#"Crie um objetivo pendente chamado "Preparar relatório de QA"."#),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "describe-fixture".into(), name: describe.name, input: describe.arguments,
            }]),
            ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                tool_use_id: "describe-fixture".into(), content: projected, is_error: None,
            }]),
        ],
        max_tokens: Some(LOCAL_MAX_OUTPUT_TOKENS), temperature: None,
        system: Some("Execute a solicitação com a ferramenta de criação. Use o esquema de classe retornado. Inclua um reason curto em PT-BR.".into()),
        blackboard_context: None,
        tools: Some(crate::commands::chat::loop_tools::build_conversation_tools()
            .into_iter().filter(|tool| tool.name == "assert_individual").collect()),
        supports_web_tools: false, thinking: Some(crate::ai::ThinkingConfig::Adaptive), tool_choice: None,
    };
    let provider = LocalProvider::new(path);
    let started = Instant::now();
    let answer = provider.generate_private(request).await;
    *RESIDENT_MODEL.lock().await = None;
    let answer = answer.unwrap();
    let blocks = crate::commands::chat::response_content_to_blocks(&answer.content, &answer.tool_calls, &answer.thinking_blocks).unwrap();
    let calls = blocks.iter().filter(|block| matches!(block, StoredBlock::ToolUse { .. })).collect::<Vec<_>>();
    let [call] = calls.as_slice() else {
        panic!("Expected one synthetic creation call, got {}", answer.tool_calls.len());
    };
    let StoredBlock::ToolUse { name, input, reason, .. } = call else { unreachable!() };
    assert_eq!(name, "assert_individual");
    assert!(reason.is_some());
    let created = execute_tool(&mut conn, &FunctionCall { name: name.clone(), arguments: input.clone() }, None, None);
    assert!(created.success, "Synthetic tool input {input}: {:?}", created.error);
    let result = created.result.unwrap();
    assert_eq!(result["operationsCompleted"], 1);
    let iri = result["results"][0]["iri"].as_str().unwrap();
    assert_eq!(crate::owl::get_iri_property(&conn, iri, "foundation:hasStatus").unwrap().as_deref(),
        Some("foundation:Pending"));
    assert_eq!(crate::owl::get_literal_property(&conn, iri, "rdfs:label").unwrap().as_deref(),
        Some("Preparar relatório de QA"));
    println!("synthetic Objective created with Pending; elapsed_ms={}", started.elapsed().as_millis());
}
