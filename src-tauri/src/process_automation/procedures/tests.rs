use super::*;

#[test]
fn proofs_override_a_failure_and_empty_stays_empty() {
    let sample = choose(vec![
        Method::InvalidFilter,
        Method::Filtered,
        Method::Inspect,
        Method::Filtered,
    ]);
    assert!(sample.0.contains("search") && sample.0.contains("describe_individual"));
    assert!(!sample.0.contains("failed"));
    assert_eq!(sample.0.matches("search").count(), 1);
    assert!(sample.0.len() <= 250);
    assert!(choose(vec![]).0.is_empty());
    assert_eq!(
        choose(vec![Method::InvalidFilter; 3])
            .0
            .matches("failed")
            .count(),
        1
    );
}

use crate::eavto::{store, Object, Triple};
use serde_json::json;
fn link(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(s, p, Object::Iri(o.into()))
}
fn text(s: &str, p: &str, o: &str) -> Triple {
    Triple::new(
        s,
        p,
        Object::Literal {
            value: o.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        },
    )
}
fn save(c: &mut Connection, v: &[Triple]) -> i64 {
    store::assert_triples(c, v, "fixture").unwrap();
    owl::current_snapshot_tx(c).unwrap()
}
const KEY: &str = "test:execution";
const ORIGIN: &str = "test:conversation";
const A: &str = "test:widget-designer";
const T: &str = "test:sample";
const Q: &str = "Consulta Aurora";
fn query(op: &str) -> serde_json::Value {
    json!({"type":"individual","class_iri":"test:Product","filters":[{"detail":"test:field","operator":op,"value":"public"}]})
}
fn setup(failure: Option<&str>, reference: bool) -> Connection {
    let mut c = crate::ai::functions::delegation::fixture();
    let status = if failure.is_some() {
        "foundation:Rejected"
    } else {
        "foundation:Completed"
    };
    save(
        &mut c,
        &[
            link(ORIGIN, "foundation:hasParticipant", "foundation:ThisUser"),
            link(ORIGIN, "foundation:hasParticipant", "test:nova"),
            link(T, "rdf:type", "foundation:Task"),
            text(T, "rdfs:label", Q),
            link(T, "foundation:assignee", A),
            link(T, "foundation:delegatedFromConversation", ORIGIN),
            link("test:new", "foundation:assignee", A),
            link("test:new", "foundation:delegatedFromConversation", ORIGIN),
            link(KEY, "rdf:type", "foundation:AIConversation"),
            text(KEY, "rdfs:label", "Consulta Aurora — Execution"),
            link(KEY, "foundation:generatedByTask", T),
            link(KEY, "foundation:handledBy", A),
            link("test:Product", "rdf:type", "owl:Class"),
            link("test:field", "rdf:type", "owl:DatatypeProperty"),
            link("test:field", "rdfs:domain", "test:Product"),
            link("test:item", "rdf:type", "test:Product"),
            text("test:item", "test:field", "public"),
            text("test:item", "rdfs:label", "Private label"),
            link("test:node", "foundation:assignedAgent", A),
            link("test:node", "foundation:partOfProcess", "test:process"),
            link("test:node", "foundation:outputClass", "test:Product"),
            link("test:process", "rdf:type", "foundation:Process"),
        ],
    );
    let now = chrono::Utc::now().to_rfc3339();
    let run = save(
        &mut c,
        &[
            text(T, "foundation:startedAt", &now),
            text("test:step", "foundation:stepStartedAt", &now),
        ],
    );
    let result = crate::ai::functions::individual::search(&c, &query("="));
    assert!(result.success, "{:?}", result.error);
    let reply = result.result.unwrap();
    assert_eq!(reply["entities"][0]["id"], "test:item", "{reply}");
    let payload = failure
        .map(String::from)
        .unwrap_or_else(|| reply.to_string());
    save(
        &mut c,
        &[
            link("test:m", "foundation:partOfConversation", KEY),
            text("test:m", "foundation:sentAt", &now),
            link("test:m", "foundation:hasContentBlock", "test:use"),
            link("test:m", "foundation:hasContentBlock", "test:res"),
            text("test:use", "anthropic:toolName", "search"),
            text(
                "test:use",
                "anthropic:toolInput",
                &query(if failure.is_some() { "in" } else { "=" }).to_string(),
            ),
            link("test:res", "anthropic:resultOf", "test:use"),
            text(
                "test:res",
                "anthropic:isError",
                if failure.is_some() { "true" } else { "false" },
            ),
            text("test:res", "anthropic:resultContent", &payload),
        ],
    );
    save(
        &mut c,
        &[
            text(
                T,
                "foundation:result",
                if reference { "Found test:item" } else { "Done" },
            ),
            link(T, "foundation:hasStatus", status),
            link("test:receipt", "foundation:partOfConversation", ORIGIN),
        ],
    );
    let mut state = focus::load(&c, ORIGIN).unwrap();
    state.links.clear();
    state.objectives.clear();
    state.last_focus.clear();
    state.delegation_origins.insert(
        T.into(),
        focus::DelegationOrigin::load(&c, "test:user").unwrap(),
    );
    state.task_status.insert(T.into(), status.into());
    state.task_receipts.insert(
        json!([T, run]).to_string(),
        ("test:receipt".into(), "confirmed".into()),
    );
    focus::save(&mut c, ORIGIN, &state).unwrap();
    c
}
fn work() -> Work {
    Work::Task {
        task: "test:new".into(),
    }
}
fn run(c: &Connection, w: Work) -> Advice {
    let agent = if matches!(w, Work::Chat { .. }) {
        "test:nova"
    } else {
        A
    };
    select(
        c,
        &w,
        agent,
        &terms(Q),
        &["search".into()],
        vec![KEY.into()],
    )
}
#[test]
fn task_without_selection_requires_receipt_and_unchanged_data() {
    let mut c = setup(None, true);
    let mut participants =
        owl::get_all_iri_properties(&c, ORIGIN, "foundation:hasParticipant").unwrap();
    participants.sort();
    assert_eq!(participants, ["foundation:ThisUser", "test:nova"]);
    let example = run(&c, work());
    assert!(example.0.contains("search"), "{}", example.0);
    assert!(!example.0.contains("test:") && !example.0.contains("Private"));
    assert!(!run(
        &c,
        Work::Chat {
            origin: ORIGIN.into()
        }
    )
    .0
    .is_empty());
    assert!(run(
        &c,
        Work::Chat {
            origin: "other:conversation".into()
        }
    )
    .0
    .is_empty());
    assert!(select(&c, &work(), A, &terms(Q), &[], vec![KEY.into()])
        .0
        .is_empty());
    assert!(run(&c, Work::Task { task: T.into() }).0.is_empty());
    let mut state = focus::load(&c, ORIGIN).unwrap();
    let saved = state.task_receipts.clone();
    state.task_receipts.clear();
    focus::save(&mut c, ORIGIN, &state).unwrap();
    assert!(run(&c, work()).0.is_empty());
    state.task_receipts = saved;
    focus::save(&mut c, ORIGIN, &state).unwrap();
    save(&mut c, &[text("test:item", "rdfs:comment", "changed")]);
    assert!(run(&c, work()).0.is_empty());
}
#[test]
fn failures_are_conditional_and_reuse_never_grants_access() {
    assert!(run(&setup(None, false), work()).0.is_empty());
    assert!(run(&setup(Some("timeout"), false), work()).0.is_empty());
    let mut c = setup(Some("Unsupported search filter operator: in"), false);
    assert!(run(&c, work()).0.contains("failed"));
    save(
        &mut c,
        &[
            link(ORIGIN, "foundation:hasParticipant", "foundation:ThisUser"),
            link(ORIGIN, "foundation:hasParticipant", "test:other"),
        ],
    );
    assert!(run(&c, work()).0.is_empty());
    let mut changed = setup(None, true);
    save(
        &mut changed,
        &[text(
            "test:Product",
            "foundation:aiBehaviorRules",
            "Changed",
        )],
    );
    assert!(run(&changed, work()).0.is_empty());
}
#[test]
fn automation_matches_control_node_and_checked_output() {
    let mut c = setup(None, true);
    let step = || Work::Step {
        node: "test:node".into(),
        step: "test:current".into(),
    };
    save(
        &mut c,
        &[
            link(KEY, "foundation:generatedByStep", "test:step"),
            link("test:step", "foundation:executesStep", "test:node"),
            link("test:current", "foundation:executesStep", "test:node"),
            link("test:step", "foundation:belongsToExecution", "test:e1"),
            link("test:current", "foundation:belongsToExecution", "test:e2"),
            link("test:e1", "foundation:executesProcess", "test:process"),
            link("test:e2", "foundation:executesProcess", "test:process"),
            link(
                "test:step",
                "foundation:controlInstance",
                "foundation:ThisUser",
            ),
            link(
                "test:current",
                "foundation:controlInstance",
                "foundation:ThisUser",
            ),
            link("test:step", "foundation:hasStatus", "foundation:Completed"),
        ],
    );
    assert!(run(&c, step()).0.is_empty());
    save(
        &mut c,
        &[
            link("test:step", "foundation:executionOutput", "test:item"),
            text(
                "test:step",
                "foundation:stepFinishedAt",
                &chrono::Utc::now().to_rfc3339(),
            ),
        ],
    );
    assert!(!run(&c, step()).0.is_empty());
    save(
        &mut c,
        &[text("test:node", "foundation:instructions", "Changed")],
    );
    assert!(run(&c, step()).0.is_empty());
}

