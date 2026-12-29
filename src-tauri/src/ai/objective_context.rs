//! Provider-independent projection of the current objective context.
// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798410424443
// @ac foundation:AcceptanceCriterion_1798410424422
// @ac foundation:AcceptanceCriterion_1798410424463
use super::{
    providers::{ContentBlock, MessageContent},
    ChatMessage, GenerateRequest,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn request(messages: Vec<ChatMessage>) -> GenerateRequest {
        GenerateRequest {
            messages,
            max_tokens: Some(2048),
            temperature: None,
            system: Some("system".into()),
            blackboard_context: None,
            tools: None,
            supports_web_tools: false,
            thinking: None,
            tool_choice: None,
        }
    }

    #[test]
    fn index_is_once_before_open_tool_chain_and_focus_is_canonical() {
        let mut req = request(vec![
            ChatMessage::text("user", "request"),
            ChatMessage::with_blocks(
                "assistant",
                vec![ContentBlock::ToolUse {
                    id: "call".into(),
                    name: "read".into(),
                    input: serde_json::json!({}),
                }],
            ),
            ChatMessage::with_blocks(
                "user",
                vec![ContentBlock::ToolResult {
                    tool_use_id: "call".into(),
                    content: "value".into(),
                    is_error: None,
                }],
            ),
        ]);
        prepare(
            &mut req,
            &["B".into(), "A".into()],
            "A active; B active",
            "agent",
        )
        .unwrap();
        let first = serde_json::to_string(&message_view(&req.messages)).unwrap();
        prepare(
            &mut req,
            &["A".into(), "B".into()],
            "A active; B active",
            "agent",
        )
        .unwrap();
        assert_eq!(first, serde_json::to_string(&message_view(&req.messages)).unwrap());
        assert_eq!(first.matches("A active; B active").count(), 1);
        assert_eq!(req.messages.len(), 3);
        assert!(serde_json::to_string(&message_view(&req.messages[..1]))
            .unwrap()
            .contains("request"));
    }

    #[test]
    fn removes_only_complete_old_turns_and_keeps_current_chain() {
        let mut req = request(vec![
            ChatMessage::text("user", "old ".repeat(6000)),
            ChatMessage::text("assistant", "old reply"),
            ChatMessage::text("user", "recent"),
            ChatMessage::text("assistant", "recent reply"),
            ChatMessage::text("user", "current"),
        ]);
        prepare(&mut req, &["A".into()], "active", "agent").unwrap();
        assert_eq!(req.messages.len(), 3);
        assert!(serde_json::to_string(&message_view(&req.messages))
            .unwrap()
            .contains("current"));
    }
    #[test]
    fn blocks_reprepare_without_duplicating_or_changing_tool_pairs() {
        let mut req = request(vec![
            ChatMessage::with_blocks(
                "user",
                vec![ContentBlock::Text {
                    text: "question".into(),
                }],
            ),
            ChatMessage::with_blocks(
                "assistant",
                vec![ContentBlock::ToolUse {
                    id: "x".into(),
                    name: "read".into(),
                    input: serde_json::json!({}),
                }],
            ),
            ChatMessage::with_blocks(
                "user",
                vec![ContentBlock::ToolResult {
                    tool_use_id: "x".into(),
                    content: "result".into(),
                    is_error: None,
                }],
            ),
        ]);
        prepare(
            &mut req,
            &["B".into(), "A".into()],
            r#"[{"id":"C"}]"#,
            "agent",
        )
        .unwrap();
        let first = serde_json::to_string(&message_view(&req.messages)).unwrap();
        let scope = cache_scope(&req.messages).unwrap().1.to_owned();
        prepare(
            &mut req,
            &["A".into(), "B".into()],
            r#"[{"id":"C"}]"#,
            "agent",
        )
        .unwrap();
        assert_eq!(first, serde_json::to_string(&message_view(&req.messages)).unwrap());
        assert_eq!(scope, cache_scope(&req.messages).unwrap().1);
        assert!(first.contains("selectedObjectiveIris"));
        assert!(first.contains("activeObjectives"));
    }

    #[test]
    fn policy_changes_invalidate_but_global_index_changes_do_not_change_scope() {
        let mut req = request(vec![ChatMessage::text("user", "question")]);
        prepare(&mut req, &["A".into()], "C pending", "agent").unwrap();
        let (policy, focus) = cache_scope(&req.messages).unwrap();
        let original = (policy.to_owned(), focus.to_owned());
        prepare(&mut req, &["A".into()], "C complete", "agent").unwrap();
        assert_eq!(
            cache_scope(&req.messages).unwrap(),
            (original.0.as_str(), original.1.as_str())
        );
        prepare(&mut req, &["A".into()], "C complete", "other-agent").unwrap();
        assert_ne!(cache_scope(&req.messages).unwrap().0, original.0);
    }
}

