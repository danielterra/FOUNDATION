// @story foundation:UserStory_1773680943014
// @ac foundation:AcceptanceCriterion_1798553945544
use super::{
    checked_entity, derive_query_terms, format_context, recall_candidates,
    selection::{Candidates, Policy},
    should_retrieve, SubconsciousEntity as Entity,
};
use crate::{
    ai::{objective_context, tool_scope::load_scope, GenerateRequest},
    commands::{
        chat::{message_utils::inject_subconscious_context, settings::AgentConfig},
        chat_storage::{load_content_blocks, ContentBlock},
    },
    owl::{Connection, DbExecutor, Individual, Object},
};
use serde::{Deserialize, Serialize};
use tauri::Emitter;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Snapshot {
    binding: String,
    pub(super) selected: Vec<Entity>,
    pub(super) route: String,
}
fn binding(message: &str, text: &str, agent: &str, model: &str, endpoint: &str) -> String {
    use sha2::{Digest, Sha256};
    let policy = std::env::var("FOUNDATION_MEMORY_SELECTOR").unwrap_or_default();
    hex::encode(Sha256::digest(
        serde_json::to_vec(&(1u8, message, text, agent, model, endpoint, policy)).unwrap(),
    ))
}
// Keep the existing JSON array contract. Old readers ignore the extra metadata,
// old selections lacking a binding are display-only and never replayed.
#[derive(Serialize, Deserialize)]
struct SavedFact {
    #[serde(flatten)]
    fact: Entity,
    binding: String,
    route: String,
}
// @ac foundation:AcceptanceCriterion_1798557125916
// Empty outcomes carry no synthetic fact. Only a verified, bound miss may be replayed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum NoFacts {
    Empty,
    Skipped,
    Failed,
}
#[derive(Serialize, Deserialize)]
struct WithoutFacts {
    binding: String,
    state: NoFacts,
}
impl NoFacts {
    fn status(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

pub(in crate::commands::chat) fn presentation(
    raw: Option<&str>,
) -> (Option<&'static str>, Vec<Entity>) {
    let Some(raw) = raw else {
        return (None, vec![]);
    };
    if let Ok(status) = serde_json::from_str::<WithoutFacts>(raw) {
        return (Some(status.state.status()), vec![]);
    }
    let facts = serde_json::from_str::<Vec<Entity>>(raw).unwrap_or_default();
    ((!facts.is_empty()).then_some("found"), facts)
}

type Feedback<'a> = (
    &'a tauri::AppHandle,
    &'a crate::commands::chat::cancellation::AiCancellationState,
);
fn signal(live: Option<Feedback<'_>>, conversation: &str, message: &str, state: &str) {
    let Some((app, turns)) = live else { return };
    if state == "skipped" {
        return;
    }
    if let Some(mut event) = turns.activity(conversation, "recall", state, None, Some("thinking")) {
        event["messageId"] = serde_json::json!(message);
        app.emit("ai-status", event).ok();
    }
}
fn notify(live: Option<Feedback<'_>>, conversation: &str, message: &str) {
    if let Some((app, _)) = live {
        app.emit(
            "chat-message-added",
            serde_json::json!({
                "conversationId":conversation, "recallMessageId":message,
            }),
        )
        .ok();
    }
}

async fn without_facts(
    live: Option<Feedback<'_>>,
    db: &DbExecutor,
    conversation: &str,
    msg: &str,
    text: &str,
    key: String,
    state: NoFacts,
) {
    signal(live, conversation, msg, state.status());
    let id = msg.to_owned();
    let expected = text.to_owned();
    let saved = db
        .write(move |conn| {
            if message_text(conn, &id).as_deref() != Some(expected.as_str()) {
                return Err("Changed input".into());
            }
            let value = serde_json::to_string(&WithoutFacts {
                binding: key,
                state,
            })
            .map_err(|e| e.to_string())?;
            if crate::owl::get_literal_property(conn, &id, "foundation:subconsciousContext")
                .map_err(|e| e.to_string())?
                .as_deref()
                != Some(&value)
            {
                store_raw(conn, &id, value)?;
            }
            Ok(String::new())
        })
        .await
        .is_ok();
    if saved {
        notify(live, conversation, msg);
    }
    crate::commands::log_backend(
        "debug",
        &format!("[associative] outcome={} persisted={saved}", state.status()),
    );
}

impl Snapshot {
    fn encode(&self) -> Result<String, String> {
        if self.selected.is_empty() {
            return serde_json::to_string(&WithoutFacts {
                binding: self.binding.clone(),
                state: NoFacts::Empty,
            })
            .map_err(|e| e.to_string());
        }
        let rows = self
            .selected
            .iter()
            .map(|e| SavedFact {
                fact: e.clone(),
                binding: self.binding.clone(),
                route: self.route.clone(),
            })
            .collect::<Vec<_>>();
        serde_json::to_string(&rows).map_err(|e| e.to_string())
    }
    fn decode(raw: &str, key: &str) -> Option<Self> {
        if let Ok(s) = serde_json::from_str::<WithoutFacts>(raw) {
            return (s.state == NoFacts::Empty && s.binding == key).then(|| Self {
                binding: s.binding,
                selected: vec![],
                route: "replay".into(),
            });
        }
        let rows = serde_json::from_str::<Vec<SavedFact>>(raw).ok()?;
        if rows.is_empty() {
            return None;
        }
        if rows.iter().any(|row| row.binding != key) {
            return None;
        }
        Some(Self {
            binding: key.to_owned(),
            route: "replay".into(),
            selected: rows.into_iter().map(|r| r.fact).collect(),
        })
    }
}
pub(in crate::commands::chat) fn clear_selection(
    conn: &mut Connection,
    message: &str,
) -> Result<(), String> {
    Individual::new(message)
        .replace_property_literals(conn, "foundation:subconsciousContext", vec![], "chat")
        .map_err(|e| e.to_string())
}
fn message_text(conn: &Connection, message: &str) -> Option<String> {
    Some(
        load_content_blocks(conn, message)
            .ok()?
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}
fn permitted(conn: &Connection, agent: &str) -> bool {
    load_scope(conn, agent)
        .is_ok_and(|scope| scope.chat_allows("search") && scope.chat_allows("describe_individual"))
}

impl Snapshot {
    // Never trust a cached label, literal or permission just because it came
    // from this conversation. No new search or classification on a cache hit.
    pub(super) fn valid(&self, conn: &Connection, text: &str, binding: &str, agent: &str) -> bool {
        if self.binding != binding || self.selected.len() > 4 || !permitted(conn, agent) {
            return false;
        }
        if self.selected.is_empty() {
            return true;
        }
        let Ok(secrets) = crate::core_ontology::property_configuration::secret_property_iris(conn)
        else {
            return false;
        };
        let terms = derive_query_terms(text);
        self.selected.iter().all(|fact| {
            let Some(current) = checked_entity(conn, &fact.iri, fact.score, &terms, &secrets)
            else {
                return false;
            };
            current.type_iri == fact.type_iri
                && current.label == fact.label
                && current.type_label == fact.type_label
                && fact.property_hits.len() <= 1
                && fact.property_hits.iter().all(|h| {
                    if secrets.contains(&h.prop_iri) {
                        return false;
                    }
                    if fact.score == 10.0 && h.value.ends_with(" (foundation:ThisUser)") {
                        return super::resolve_possessive_entities(text, conn).iter().any(
                            |(id, _, label, p)| {
                                id == &fact.iri && label == &h.prop_label && p == &h.prop_iri
                            },
                        ) && crate::owl::get_literal_property(
                            conn,
                            "foundation:ThisUser",
                            "rdfs:label",
                        )
                        .ok()
                        .is_some_and(|label| {
                            format!(
                                "{} (foundation:ThisUser)",
                                label.as_deref().unwrap_or("foundation:ThisUser")
                            ) == h.value
                        });
                    }
                    current.property_hits.iter().any(|v| {
                        v.prop_iri == h.prop_iri
                            && v.prop_label == h.prop_label
                            && v.value == h.value
                    })
                })
        })
    }
}
enum Read {
    Cached(Snapshot),
    Search(Candidates),
    Unavailable,
}
fn lookup(conn: &Connection, msg: &str, text: &str, key: &str, agent: &str) -> Read {
    if !permitted(conn, agent) || message_text(conn, msg).as_deref() != Some(text) {
        return Read::Unavailable;
    }
    if let Some(s) = crate::owl::get_literal_property(conn, msg, "foundation:subconsciousContext")
        .ok()
        .flatten()
        .and_then(|raw| Snapshot::decode(&raw, key))
        .filter(|s| s.valid(conn, text, key, agent))
    {
        return Read::Cached(s);
    }
    if !crate::search::is_initialized() {
        return Read::Unavailable;
    }
    match recall_candidates(text, Some(msg), conn) {
        Some(items) if crate::search::is_initialized() => Read::Search(Candidates::new(text, items)),
        _ => Read::Unavailable,
    }
}
fn store(conn: &mut Connection, msg: &str, snapshot: &Snapshot) -> Result<(), String> {
    store_raw(conn, msg, snapshot.encode()?)
}
fn store_raw(conn: &mut Connection, msg: &str, value: String) -> Result<(), String> {
    Individual::new(msg)
        .replace_property_literals(
            conn,
            "foundation:subconsciousContext",
            vec![Object::Literal {
                value,
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            "chat",
        )
        .map_err(|e| e.to_string())
}

pub(super) fn admit(request: &mut GenerateRequest, selected: &[Entity], limit: usize) -> bool {
    let Some(context) = format_context(selected) else {
        return false;
    };
    if !request.messages.iter().any(objective_context::is_request) {
        return false;
    }
    let extra = crate::commands::chat_storage::tokenize_text(&context);
    if !(1..=512).contains(&extra) {
        return false;
    }
    // Project only after the mandatory turn and history have been prepared.
    // A memory can be omitted, never evict a tool pair or user request for it.
    let Some(at) = request
        .messages
        .iter()
        .rposition(objective_context::is_request)
    else {
        return false;
    };
    let previous = request.messages[at].content.clone();
    inject_subconscious_context(&mut request.messages, &context);
    let reserved = request.max_tokens.unwrap_or(0) as usize;
    if objective_context::estimate(request).saturating_add(reserved) > limit {
        request.messages[at].content = previous;
        return false;
    }
    true
}

// One instance per run of the shared send/retry/recovery loop. Never attach
// the snapshot to a different message (including a late task receipt).
#[derive(Default)]
pub(in crate::commands::chat) struct TurnMemory {
    done: bool,
    snapshot: Option<(String, Snapshot)>,
}
impl TurnMemory {
    pub(in crate::commands::chat) async fn apply(
        &mut self,
        app: Option<Feedback<'_>>,
        db: &DbExecutor,
        conversation: &str,
        agent: &AgentConfig,
        msg: &str,
        text: &str,
        scoped: bool,
        direct: bool,
        request: &mut GenerateRequest,
    ) {
        if self.done && self.snapshot.is_none() {
            return;
        }
        let start = std::time::Instant::now();
        let key = binding(
            msg,
            text,
            &agent.agent_iri,
            &agent.model_identifier,
            &agent.base_url,
        );
        if !should_retrieve(text, scoped, direct)
            || !agent.tool_scope.chat_allows("search")
            || !agent.tool_scope.chat_allows("describe_individual")
        {
            if !self.done {
                self.done = true;
                without_facts(app, db, conversation, msg, text, key, NoFacts::Skipped).await;
            }
            return;
        }
        let q = text.to_owned();
        let actor = agent.agent_iri.clone();
        let id = msg.to_owned();
        if let Some((ref original, ref snapshot)) = self.snapshot {
            if original != msg {
                return;
            }
            let saved = snapshot.clone();
            if db
                .read(move |conn| Ok(saved.valid(conn, &q, &key, &actor)))
                .await
                .unwrap_or(false)
            {
                admit(request, &snapshot.selected, agent.max_tokens);
            }
            return;
        }
        self.done = true;
        signal(app, conversation, msg, "looking");
        let fingerprint = key.clone();
        let read = db
            .read(move |conn| Ok(lookup(conn, &id, &q, &fingerprint, &actor)))
            .await;
        let (snapshot, cached) = match read {
            Ok(Read::Cached(s)) => (s, true),
            Ok(Read::Search(set)) => {
                let (selected, route) =
                    match Policy::for_agent(agent).and_then(|p| p.provider(agent, &set)) {
                        Some(provider) => set.filter(text, &provider).await,
                        None => (set.deterministic(), "deterministic"),
                    };
                (
                    Snapshot {
                        binding: key.clone(),
                        selected,
                        route: route.to_owned(),
                    },
                    false,
                )
            }
            _ => {
                without_facts(app, db, conversation, msg, text, key, NoFacts::Failed).await;
                return;
            }
        };
        let at = request
            .messages
            .iter()
            .rposition(objective_context::is_request);
        let before = at.map(|i| (i, request.messages[i].content.clone()));
        let included = admit(request, &snapshot.selected, agent.max_tokens);
        if !included && !snapshot.selected.is_empty() {
            // Headroom can change on retry. Never display an unadmitted reference.
            without_facts(app, db, conversation, msg, text, key, NoFacts::Failed).await;
            crate::commands::log_backend("debug", "[associative] no headroom");
            return;
        }
        if !cached {
            let id = msg.to_owned();
            let q = text.to_owned();
            let actor = agent.agent_iri.clone();
            let saved = snapshot.clone();
            if db
                .write(move |conn| {
                    if message_text(conn, &id).as_deref() != Some(q.as_str())
                        || !saved.valid(conn, &q, &saved.binding, &actor)
                    {
                        return Err("Selection invalidated".into());
                    }
                    store(conn, &id, &saved)?;
                    Ok(String::new())
                })
                .await
                .is_err()
            {
                if let Some((i, content)) = before {
                    request.messages[i].content = content;
                }
                signal(app, conversation, msg, "failed");
                crate::commands::log_backend(
                    "warn",
                    "[associative] selection invalidated or storage unavailable",
                );
                return;
            }
            notify(app, conversation, msg);
        }
        signal(
            app,
            conversation,
            msg,
            if included { "found" } else { "empty" },
        );
        crate::commands::log_backend(
            "debug",
            &format!(
                "[associative] cache={} route={} selected={} elapsed_ms={}",
                cached,
                snapshot.route,
                snapshot.selected.len(),
                start.elapsed().as_millis()
            ),
        );
        if included {
            self.snapshot = Some((msg.to_owned(), snapshot));
        }
    }
}

#[cfg(test)]
pub(in crate::commands::chat) fn test_cached_recovery(
    conn: &mut Connection,
    msg: &str,
    source: &str,
) {
    super::fixtures::schema(conn);
    let q = message_text(conn, msg).unwrap();
    let key = binding(msg, &q, "test:agent", "test:model", "test:endpoint");
    let entity = super::enrich(conn, source, 1., &derive_query_terms(&q)).unwrap();
    let cached = Snapshot {
        binding: key.clone(),
        selected: vec![entity],
        route: "fixture".into(),
    };
    store(conn, msg, &cached).unwrap();
    super::MEMORY_SEARCHES.with(|c| c.set(0));
    let Read::Cached(reused) = lookup(conn, msg, &q, &key, "test:agent") else {
        panic!("expected persisted selection")
    };
    assert!(format_context(&reused.selected)
        .unwrap()
        .contains("Projeto Continue QA731"));
    assert_eq!(super::MEMORY_SEARCHES.with(|c| c.get()), 0);
    assert!(!reused.valid(conn, &q, "different", "test:agent"));
    let set = |db: &mut Connection, iri: &str, property: &str, value: &str| {
        Individual::new(iri)
            .replace_property_literals(
                db,
                property,
                vec![Object::Literal {
                    value: value.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "test",
            )
            .unwrap();
    };
    set(conn, source, "rdfs:label", "Edited");
    assert!(!reused.valid(conn, &q, &key, "test:agent"));
    set(conn, source, "rdfs:label", "Projeto Continue QA731");
    assert!(reused.valid(conn, &q, &key, "test:agent"));
    crate::owl::assert_raw_triples_with_tx(
        conn,
        &[crate::owl::Triple::new(
            "test:agent",
            "foundation:restrictTools",
            Object::Boolean(true),
        )],
        "test",
    )
    .unwrap();
    assert!(!reused.valid(conn, &q, &key, "test:agent"));
}

// @ac foundation:AcceptanceCriterion_1798557125943
#[cfg(test)]
mod state_tests {
    use super::*;
    #[test]
    fn unavailable_is_not_an_empty_hit_and_skipped_is_never_replayed() {
        for state in [NoFacts::Skipped, NoFacts::Failed, NoFacts::Empty] {
            let v = serde_json::to_string(&WithoutFacts {
                binding: "A".into(),
                state,
            })
            .unwrap();
            let (label, facts) = presentation(Some(&v));
            assert_eq!(label, Some(state.status()));
            assert!(facts.is_empty());
            assert!(Snapshot::decode(&v, "B").is_none());
            assert_eq!(Snapshot::decode(&v, "A").is_some(), state == NoFacts::Empty);
        }
        assert!(Snapshot::decode("[]", "other").is_none());
        assert!(presentation(None).0.is_none());
    }
}
