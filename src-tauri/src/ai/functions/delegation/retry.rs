// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798557666776
// @ac foundation:AcceptanceCriterion_1798557666789
//! Serialized by the same writer as the atomic task + origin transaction.
use super::*;
use serde::Serialize;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Attempt {
    // Keep the existing, single automatic correction independent of a click.
    correction: Option<Correction>,
    #[serde(default)]
    outcome: Outcome,
    #[serde(default)]
    generation: Option<String>,
    #[serde(default)]
    work: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    used_clicks: std::collections::BTreeSet<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Outcome {
    #[default]
    Unknown, // legacy reservation, no evidence of what happened
    Reserved,
    RejectedBeforeWrite,
    RolledBack,
    Committed {
        task: String,
    },
}

fn origin_key(conversation: &str, origin: &focus::DelegationOrigin) -> String {
    digest(&json!([conversation, origin]))
}

// Never deserialized from a model or client. Only the explicit chat retry
// command captures this capability, after resolving the actual human turn.
#[derive(Clone)]
pub(crate) struct ManualGrant {
    key: String,
    generation: String,
    click: String,
}

impl Attempt {
    fn safe_to_repeat(&self) -> bool {
        matches!(
            self.outcome,
            Outcome::RolledBack | Outcome::RejectedBeforeWrite
        ) && self.work.is_some()
            && self.generation.is_some()
    }
}

pub(crate) fn manual_grant(
    conn: &Connection,
    conversation: &str,
    user: &str,
    click: &str,
) -> Result<Option<ManualGrant>, String> {
    let origin = focus::DelegationOrigin::load(conn, user)?;
    if origin.content_blocks.is_empty() || click.trim().is_empty() {
        return Ok(None);
    }
    let key = origin_key(conversation, &origin);
    let state = focus::load(conn, conversation)?;
    let Some(prior) = state.dispatch_attempts.get(&key) else {
        return Ok(None);
    };
    let click = digest(&json!([key, click]));
    if !prior.safe_to_repeat() || prior.used_clicks.contains(&click) {
        return Ok(None);
    }
    Ok(prior.generation.clone().map(|generation| ManualGrant {
        key,
        generation,
        click,
    }))
}

pub(super) fn record_commit(
    state: &mut focus::FocusState,
    conversation: &str,
    origin: &focus::DelegationOrigin,
    task: &str,
) {
    if let Some(attempt) = state
        .dispatch_attempts
        .get_mut(&origin_key(conversation, origin))
    {
        attempt.outcome = Outcome::Committed {
            task: task.to_owned(),
        };
        attempt.correction = None;
    }
}

// Resolve the same active agent as the transaction, even when a label is used.
// Missing or ambiguous work never gets manual authority. No raw tool text is stored.
fn work_key(conn: &Connection, sender: &str, input: &Value) -> Option<String> {
    let args: Delegation = serde_json::from_value(input.clone()).ok()?;
    let specialist = resolve_specialist(conn, args.agent_iri.trim(), sender).ok()?;
    let instruction = args.instruction.trim();
    let expected = args.expected_result.trim();
    if instruction.is_empty() || expected.is_empty() {
        return None;
    }
    Some(digest(&json!([
        specialist,
        instruction,
        expected,
        args.objective_iri
    ])))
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

#[cfg(test)]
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
    dispatch_with_manual(
        conn,
        conversation,
        assistant,
        user,
        input,
        single,
        reason,
        app,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_with_manual(
    conn: &mut Connection,
    conversation: &str,
    assistant: &str,
    user: &str,
    input: &Value,
    single: bool,
    reason: bool,
    app: Option<&tauri::AppHandle>,
    manual: Option<&ManualGrant>,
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
        let key = origin_key(conversation, &origin);
        if manual.is_some_and(|grant| grant.key != key) {
            return Err("This retry belongs to a different message revision.".into());
        }
        let mut state = focus::load(conn, conversation)?;
        let previous = state.dispatch_attempts.get(&key).cloned();
        if manual.is_none() && previous.is_none() && !single {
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
                &mut false,
            ));
        }
        let work = work_key(conn, &sender, input);
        let mut used_clicks = Default::default();
        if let Some(mut prior) = previous {
            let allowed = if let Some(grant) = manual {
                // The serialized writer rechecks the durable reservation. Reusing
                // the very same click after another rollback cannot renew it.
                let current = prior.safe_to_repeat()
                    && prior.generation.as_ref() == Some(&grant.generation)
                    && prior.used_clicks.insert(grant.click.clone());
                current && single && reason && work == prior.work
            } else {
                single
                    && prior
                        .correction
                        .as_ref()
                        .is_some_and(|c| c.permits(input, reason))
            };
            if !allowed {
                // Keep the evidence when denying automatic recovery. Preserve the
                // original one-correction bound, including for a changed payload.
                prior.correction = None;
                if state.dispatch_attempts.get(&key) != Some(&prior) {
                    state.dispatch_attempts.insert(key, prior);
                    focus::save(conn, conversation, &state)?;
                }
                return Err("Cannot safely repeat this dispatch: unchanged, unrelated, uncertain or correction already used.".into());
            }
            used_clicks = prior.used_clicks;
        } else if manual.is_some() {
            return Err("The previous dispatch cannot be verified.".into());
        }
        let check = preflight(conn, &sender, input, reason);
        let permit = !state.dispatch_attempts.contains_key(&key)
            && check.as_ref().is_some_and(|(_, c)| c.is_some());
        let generation = uuid::Uuid::new_v4().to_string();
        let next = Attempt {
            correction: if permit {
                check.as_ref().and_then(|(_, c)| c.clone())
            } else {
                None
            },
            outcome: if check.is_some() {
                Outcome::RejectedBeforeWrite
            } else {
                Outcome::Reserved
            },
            generation: Some(generation.clone()),
            work,
            used_clicks,
        };
        // Persist consumption and reservation together, before any side effect.
        state.dispatch_attempts.insert(key.clone(), next);
        focus::save(conn, conversation, &state)?;
        if let Some((result, _)) = check {
            return Ok(annotate(result, permit));
        }
        let mut rolled_back = false;
        let result = transact(
            conn,
            conversation,
            assistant,
            user,
            input,
            app,
            false,
            &mut rolled_back,
        );
        if rolled_back {
            let mut restored = focus::load(conn, conversation)?;
            if let Some(prior) = restored.dispatch_attempts.get_mut(&key) {
                if prior.generation.as_ref() == Some(&generation)
                    && prior.outcome == Outcome::Reserved
                {
                    prior.outcome = Outcome::RolledBack;
                    focus::save(conn, conversation, &restored)?;
                }
            }
        }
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
                v["agent_iri"] = json!("test:unavailable");
            }
            if step == 2 {
                let mut s = state(&c);
                let origin = focus::DelegationOrigin::load(&c, "test:user").unwrap();
                s.dispatch_attempts.insert(
                    digest(&json!([C, origin])),
                    serde_json::from_value(json!({"correction":null})).unwrap(),
                );
                focus::save(&mut c, C, &s).unwrap();
            }
            let err = send(&mut c, &v);
            assert!(!err.success);
            let info = err.result.unwrap();
            assert_eq!(info["recovery"], "stop");
            assert_ne!(info["code"], "objective_required");
            assert!(!send(&mut c, &request()).success);
            assert!(state(&c).delegation_requests.is_empty());
        }
    }

    fn versioned() -> Connection {
        let mut c = fixture();
        use crate::eavto::{Object, Triple};
        let rows = [
            ("test:user", "foundation:hasContentBlock", "test:version"),
            ("test:second", "rdf:type", "foundation:SoftwareAgent"),
            ("test:second", "foundation:hasStatus", ACTIVE_AGENT),
        ]
        .map(|(s, p, o)| Triple::new(s, p, Object::Iri(o.into())));
        crate::owl::assert_raw_triples_with_tx(&mut c, &rows, "test").unwrap();
        c
    }

    fn explicit(c: &mut Connection, grant: &ManualGrant, args: &Value) -> ToolResult {
        dispatch_with_manual(
            c,
            C,
            "test:assistant",
            "test:user",
            args,
            true,
            true,
            None,
            Some(grant),
        )
    }

    fn rejected_before_write(c: &mut Connection) -> ManualGrant {
        let reject = dispatch(
            c,
            C,
            "test:assistant",
            "test:user",
            &request(),
            true,
            false,
            None,
        );
        assert_eq!(reject.result.unwrap()["recovery"], "correct_once");
        let attempt = state(c).dispatch_attempts.into_values().next().unwrap();
        assert_eq!(attempt.outcome, Outcome::RejectedBeforeWrite);
        assert!(state(c).delegation_requests.is_empty());
        manual_grant(c, C, "test:user", "one").unwrap().unwrap()
    }

    #[test]
    fn manual_dispatch_is_scoped_to_revision_specialist_and_exact_work() {
        use crate::eavto::{Object, Triple};
        for field in [
            "instruction",
            "expected_result",
            "agent_iri",
            "objective_iri",
            "revision",
        ] {
            let mut c = versioned();
            let permit = rejected_before_write(&mut c);
            let mut next = request();
            if field == "revision" {
                let edited = Triple::new(
                    "test:user",
                    "foundation:hasContentBlock",
                    Object::Iri("test:edit".into()),
                );
                crate::owl::assert_raw_triples_with_tx(&mut c, &[edited], "test").unwrap();
                assert!(manual_grant(&c, C, "test:user", "two").unwrap().is_none());
            } else {
                next[field] = if field == "objective_iri" {
                    Value::Null
                } else {
                    json!("test:second")
                };
            }
            assert!(!explicit(&mut c, &permit, &next).success, "{field}");
            assert!(!explicit(&mut c, &permit, &request()).success);
            assert!(state(&c).delegation_requests.is_empty());
        }
    }

    #[test]
    fn reservation_or_legacy_without_proof_cannot_be_reauthorized_by_click() {
        for legacy in [true, false] {
            let mut c = versioned();
            let permit = rejected_before_write(&mut c);
            let mut interrupted = state(&c);
            let attempt = interrupted.dispatch_attempts.values_mut().next().unwrap();
            if legacy {
                *attempt = serde_json::from_value(json!({"correction": null})).unwrap();
            } else {
                attempt.correction = None;
                attempt.outcome = Outcome::Reserved;
            }
            focus::save(&mut c, C, &interrupted).unwrap();
            assert!(manual_grant(&c, C, "test:user", "another")
                .unwrap()
                .is_none());
            assert!(!explicit(&mut c, &permit, &request()).success);
            assert!(!send(&mut c, &request()).success);
            assert!(state(&c).delegation_requests.is_empty());
        }
    }

    #[test]
    fn verified_legacy_origin_reconciles_even_after_the_task_fails() {
        let mut c = versioned();
        let result = send(&mut c, &request());
        assert!(result.success, "{result:?}");
        let task = result.result.unwrap()["results"][0]["iri"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut legacy = state(&c);
        *legacy.dispatch_attempts.values_mut().next().unwrap() =
            serde_json::from_value(json!({"correction":null})).unwrap();
        focus::save(&mut c, C, &legacy).unwrap();
        crate::owl::replace_all_property_iris(
            &mut c,
            &task,
            "foundation:hasStatus",
            &["foundation:Rejected"],
            "test",
        )
        .unwrap();
        assert_eq!(
            get_iri_property(&c, &task, "foundation:hasStatus")
                .unwrap()
                .unwrap(),
            "foundation:Rejected"
        );
        assert!(manual_grant(&c, C, "test:user", "retry").unwrap().is_none());
        let old = send(&mut c, &request()).result.unwrap();
        assert_eq!(old["results"][0]["iri"], task);
        assert_eq!(old["results"][0]["reused"], true);
        assert_eq!(state(&c).delegation_requests.len(), 1);
    }

    #[test]
    fn only_a_confirmed_operation_rollback_is_recoverable() {
        let mut c = versioned();
        let mut proof = true;
        // A conflicting transaction and a failed rollback must not prove safety.
        c.execute_batch("BEGIN IMMEDIATE").unwrap();
        let r = batch::run_atomic_observed(
            &mut c,
            &json!([null]),
            None,
            &mut proof,
            |_, _| unreachable!(),
        );
        assert!(!r.success && !proof);
        c.execute_batch("ROLLBACK").unwrap();
        let r = batch::run_atomic_observed(&mut c, &json!([null]), None, &mut proof, |conn, _| {
            conn.execute_batch("ROLLBACK").unwrap();
            failure("Operation failed")
        });
        assert!(!r.success && !proof);
        // Fail the commit itself, even though the callback succeeded.
        c.execute_batch("PRAGMA foreign_keys=ON;
           CREATE TEMP TABLE retry_parent (id INTEGER PRIMARY KEY);
           CREATE TEMP TABLE retry_child (id INTEGER REFERENCES retry_parent(id) DEFERRABLE INITIALLY DEFERRED);").unwrap();
        let r = batch::run_atomic_observed(&mut c, &json!([null]), None, &mut proof, |conn, _| {
            conn.execute_batch("INSERT INTO retry_child(id) VALUES(9)")
                .unwrap();
            ToolResult {
                success: true,
                result: Some(json!({})),
                error: None,
                concept: None,
            }
        });
        assert!(!r.success && !proof && c.is_autocommit(), "{r:?}");
        assert!(r.error.unwrap().contains("commit transaction"));
    }

    #[tokio::test]
    async fn two_retry_clicks_and_recovery_share_one_writer_and_one_task() {
        let mut conn = versioned();
        let first = rejected_before_write(&mut conn);
        // Exhaust the ordinary argument correction. Only a click can try now.
        let failed = dispatch(
            &mut conn,
            C,
            "test:assistant",
            "test:user",
            &request(),
            true,
            false,
            None,
        );
        assert!(!failed.success);
        let second = manual_grant(&conn, C, "test:user", "two").unwrap().unwrap();
        let writer = crate::owl::DbExecutor::new_in_memory(conn);
        let submit = |grant: Option<ManualGrant>| {
            writer.write_with_priority(crate::write_priority::USER_ACTION, move |c| {
                let result = dispatch_with_manual(
                    c,
                    C,
                    "test:assistant",
                    "test:user",
                    &request(),
                    true,
                    true,
                    None,
                    grant.as_ref(),
                );
                serde_json::to_string(&result).map_err(|e| e.to_string())
            })
        };
        let (a, b, recovery) =
            tokio::join!(submit(Some(first)), submit(Some(second)), submit(None));
        let mut created = 0;
        let mut tasks = std::collections::BTreeSet::new();
        for (i, response) in [a, b, recovery].into_iter().enumerate() {
            let result: Value = serde_json::from_str(&response.unwrap()).unwrap();
            if i == 2 && result["success"] == false {
                assert_eq!(result["result"]["recovery"], "stop");
                continue;
            }
            assert_eq!(result["success"], true, "{result}");
            let row = &result["result"]["results"][0];
            created += usize::from(row["reused"] == false);
            tasks.insert(row["iri"].as_str().unwrap().to_owned());
        }
        assert_eq!((created, tasks.len()), (1, 1));
        writer
            .write(|conn| {
                let saved = state(conn);
                assert_eq!(saved.delegation_origins.len(), 1);
                assert_eq!(saved.delegation_requests.len(), 1);
                Ok("verified".to_string())
            })
            .await
            .unwrap();
    }
}