pub(crate) const INPUT_TARGET: usize = 5_000;
// Internal metadata on a user message only. This sentinel is not a tool ID
// or an ontology IRI and is never serialized to a provider.
const SCOPE_REF: &str = "__objective_context_scope_v1";
const INDEX_START: &str = "\n\n[Current active objectives]\n";
const INDEX_END: &str = "\n[/Current active objectives]";

pub(crate) fn is_plain_continuation(content: &str) -> bool {
    let normalized = content
        .split_whitespace()
        .map(|word| word.trim_matches(|ch: char| matches!(ch, '.' | ',' | '!' | '?' | '…')))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut request = normalized.as_str();
    for phrase in ["por favor ", "please "] {
        if let Some(rest) = request.strip_prefix(phrase) {
            request = rest;
            break;
        }
    }
    for phrase in [" por favor", " please"] {
        if let Some(rest) = request.strip_suffix(phrase) {
            request = rest;
            break;
        }
    }
    matches!(
        request,
        "ok" | "sim" | "pode sim" | "pode tentar novamente" | "pode tentar de novo"
            | "continue" | "continua" | "continuar" | "pode continuar" | "vamos continuar"
            | "prossiga" | "siga em frente" | "go on" | "carry on" | "keep going"
    )
}

// A short confirmation is part of its preceding request. Keep the complete
// exchange together when the local adapter measures the actual model template.
pub(super) fn continuation(message: &ChatMessage) -> bool {
    match &message.content {
        MessageContent::Text(text) => is_plain_continuation(text),
        MessageContent::ContentBlocks(blocks) => match blocks.as_slice() {
            [ContentBlock::Text { text }] => is_plain_continuation(text),
            [ContentBlock::Text { text: clock }, ContentBlock::Text { text }]
                if clock.starts_with("Current date/time: ") => is_plain_continuation(text),
            _ => false,
        },
    }
}

pub(crate) fn is_request(message: &ChatMessage) -> bool {
    !message.is_context_continuation
        && !message.is_context_summary
        && message.role == "user"
        && match &message.content {
            MessageContent::Text(_) => true,
            MessageContent::ContentBlocks(blocks) => {
                !blocks.is_empty()
                    && !blocks
                        .iter()
                        .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
            }
        }
}

// ChatMessage uses a flattened untagged content enum. Serialize the
// provider-visible fields explicitly for estimates, without private metadata.
fn message_view(messages: &[ChatMessage]) -> Vec<(&str, &MessageContent)> {
    messages.iter().map(|m| (m.role.as_str(), &m.content)).collect()
}

// This is a conservative projection for providers without a local tokenizer.
// The local adapter must also enforce its actual rendered-token and memory limits.
pub(crate) fn estimate(request: &GenerateRequest) -> usize {
    let bytes = serde_json::to_vec(&(
        &request.system,
        &request.tools,
        &request.blackboard_context,
        message_view(&request.messages),
    ))
    .map_or(usize::MAX, |bytes| bytes.len());
    bytes.saturating_add(2) / 3 + 32usize.saturating_mul(request.messages.len().saturating_add(3))
}

fn scope_digest(focus_ids: &[String], agent_id: &str, request: &GenerateRequest) -> String {
    use sha2::{Digest, Sha256};
    let mut ids = focus_ids.to_vec();
    ids.sort();
    ids.dedup();
    // The rendered tool definitions are also the effective tool permission set.
    let mut tools = request.tools.clone().unwrap_or_default();
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    let hash = |bytes: Vec<u8>| hex::encode(Sha256::digest(bytes));
    let policy = serde_json::to_vec(&(2u8, agent_id, &tools)).expect("serializable context policy");
    let focus = serde_json::to_vec(&ids).expect("serializable focus");
    format!("{}:{}", hash(policy), hash(focus))
}

pub(crate) fn cache_scope(messages: &[ChatMessage]) -> Option<(&str, &str)> {
    messages.iter().rev().find_map(|message| {
        message
            .tool_result_refs
            .iter()
            .find(|(kind, _)| kind == SCOPE_REF)
            .and_then(|(_, value)| value.split_once(':'))
    })
}

