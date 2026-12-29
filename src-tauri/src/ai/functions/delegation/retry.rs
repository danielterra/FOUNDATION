// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798557666776
// @ac foundation:AcceptanceCriterion_1798557666789
//! Serialized by the same writer as the atomic task + origin transaction.
use super::*;
use serde::Serialize;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Attempt {
    // Only hashes, never tool text. None means closed or outcome uncertain.
    correction: Option<Correction>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Correction {
    request: String,
    fixed: Vec<(String, String)>,
    reason_missing: bool,
    require_objective: bool,
}

fn digest(value: &Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

impl Correction {
    fn permits(&self, input: &Value, reason: bool) -> bool {
        reason
            && (self.reason_missing || self.request != digest(input))
            && (!self.require_objective
                || input["objective_iri"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty()))
            && self
                .fixed
                .iter()
                .all(|(name, hash)| digest(&input[name.as_str()]) == *hash)
    }
}

fn annotate(mut response: ToolResult, correct: bool) -> ToolResult {
    let info = response.result.get_or_insert_with(|| json!({}));
    info["recovery"] = json!(if correct { "correct_once" } else { "stop" });
    response
}

// Only local argument checks can issue a permit. Never parse a server error
// string to decide whether a tool effect is safe to repeat.
fn preflight(
    conn: &Connection,
    sender: &str,
    input: &Value,
    reason: bool,
) -> Option<(ToolResult, Option<Correction>)> {
    let text = |name: &str| {
        input[name]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let invalid_target = !input["objective_iri"].is_null()
        && !text("objective_iri")
            .is_some_and(|iri| is_instance_of(conn, iri, "foundation:Objective"));
    if let Some(agent) = text("agent_iri") {
        if let Err(err) = resolve_specialist(conn, agent, sender) {
            return Some((failure(err), None));
        }
    }
    let err = if !reason {
        "Missing required 'reason' field for delegation.".into()
    } else if let Err(e) = serde_json::from_value::<Delegation>(input.clone()) {
        format!("Invalid delegation arguments: {e}")
    } else if text("agent_iri").is_none()
        || text("instruction").is_none()
        || text("expected_result").is_none()
    {
        "Delegation requires an agent, an instruction and an expected result.".into()
    } else if invalid_target {
        "The requested Objective is unavailable or has the wrong type.".into()
    } else {
        return None;
    };
    let fixed: Vec<_> = [
        "agent_iri",
        "instruction",
        "expected_result",
        "objective_iri",
    ]
    .into_iter()
    .filter(|k| text(k).is_some() && !(*k == "objective_iri" && invalid_target))
    .map(|k| (k.to_owned(), digest(&input[k])))
    .collect();
    let specific = fixed
        .iter()
        .any(|(k, _)| k == "instruction" || k == "expected_result");
    Some((
        failure(err),
        specific.then(|| Correction {
            request: digest(input),
            fixed,
            reason_missing: !reason,
            require_objective: invalid_target,
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch(
    conn: &mut Connection,
    conversation: &str,
    assistant: &str,
    user: &str,
    input: &Value,
    single: bool,
    reason: bool,
    app: Option<&tauri::AppHandle>,
) -> ToolResult {
    let mut run = || -> Result<ToolResult, String> {
        let link =
            |id: &str, prop: &str| get_iri_property(conn, id, prop).map_err(|e| e.to_string());
        for message in [assistant, user] {
            if link(message, "foundation:partOfConversation")?.as_deref() != Some(conversation) {
                return Err("Delegation message does not belong to the conversation.".into());
            }
        }
        let sender =
            link(conversation, "foundation:handledBy")?.ok_or("Conversation has no agent.")?;
        if !crate::ai::tool_scope::load_scope(conn, &sender)?.chat_allows("delegate_task") {
            return Err("Delegation is unavailable in this scope.".into());
        }
        let origin = focus::DelegationOrigin::load(conn, user)?;
        let key = digest(&json!([conversation, origin]));
        let mut state = focus::load(conn, conversation)?;
        let previous = state.dispatch_attempts.get(&key).cloned();
        if previous.is_none() && !single {
            if !reason {
                return Err("Missing required 'reason' field.".into());
            }
            return Ok(create(conn, conversation, assistant, user, input, app));
        }
        // Resolve any lost receipt by the existing atomic request ledger. A
        // changed payload must never create a second task on this recovery path.
        if state.delegation_origins.values().any(|o| o == &origin) {
            if !reason {
                return Err("Missing required 'reason' field.".into());
            }
            return Ok(transact(
                conn,
                conversation,
                assistant,
                user,
                input,
                app,
                true,
            ));
        }
        let check = preflight(conn, &sender, input, reason);
        let permit = previous.is_none() && check.as_ref().is_some_and(|(_, c)| c.is_some());
        let allowed = match previous {
            None => true,
            Some(Attempt {
                correction: Some(c),
            }) => single && c.permits(input, reason),
            Some(_) => false,
        };
        // Reserve before any effect. A crash between reservation and commit
        // deliberately leaves an uncertain (closed) attempt, never a free retry.
        let next = Attempt {
            correction: if permit {
                check.as_ref().and_then(|(_, c)| c.clone())
            } else {
                None
            },
        };
        if state.dispatch_attempts.get(&key) != Some(&next) {
            state.dispatch_attempts.insert(key, next);
            focus::save(conn, conversation, &state)?;
        }
        if !allowed {
            return Err("Cannot safely repeat this dispatch: unchanged, unrelated, uncertain or correction already used.".into());
        }
        if let Some((result, _)) = check {
            return Ok(annotate(result, permit));
        }
        let result = create(conn, conversation, assistant, user, input, app);
        Ok(if result.success {
            result
        } else {
            annotate(result, false)
        })
    };
    run().unwrap_or_else(|e| annotate(failure(e), false))
}

#[cfg(test)]
mod tests {
    use super::*;
    const C: &str = "test:conversation";
    fn request() -> Value {
        json!({"agent_iri":"test:widget-designer","instruction":"Review the layout","expected_result":"Validated layout","objective_iri":"test:objective"})
    }
    fn send(c: &mut Connection, v: &Value) -> ToolResult {
        dispatch(c, C, "test:assistant", "test:user", v, true, true, None)
    }
    fn state(c: &Connection) -> focus::FocusState {
        focus::load(c, C).unwrap()
    }
    #[test]
    fn one_verified_correction_and_lost_receipt() {
        let mut c = fixture();
        let mut bad = request();
        bad["objective_iri"] = json!("test:missing");
        let fail = send(&mut c, &bad);
        assert!(!fail.success && fail.error.unwrap().contains("wrong type"));
        assert_eq!(fail.result.unwrap()["recovery"], "correct_once");
        assert!(state(&c).task_origins.is_empty());
        let corrected = send(&mut c, &request());
        assert!(corrected.success, "{:?}", corrected.error);
        let id = corrected.result.unwrap()["results"][0]["iri"].clone();
        let restored = send(&mut c, &request()).result.unwrap();
        assert_eq!(restored["results"][0]["iri"], id);
        assert_eq!(restored["results"][0]["reused"], true);
        bad = request();
        bad["instruction"] = json!("Try essentially the same again");
        assert!(!send(&mut c, &bad).success);
        let saved = state(&c);
        assert_eq!(saved.delegation_requests.len(), 1);
        assert_eq!(saved.task_origins.len(), 1);
        assert_eq!(saved.delegation_origins.len(), 1);
        assert!(saved
            .dispatch_attempts
            .values()
            .all(|a| a.correction.is_none()));
    }
    #[test]
    fn unchanged_mixed_or_rephrased_never_reset_budget() {
        for variant in 0..4 {
            let mut c = fixture();
            let mut bad = request();
            bad["objective_iri"] = json!("test:missing");
            assert!(!send(&mut c, &bad).success);
            let mut next = bad.clone();
            match variant {
                1 => next["instruction"] = json!("Same task, different wording"),
                2 => next = request(),
                3 => next["objective_iri"] = json!("test:bad_again"),
                _ => {}
            }
            let second = dispatch(
                &mut c,
                C,
                "test:assistant",
                "test:user",
                &next,
                variant != 2,
                true,
                None,
            );
            assert!(!second.success);
            assert_eq!(second.result.unwrap()["recovery"], "stop");
            if variant == 3 {
                assert!(second.error.unwrap().contains("wrong type"));
            }
            let snapshot = serde_json::to_string(&state(&c)).unwrap();
            let reopened = serde_json::from_str(&snapshot).unwrap();
            focus::save(&mut c, C, &reopened).unwrap();
            assert!(!send(&mut c, &request()).success);
            assert!(state(&c).delegation_origins.is_empty());
        }
    }
    #[test]
    fn schema_or_reason_can_be_fixed_once() {
        for reason in [true, false] {
            let mut c = fixture();
            let mut v = request();
            if reason {
                v.as_object_mut().unwrap().remove("expected_result");
            }
            let bad = dispatch(
                &mut c,
                C,
                "test:assistant",
                "test:user",
                &v,
                true,
                reason,
                None,
            );
            assert_eq!(bad.result.unwrap()["recovery"], "correct_once");
            let ok = send(&mut c, &request());
            assert!(ok.success, "{:?}", ok.error);
        }
    }
    #[test]
    fn unresolved_agent_ambiguity_and_uncertainty_are_closed() {
        for step in 0..3 {
            let mut c = fixture();
            let mut v = request();
            if step == 0 {
                v["agent_iri"] = json!("test:nova");
            }
            if step == 1 {
                let mut s = state(&c);
                s.links.clear();
                s.objectives.clear();
                focus::save(&mut c, C, &s).unwrap();
                v["objective_iri"] = Value::Null;
            }
            if step == 2 {
                let mut s = state(&c);
                let origin = focus::DelegationOrigin::load(&c, "test:user").unwrap();
                s.dispatch_attempts
                    .insert(digest(&json!([C, origin])), Attempt { correction: None });
                focus::save(&mut c, C, &s).unwrap();
            }
            let err = send(&mut c, &v);
            assert!(!err.success);
            let info = err.result.unwrap();
            assert_eq!(info["recovery"], "stop");
            if step == 1 {
                assert_eq!(info["code"], "objective_required");
            }
            assert!(!send(&mut c, &request()).success);
            assert!(state(&c).delegation_requests.is_empty());
        }
    }
}