#[test]
#[ignore = "Dedicated process with isolated index"]
fn indexed_recurring_case() {
    let dir = tempfile::tempdir().unwrap();
    foundation_core::paths::configure("QA Procedure", "db", dir.path().to_str().unwrap());
    foundation_core::paths::set_foundation_dir(dir.path().to_owned());
    let db = setup(None, true);
    crate::search::init(&dir.path().join("index"), &db);
    let hits = crate::search::search(Q, Some("foundation:AIConversation"), 8);
    assert!(hits.iter().any(|s| s == KEY), "{hits:?}");
    let before = std::time::Instant::now();
    let advice = select(&db, &work(), A, &terms(Q), &["search".into()], hits);
    assert!(!advice.0.is_empty());
    println!(
        "elapsed={:?} tokens={}",
        before.elapsed(),
        crate::commands::chat_storage::tokenize_text(&advice.0)
    );
}

// @ac foundation:AcceptanceCriterion_1798558338626
// Deliberately scripted policy. Measures the extra retrieval and the cost
// of one redundant real local search. This is not a model quality benchmark.
#[test]
fn isolated_two_payloads_no_repeated_reads_or_duplicate_effects() {
    use crate::ai::{objective_context::parity_fixture, providers::procedural_fixture_request};
    let c = setup(None, true);
    let snapshot = owl::current_snapshot_tx(&c).unwrap();
    let mut request = parity_fixture();
    request.tools = Some(
        crate::ai::functions::get_tool_definitions()
            .into_iter()
            .filter(|t| t.name == "search")
            .collect(),
    );
    request.blackboard_context = None;
    request.max_tokens = Some(100);
    for claude in [true, false] {
        for reuse in [false, true] {
            let before = std::time::Instant::now();
            let hint = if reuse {
                run(&c, work())
            } else {
                Advice::default()
            };
            let elapsed = before.elapsed();
            let mut total = 0;
            let mut initial = None;
            for round in 0..2 {
                let mut req = request.clone();
                hint.apply(&mut req, 65536);
                let payload = procedural_fixture_request(req, claude);
                assert_eq!(payload.matches("Prior evidence").count(), reuse as usize);
                if let Some(first) = &initial {
                    assert_eq!(first, &payload);
                }
                initial = Some(payload.clone());
                // Simulate the agent trying a stale operator only if it did
                // not receive a verified method (controlled ablation).
                let op = if round == 0 && !payload.contains("verified property filters") {
                    "in"
                } else {
                    "="
                };
                let result = crate::ai::functions::individual::search(&c, &query(op));
                total += 1;
                if result.success {
                    let data = result.result.unwrap();
                    assert_eq!(data["total"], 1);
                    assert_eq!(data["entities"][0]["id"], "test:item");
                    break;
                }
                assert!(result
                    .error
                    .unwrap()
                    .contains("Unsupported search filter operator"));
            }
            assert_eq!(total, if reuse { 1 } else { 2 });
            assert_eq!(owl::current_snapshot_tx(&c).unwrap(), snapshot);
            let mut near = request.clone();
            hint.apply(&mut near, 1);
            assert!(near.blackboard_context.is_none());
            println!("simulated claude={claude} hint={reuse} reads={total} calls={total} tx_delta=0 tokens={} select={elapsed:?} elapsed={:?}",
                crate::commands::chat_storage::tokenize_text(&hint.0), before.elapsed());
        }
    }
}