fn remove_index(message: &mut ChatMessage) {
    if !message
        .tool_result_refs
        .iter()
        .any(|(kind, _)| kind == SCOPE_REF)
    {
        return;
    }
    let strip = |text: &mut String| {
        if let Some(start) = text.rfind(INDEX_START) {
            if text.ends_with(INDEX_END) {
                text.truncate(start);
            }
        }
    };
    match &mut message.content {
        MessageContent::Text(text) => strip(text),
        MessageContent::ContentBlocks(blocks) => {
            for block in blocks.iter_mut() {
                if let ContentBlock::Text { text } = block {
                    strip(text);
                }
            }
            blocks.retain(|block| !matches!(block, ContentBlock::Text { text } if text.is_empty()));
        }
    }
    message
        .tool_result_refs
        .retain(|(kind, _)| kind != SCOPE_REF);
}

/// Project only complete historical turns. The current request, open tool
/// chain, instructions and complete active-objective index remain indivisible.
pub(crate) fn prepare(
    request: &mut GenerateRequest,
    focus_ids: &[String],
    index_text: &str,
    agent_id: &str,
) -> Result<(), String> {
    for message in &mut request.messages {
        remove_index(message);
    }
    // @ac foundation:AcceptanceCriterion_1798410424443
    let mut seen_request = false;
    for message in &mut request.messages {
        if is_request(message) {
            message.is_context_continuation = seen_request && continuation(message);
            seen_request = true;
        }
    }
    let current = request
        .messages
        .iter()
        .rposition(is_request)
        .ok_or_else(|| "Objective context requires a current user request".to_string())?;
    let digest = scope_digest(focus_ids, agent_id, request);
    // Encode as data so an objective title cannot introduce template markers.
    let mut selected = focus_ids.to_vec();
    selected.sort();
    selected.dedup();
    let active = serde_json::from_str::<serde_json::Value>(index_text)
        .unwrap_or_else(|_| serde_json::Value::String(index_text.to_owned()));
    let index = serde_json::to_string(&serde_json::json!({
        "selectedObjectiveIris": selected, "activeObjectives": active
    }))
    .map_err(|e| e.to_string())?
    .replace('<', "\\u003c")
    .replace('>', "\\u003e");
    let suffix = format!("{INDEX_START}{index}{INDEX_END}");
    match &mut request.messages[current].content {
        MessageContent::Text(text) => text.push_str(&suffix),
        MessageContent::ContentBlocks(blocks) => blocks.push(ContentBlock::Text { text: suffix }),
    }
    request.messages[current]
        .tool_result_refs
        .push((SCOPE_REF.into(), digest));

    // Remove complete old turns in one pass. Keep a small prior turn only
    // when the mandatory current context already exceeds the soft target.
    let starts: Vec<usize> = request.messages.iter().enumerate()
        .filter_map(|(i, m)| is_request(m).then_some(i)).collect();
    let mut projected = estimate(request);
    let mut end = starts.first().copied().unwrap_or(0);
    for pair in starts.windows(2) {
        if projected <= INPUT_TARGET { break; }
        if request.messages[pair[0]..pair[1]].iter().any(|m| m.is_context_summary) { break; }
        let removed = serde_json::to_vec(&message_view(&request.messages[pair[0]..pair[1]]))
            .map_or(usize::MAX, |bytes| bytes.len());
        let cost = removed / 3 + 32 * (pair[1] - pair[0]);
        let last_previous = pair[1] == *starts.last().unwrap_or(&0);
        if last_previous && cost <= 256 && projected.saturating_sub(cost) > INPUT_TARGET { break; }
        projected = projected.saturating_sub(cost);
        end = pair[1];
    }
    if let Some(&start) = starts.first() {
        if end > start {
            request.messages.drain(start..end);
        }
    }
    let estimated = estimate(request);
    if estimated > INPUT_TARGET {
        #[cfg(not(test))]
        crate::commands::log_backend(
            "info",
            &format!(
                "[AI CONTEXT] expanded target={} estimated={} reason=indivisible_required_context",
                INPUT_TARGET, estimated
            ),
        );
    }
    // The adapter reports a hard model limit explicitly. Required context may
    // exceed the soft target; never silently truncate it to meet the target.
    Ok(())
}

