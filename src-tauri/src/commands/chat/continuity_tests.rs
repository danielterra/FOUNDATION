// @solution foundation:Solution_1798560208111
//! Provider boundary tests. A hit means the simulated provider can see all
//! required evidence. It is not a measurement of live model accuracy.
use super::{delegation_routing, focus, message_utils};
use crate::ai::{functions::delegation, objective_context, providers, GenerateRequest};
use crate::commands::chat_storage::{AIConversationMessage as Message, ContentBlock};
use serde_json::json;

fn item(id: &str, role: &str, value: &str) -> Message {
    Message {
        iri: id.into(),
        role: role.into(),
        content: vec![ContentBlock::Text { text: value.into() }],
        timestamp: 0,
        token_count: None,
        model: None,
        stop_reason: None,
        input_tokens: None,
        output_tokens: None,
        tool_result_refs: vec![],
    }
}

#[test]
fn standalone_delegation_is_idempotent_and_does_not_require_or_create_a_goal() {
    let mut db = delegation::fixture();
    let c = "test:conversation";
    focus::save(&mut db, c, &focus::FocusState::default()).unwrap();
    let args = json!({"agent_iri":"test:widget-designer","objective_iri":null,
        "instruction":"Review the layout","expected_result":"Validated layout"});
    let dispatch = |db: &mut crate::owl::Connection| {
        let result = delegation::retry::dispatch(
            db,
            c,
            "test:assistant",
            "test:user",
            &args,
            true,
            true,
            None,
        );
        assert!(result.success, "{:?}", result.error);
        result.result.unwrap()["results"][0]["iri"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let task = dispatch(&mut db);
    assert_eq!(task, dispatch(&mut db));
    let state = focus::load(&db, c).unwrap();
    assert!(state.objectives.is_empty() && state.task_origins[&task].is_empty());
    assert_eq!(state.delegation_origins.len(), 1);
    assert_eq!(state.delegation_origins[&task].user_message, "test:user");
    assert!(
        crate::owl::get_iri_property(&db, &task, "foundation:taskObjective")
            .unwrap()
            .is_none()
    );
    let users = ["test:user".to_string()];
    let tasks = state.recent_work(&db, c, &users).unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["status"], "foundation:InProgress");
    assert_eq!(tasks[0]["task"], task);
    assert_eq!(tasks[0]["agent"], "test:widget-designer");
    assert!(state
        .recent_work(&db, "test:other", &users)
        .unwrap()
        .is_empty());
    let mut forged = state.clone();
    forged
        .delegation_specialists
        .insert(task.clone(), "test:other".into());
    assert!(forged.recent_work(&db, c, &users).unwrap().is_empty());
    use crate::eavto::{Object, Triple};
    crate::owl::assert_raw_triples_with_tx(
        &mut db,
        &[Triple::new(
            "test:user",
            "foundation:hasContentBlock",
            Object::Iri("test:edited".into()),
        )],
        "test",
    )
    .unwrap();
    assert!(state.recent_work(&db, c, &users).unwrap().is_empty());
    let duplicate = delegation::retry::dispatch(
        &mut db,
        c,
        "test:assistant",
        "test:user",
        &args,
        true,
        true,
        None,
    );
    assert!(!duplicate.success);
    assert_eq!(
        focus::load(&db, c).unwrap().delegation_origins,
        state.delegation_origins
    );
}

#[test]
fn conversation_topic_change_is_not_a_request_to_create_an_objective() {
    let db = delegation::fixture();
    let state = focus::FocusState::default();
    let plan = delegation_routing::plan_turn(
        &db,
        "test:nova",
        "Mudando de assunto, quero revisar o mapa",
        None,
        false,
        &state,
    )
    .unwrap();
    assert!(plan.focus_ids.is_empty() && plan.delegation.is_none());
}

fn sample(case: &str) -> (focus::FocusState, Vec<Message>, Vec<&'static str>) {
    let mut s = focus::FocusState::default();
    let mut rows = vec![
        item("u", "user", "Verifique o relatório AZUL-91"),
        item("a", "assistant", "Encaminhei a consulta T-91"),
    ];
    let mut expect = vec!["AZUL-91", "T-91"];
    let mut follow = "e aí?";
    let mut receipt = |key: &str, id: &str| {
        s.task_receipts
            .insert(key.into(), (id.into(), "digest".into()));
        s.links.insert(id.to_string(), vec!["P".into()]);
    };
    match case {
        "status" | "restart" => {
            receipt("taskA", "r");
            rows.push(item("r", "assistant", "T-91 pronta, sete resultados"));
            expect.push("sete resultados");
            if case == "restart" {
                s = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            }
        }
        "standalone" => {
            follow = "E a data de entrega?";
        }
        "switch" => {
            rows.extend([
                item("b", "user", "Agora a agenda LIMA-32"),
                item("c", "assistant", "Dia 12"),
            ]);
            expect.extend(["LIMA-32", "Dia 12"]);
            follow = "Voltemos ao primeiro pedido";
        }
        "edit" => {
            rows[0] = item("u", "user", "Versão revisada AZUL-91");
            expect.push("Versão revisada");
            follow = "continue";
        }
        "reverse" => {
            receipt("taskA", "ra");
            receipt("taskB", "rb");
            rows.extend([
                item("b", "user", "Verifique o resumo VERDE-32"),
                item("c", "assistant", "Enviei T-32"),
                item("rb", "assistant", "T-32 pronta, valor 32"),
                item("ra", "assistant", "T-91 pronta, valor 91"),
            ]);
            expect.extend(["VERDE-32", "T-32 pronta, valor 32", "T-91 pronta, valor 91"]);
            follow = "Como ficaram os dois?";
        }
        "personal" => {
            s.links.insert("u".into(), vec!["P".into()]);
            follow = "Reveja o objetivo pessoal da primeira consulta";
        }
        "summary" => {
            rows.insert(
                0,
                item("synthetic:summary_1", "user", "Decisão anterior VERÃO-82"),
            );
            expect.push("VERÃO-82");
            follow = "Qual a decisão anterior?";
        }
        "isolation" => {
            s = serde_json::from_value(json!({"quarantinedMessages":["q"]})).unwrap();
            rows.insert(0, item("q", "user", "NEVER_DISCLOSE"));
        }
        _ => unreachable!(),
    }
    rows.push(item("now", "user", follow));
    expect.push(follow);
    for row in &rows {
        s.links.entry(row.iri.clone()).or_default();
    }
    (s, rows, expect)
}

#[test]
fn conversation_provider_continuity_matrix() {
    let mut missed = Vec::new();
    for case in [
        "status",
        "standalone",
        "restart",
        "switch",
        "edit",
        "reverse",
        "personal",
        "summary",
        "isolation",
    ] {
        let (state, rows, required) = sample(case);
        for claude in [true, false] {
            for warm in [false, true] {
                let mut times = vec![];
                let mut estimate = 0;
                let mut correct = 0;
                // Compare the stable prefix of a different follow-up in the
                // same conversation. No access to a live provider or its KV cache.
                let mut prefix = String::new();
                let mut costs = vec![];
                let (mut input, mut shared) = (0, 0);
                for repeat in 0..=20 {
                    let started = std::time::Instant::now();
                    let messages = focus::select_history(&rows, &state, &[])
                        .into_iter()
                        .map(message_utils::message_to_api_format)
                        .collect();
                    let mut req = GenerateRequest {
                        messages,
                        system: Some("Responder em português".into()),
                        max_tokens: Some(1024),
                        tools: Some(vec![delegation::definition()]),
                        blackboard_context: None,
                        temperature: None,
                        supports_web_tools: false,
                        tool_choice: None,
                        thinking: None,
                    };
                    let ready =
                        objective_context::prepare(&mut req, &[], "[]", "test:nova").is_ok();
                    estimate = objective_context::estimate(&req);
                    let schema = serde_json::to_string(&req.tools).unwrap();
                    if repeat == 0 {
                        // The preceding generation shares the history but not the new request.
                        req.messages.pop();
                        req.messages
                            .push(crate::ai::ChatMessage::text("user", "Outro pedido"));
                    }
                    let payload = providers::procedural_fixture_request(req, claude);
                    let elapsed = started.elapsed().as_nanos();
                    let wire = format!("{schema}\n{payload}");
                    use crate::commands::chat_storage::tokenize_text;
                    if repeat == 0 {
                        if warm {
                            prefix = wire;
                        }
                        continue;
                    }
                    if repeat == 1 {
                        input = tokenize_text(&wire);
                        assert!(input > 0);
                        if warm {
                            let identical = prefix
                                .chars()
                                .zip(wire.chars())
                                .take_while(|(a, b)| a == b)
                                .map(|(c, _)| c.len_utf8())
                                .sum();
                            prefix.truncate(identical);
                            shared = tokenize_text(&prefix);
                            assert!(shared > 0 && shared < input);
                        }
                    }
                    times.push(elapsed);
                    let after = std::time::Instant::now();
                    let rest = wire.strip_prefix(&prefix).unwrap();
                    let suffix_tokens = tokenize_text(rest);
                    costs.push(elapsed + after.elapsed().as_nanos());
                    assert!(suffix_tokens > 0);
                    let visible = format!("{prefix}{rest}");
                    if ready
                        && required.iter().all(|needle| visible.contains(needle))
                        && !visible.contains("NEVER_DISCLOSE")
                    {
                        correct += 1;
                    }
                }
                costs.sort_unstable();
                println!("WIRE case={case} claude={claude} cache={warm} input={input} shared={shared} p50ns={} p95ns={}",costs[9],costs[18]);
                times.sort_unstable();
                println!("NAT case={case} claude={claude} cache={warm} ok={correct} est={estimate} p50ns={} p95ns={}",times[9],times[18]);
                if correct < 19 {
                    missed.push((case, claude, warm, correct));
                }
            }
        }
    }
    assert!(missed.is_empty(), "{missed:?}");
}