#[cfg(test)]
pub(crate) fn parity_fixture() -> GenerateRequest {
    let mut request = GenerateRequest {
        messages: vec![
            ChatMessage::text("user", "Compare A and B"),
            ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                id: "call-1".into(), name: "read".into(), input: serde_json::json!({"id":"A"})
            }]),
            ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".into(), content: "fresh result".into(), is_error: None
            }]),
        ],
        max_tokens: Some(2048), temperature: None, system: Some("system".into()),
        blackboard_context: None, tools: None, supports_web_tools: false,
        thinking: None, tool_choice: None,
    };
    prepare(&mut request, &["B".into(), "A".into()], r#"[{"id":"A"},{"id":"B"},{"id":"C"}]"#, "nova").unwrap();
    request
}

#[cfg(test)]
pub(crate) fn assert_parity_payload(value: &impl serde::Serialize) {
    let text = serde_json::to_string(value).unwrap();
    assert_eq!(text.matches("[Current active objectives]").count(), 1);
    for required in ["selectedObjectiveIris", "activeObjectives", "Compare A and B", "call-1", "fresh result"] {
        assert!(text.contains(required), "missing {required}");
    }
    assert!(!text.contains(SCOPE_REF));
}

// Exercise provider serializers with preselected histories. Routing and history
// selection are tested separately by the coordinator after integration.
#[cfg(test)]
pub(crate) fn assert_objective_sequence(mut render: impl FnMut(GenerateRequest) -> String) {
    use serde_json::json;
    let cases: &[(&[&str], &str, &str, &[&str], &[&str])] = &[
        (&["A"], "A-original", "C-old", &["A-original"], &["B-only", "A-delayed"]),
        (&["B"], "B-only", "C-old", &["B-only"], &["A-original", "A-delayed"]),
        (&["A"], "A-original", "C-new", &["A-original"], &["B-only", "A-delayed"]),
        (&["A", "B"], "shared-AB A-original B-only", "C-new", &["shared-AB", "A-original", "B-only"], &["A-delayed"]),
        (&["B", "A"], "shared-AB A-original B-only", "C-new", &["shared-AB", "A-original", "B-only"], &["A-delayed"]),
        (&["A"], "A-corrected A-delayed", "C-new", &["A-corrected", "A-delayed"], &["A-original", "B-only"]),
        (&["B"], "B-only", "C-new", &["B-only"], &["A-corrected", "A-delayed"]),
    ];
    let mut scopes = Vec::new();
    let mut prefixes = Vec::new();
    for (ids, history, c_state, expected, forbidden) in cases {
        let mut request = GenerateRequest {
            messages: vec![
                ChatMessage::text("user", *history),
                ChatMessage::with_blocks("assistant", vec![ContentBlock::ToolUse {
                    id: "call-1".into(), name: "read".into(), input: json!({"id":"selected"})
                }]),
                ChatMessage::with_blocks("user", vec![ContentBlock::ToolResult {
                    tool_use_id: "call-1".into(), content: "fresh result".into(), is_error: None
                }]),
            ],
            max_tokens: Some(2048), temperature: None, system: Some("stable system".into()),
            blackboard_context: None,
            tools: Some(vec![crate::ai::providers::ToolDefinition {
                name: "read".into(), description: "stable tool".into(), input_schema: json!({"type":"object"})
            }]),
            supports_web_tools: false, thinking: None, tool_choice: None,
        };
        let focus: Vec<String> = ids.iter().map(|s| (*s).to_owned()).collect();
        let index = json!([{"id":"A"},{"id":"B"},{"id":"C","state":c_state}]).to_string();
        prepare(&mut request, &focus, &index, "nova").unwrap();
        let (policy, scope) = cache_scope(&request.messages).unwrap();
        scopes.push((policy.to_owned(), scope.to_owned()));
        let payload = render(request);
        assert_eq!(payload.matches(INDEX_START.trim()).count(), 1);
        assert!(!payload.contains(SCOPE_REF));
        for &value in *expected { assert!(payload.contains(value), "missing {value}"); }
        for &value in *forbidden { assert!(!payload.contains(value), "cross-scope {value}"); }
        assert_eq!(payload.matches("shared-AB").count(), usize::from(ids.len() == 2));
        assert!(payload.contains("fresh result"));
        prefixes.push(payload.split(INDEX_START.trim()).next().unwrap().to_owned());
    }
    assert_eq!(scopes[0], scopes[2]); // C changes only the dynamic index.
    assert_eq!(prefixes[0], prefixes[2]);
    assert_eq!(scopes[3], scopes[4]); // A+B and B+A are the same scope.
    assert_eq!(prefixes[3], prefixes[4]);
    assert_eq!(scopes[1], scopes[6]); // Delayed A does not change B.
    assert_eq!(prefixes[1], prefixes[6]);
}
