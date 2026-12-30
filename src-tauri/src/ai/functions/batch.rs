use super::ToolResult;
use crate::eavto::enter_batch_transaction;
use crate::owl::{Individual, Object};
use rusqlite::Connection;
use serde_json::Value;
use std::cell::RefCell;

#[derive(Clone)]
pub(crate) struct IngestionIdempotencyContext {
    pub action_iri: String,
    pub batch_iri: String,
    pub tool_name: String,
    pub input_hash: String,
}

thread_local! {
    static PENDING_EVENTS: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
    static PENDING_PROPERTY_RECALC: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static PENDING_INSTANCE_RECALC: RefCell<Vec<(String, String)>> =
        const { RefCell::new(Vec::new()) };
    static INGESTION_IDEMPOTENCY: RefCell<Option<IngestionIdempotencyContext>> = const { RefCell::new(None) };
}

struct IdempotencyContextGuard(Option<IngestionIdempotencyContext>);

impl Drop for IdempotencyContextGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        INGESTION_IDEMPOTENCY.with(|context| *context.borrow_mut() = previous);
    }
}

pub(crate) fn with_ingestion_idempotency<R>(
    context: IngestionIdempotencyContext,
    run: impl FnOnce() -> R,
) -> R {
    let previous = INGESTION_IDEMPOTENCY.with(|slot| slot.replace(Some(context)));
    let _guard = IdempotencyContextGuard(previous);
    run()
}

pub(crate) fn ingestion_action_context(
    idempotency_scope: &str,
    tool_name: &str,
    arguments: &Value,
) -> IngestionIdempotencyContext {
    use sha2::{Digest, Sha256};

    let (batch_iri, action_scope) = idempotency_scope
        .split_once("|source-items=")
        .map(|(batch_iri, source_items)| (batch_iri, source_items))
        .unwrap_or((idempotency_scope, idempotency_scope));
    let canonical_arguments = canonical_json(arguments);
    let input_hash = format!(
        "sha256:{}",
        hex::encode(Sha256::digest(canonical_arguments.as_bytes()))
    );
    let identity = format!("{action_scope}\0{tool_name}\0{input_hash}");
    let action_hash = Sha256::digest(identity.as_bytes());
    let action_iri = format!(
        "foundation:IngestionAction_{}",
        action_hash
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    IngestionIdempotencyContext {
        action_iri,
        batch_iri: batch_iri.to_string(),
        tool_name: tool_name.to_string(),
        input_hash,
    }
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort();
            let members = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).expect("JSON object keys serialize"),
                        canonical_json(&object[key])
                    )
                })
                .collect::<Vec<_>>();
            format!("{{{}}}", members.join(","))
        }
        Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => serde_json::to_string(value).expect("JSON values serialize"),
    }
}

pub(crate) fn active_ingestion_idempotency() -> Option<IngestionIdempotencyContext> {
    INGESTION_IDEMPOTENCY.with(|slot| slot.borrow().clone())
}

pub(super) fn queue_event(name: &str, payload: Value) {
    PENDING_EVENTS.with(|e| e.borrow_mut().push((name.to_string(), payload)));
}

pub(super) fn queue_formula_recalc(property_iri: String) {
    PENDING_PROPERTY_RECALC.with(|q| q.borrow_mut().push(property_iri));
}

pub(super) fn queue_instance_recalc(instance_iri: String, changed_property_iri: String) {
    PENDING_INSTANCE_RECALC.with(|q| q.borrow_mut().push((instance_iri, changed_property_iri)));
}

fn take_events() -> Vec<(String, Value)> {
    PENDING_EVENTS.with(|e| e.borrow_mut().drain(..).collect())
}

fn take_property_recalcs() -> Vec<String> {
    PENDING_PROPERTY_RECALC.with(|q| q.borrow_mut().drain(..).collect())
}

fn take_instance_recalcs() -> Vec<(String, String)> {
    PENDING_INSTANCE_RECALC.with(|q| q.borrow_mut().drain(..).collect())
}

#[cfg(test)]
pub(super) fn take_instance_recalcs_for_test() -> Vec<(String, String)> {
    take_instance_recalcs()
}

pub(super) fn run_multi_read(
    conn: &Connection,
    args: &Value,
    exec_one: impl Fn(&Connection, &Value) -> ToolResult,
) -> ToolResult {
    let ops = match args.as_array() {
        Some(ops) if !ops.is_empty() => ops.clone(),
        Some(_) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Operations array must not be empty".to_string()),
                concept: None,
            }
        }
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Arguments must be a non-empty array of operations".to_string()),
                concept: None,
            }
        }
    };

    let mut results = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let result = exec_one(conn, op);
        if !result.success {
            return ToolResult {
                success: false,
                result: result.result,
                error: Some(format!(
                    "Operation {} failed: {}",
                    i,
                    result.error.unwrap_or_else(|| "unknown error".to_string()),
                )),
                concept: result.concept,
            };
        }
        results.push(result.result);
    }

    ToolResult {
        success: true,
        result: Some(serde_json::json!({ "results": results })),
        error: None,
        concept: None,
    }
}

pub(super) fn run_atomic(
    conn: &mut Connection,
    args: &Value,
    app: Option<&tauri::AppHandle>,
    exec_one: impl Fn(&mut Connection, &Value) -> ToolResult,
) -> ToolResult {
    run_atomic_observed(conn, args, app, &mut false, exec_one)
}

// Only a failed operation followed by a successful, complete rollback is
// evidence. In particular, don't infer anything from a failed COMMIT.
pub(super) fn run_atomic_observed(
    conn: &mut Connection,
    args: &Value,
    app: Option<&tauri::AppHandle>,
    operation_rolled_back: &mut bool,
    exec_one: impl Fn(&mut Connection, &Value) -> ToolResult,
) -> ToolResult {
    *operation_rolled_back = false;
    let ops = match args.as_array() {
        Some(ops) if !ops.is_empty() => ops.clone(),
        Some(_) => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Operations array must not be empty".to_string()),
                concept: None,
            }
        }
        None => {
            return ToolResult {
                success: false,
                result: None,
                error: Some("Arguments must be a non-empty array of operations".to_string()),
                concept: None,
            }
        }
    };

    if let Some(context) = active_ingestion_idempotency() {
        match load_ingestion_action_result(conn, &context.action_iri) {
            Ok(Some(result)) => return result,
            Ok(None) => {}
            Err(error) => {
                return ToolResult {
                    success: false,
                    result: None,
                    error: Some(format!(
                        "Failed to inspect idempotent ingestion action: {error}"
                    )),
                    concept: None,
                }
            }
        }
    }

    take_events();

    if let Err(e) = conn.execute_batch("BEGIN IMMEDIATE") {
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!("Failed to start transaction: {e}")),
            concept: None,
        };
    }

    let before_tx = match crate::owl::current_snapshot_tx(conn) {
        Ok(tx) => tx,
        Err(error) => {
            conn.execute_batch("ROLLBACK").ok();
            return ToolResult {
                success: false,
                result: None,
                error: Some(format!("Failed to read pre-change transaction: {error}")),
                concept: None,
            };
        }
    };

    let guard = enter_batch_transaction();
    let notifications = guard.track_notifications();
    let mut results = Vec::new();

    for (i, op) in ops.iter().enumerate() {
        let result = exec_one(conn, op);
        if !result.success {
            *operation_rolled_back = conn.execute_batch("ROLLBACK").is_ok() && conn.is_autocommit();
            take_events();
            take_property_recalcs();
            take_instance_recalcs();
            return ToolResult {
                success: false,
                result: result.result,
                error: Some(format!(
                    "Operation {} failed: {}",
                    i,
                    result.error.unwrap_or_else(|| "unknown error".to_string()),
                )),
                concept: result.concept,
            };
        }
        results.push(result.result);
    }

    // @story foundation:UserStory_1798649316758
    // @ac foundation:AcceptanceCriterion_1798649316428
    // Wait for the complete batch. Explicit values must take precedence and
    // a default failure must invalidate every operation and its queued events.
    if let Err(error) = guard.finish_creations(conn) {
        *operation_rolled_back = conn.execute_batch("ROLLBACK").is_ok() && conn.is_autocommit();
        take_events();
        take_property_recalcs();
        take_instance_recalcs();
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!("Failed to apply property defaults: {error}")),
            concept: None,
        };
    }

    let output = ToolResult {
        success: true,
        result: Some(serde_json::json!({
            "operationsCompleted": results.len(),
            "results": results,
        })),
        error: None,
        concept: None,
    };

    if let Some(context) = active_ingestion_idempotency() {
        if let Err(error) = persist_ingestion_action_result(conn, &context, &output) {
            conn.execute_batch("ROLLBACK").ok();
            take_events();
            return ToolResult {
                success: false,
                result: None,
                error: Some(format!(
                    "Failed to commit idempotent ingestion action: {error}"
                )),
                concept: None,
            };
        }
    }

    let mut pending_events = take_events();
    if let Some(context) = active_ingestion_idempotency() {
        if let Err(error) = link_ingestion_outputs_to_source(conn, &context, &mut pending_events) {
            conn.execute_batch("ROLLBACK").ok();
            take_events();
            return ToolResult {
                success: false,
                result: None,
                error: Some(format!(
                    "Failed to link recorded facts to their source: {error}"
                )),
                concept: None,
            };
        }
    }
    for (_, payload) in &mut pending_events {
        if let Some(entity_id) = payload.get("entityId").and_then(serde_json::Value::as_str) {
            let tx = match crate::owl::entity_last_tx(conn, entity_id) {
                Ok(Some(tx)) if tx > 0 => tx,
                Ok(_) => {
                    conn.execute_batch("ROLLBACK").ok();
                    take_events();
                    return ToolResult {
                        success: false,
                        result: None,
                        error: Some(format!("No transaction revision exists for {entity_id}")),
                        concept: None,
                    };
                }
                Err(error) => {
                    conn.execute_batch("ROLLBACK").ok();
                    take_events();
                    return ToolResult {
                        success: false,
                        result: None,
                        error: Some(format!(
                            "Failed to identify revision for {entity_id}: {error}"
                        )),
                        concept: None,
                    };
                }
            };
            payload["tx"] = serde_json::Value::Number(tx.into());
        }
    }

    let after_tx = match crate::owl::current_snapshot_tx(conn) {
        Ok(tx) => tx,
        Err(error) => {
            conn.execute_batch("ROLLBACK").ok();
            take_events();
            take_property_recalcs();
            take_instance_recalcs();
            return ToolResult {
                success: false,
                result: None,
                error: Some(format!("Failed to read post-change transaction: {error}")),
                concept: None,
            };
        }
    };

    if let Err(e) = conn.execute_batch("COMMIT") {
        conn.execute_batch("ROLLBACK").ok();
        take_events();
        return ToolResult {
            success: false,
            result: None,
            error: Some(format!("Failed to commit transaction: {e}")),
            concept: None,
        };
    }

    notifications.committed();
    if let Some(app_handle) = app {
        for (name, payload) in pending_events {
            crate::realtime::emit_queued_from_committed_write(app_handle, &name, payload);
        }

        dispatch_formula_recalcs(app_handle, before_tx, after_tx);
    } else {
        take_events();
        take_property_recalcs();
        take_instance_recalcs();
    }

    output
}

pub(crate) fn load_ingestion_action_result(
    conn: &Connection,
    action_iri: &str,
) -> Result<Option<ToolResult>, String> {
    let Some(action) = Individual::get(conn, action_iri).map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let serialized = action
        .properties
        .iter()
        .find(|(property, _)| property == "foundation:ingestionActionResult")
        .and_then(|(_, value)| value.as_literal())
        .ok_or_else(|| format!("Idempotency record {action_iri} has no stored result"))?;
    serde_json::from_str(&serialized)
        .map(Some)
        .map_err(|error| format!("Idempotency record {action_iri} has invalid result: {error}"))
}

pub(crate) fn persist_ingestion_action_result(
    conn: &mut Connection,
    context: &IngestionIdempotencyContext,
    result: &ToolResult,
) -> Result<(), String> {
    let serialized = serde_json::to_string(result).map_err(|error| error.to_string())?;
    let action = Individual::new(&context.action_iri);
    action
        .assert(
            conn,
            "foundation:IngestionAction",
            &format!("{} · {}", context.tool_name, &context.input_hash[..12]),
            "home",
            "ingestion",
        )
        .map_err(|error| error.to_string())?;
    action
        .add_property(
            conn,
            "foundation:ingestionActionStatus",
            vec![Object::Literal {
                value: "Completed".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            "ingestion",
        )
        .map_err(|error| error.to_string())?;
    action
        .add_property(
            conn,
            "foundation:ingestionActionBatch",
            vec![Object::Iri(context.batch_iri.clone())],
            "ingestion",
        )
        .map_err(|error| error.to_string())?;
    action
        .add_property(
            conn,
            "foundation:ingestionActionTool",
            vec![Object::Literal {
                value: context.tool_name.clone(),
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            "ingestion",
        )
        .map_err(|error| error.to_string())?;
    action
        .add_property(
            conn,
            "foundation:ingestionActionInputHash",
            vec![Object::Literal {
                value: context.input_hash.clone(),
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            "ingestion",
        )
        .map_err(|error| error.to_string())?;
    action
        .add_property(
            conn,
            "foundation:ingestionActionResult",
            vec![Object::Literal {
                value: serialized,
                datatype: Some("xsd:string".into()),
                language: None,
            }],
            "ingestion",
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn link_ingestion_outputs_to_source(
    conn: &mut Connection,
    context: &IngestionIdempotencyContext,
    pending_events: &mut Vec<(String, Value)>,
) -> Result<(), String> {
    let Some(session_iri) =
        crate::owl::get_iri_property(conn, &context.batch_iri, "foundation:ingestionBatchSession")
            .map_err(|error| error.to_string())?
    else {
        return Ok(());
    };
    let (source_iri, _, _, _) =
        crate::core_ontology::ingestion::source_context(conn, &session_iri)?;
    let Some(source_iri) = source_iri else {
        return Ok(());
    };

    let entity_iris = pending_events
        .iter()
        .filter_map(|(_, payload)| {
            payload
                .get("entityId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect::<std::collections::BTreeSet<_>>();
    for entity_iri in entity_iris {
        if entity_iri == source_iri {
            continue;
        }
        let entity_type = crate::owl::get_iri_property(conn, &entity_iri, "rdf:type")
            .map_err(|error| error.to_string())?;
        if entity_type.as_deref().is_some_and(|entity_type| {
            entity_type == "owl:Class"
                || entity_type == "owl:ObjectProperty"
                || entity_type == "owl:DatatypeProperty"
                || entity_type.starts_with("foundation:Ingestion")
                || entity_type == "foundation:AIConversation"
                || entity_type == "foundation:AIConversationMessage"
                || entity_type == "foundation:WhatsAppMessage"
        }) {
            continue;
        }
        let already_linked = crate::owl::Individual::get(conn, &source_iri)
            .map_err(|error| error.to_string())?
            .is_some_and(|source| {
                source.properties.iter().any(|(predicate, object)| {
                    predicate == "foundation:ingestionProducedEntity"
                        && object.as_iri() == Some(entity_iri.as_str())
                })
            });
        if already_linked {
            continue;
        }
        crate::owl::Individual::new(&source_iri)
            .append_property(
                conn,
                "foundation:ingestionProducedEntity",
                vec![Object::Iri(entity_iri)],
                "ingestion",
            )
            .map_err(|error| error.to_string())?;
    }
    pending_events.extend(take_events());
    Ok(())
}

fn dispatch_formula_recalcs(app: &tauri::AppHandle, before_tx: i64, after_tx: i64) {
    use crate::commands::formula_worker::FormulaWorker;
    use tauri::Manager;

    if app.try_state::<FormulaWorker>().is_none() {
        take_property_recalcs();
        take_instance_recalcs();
        return;
    }

    let properties = take_property_recalcs();
    let instances = take_instance_recalcs();
    let executor = match app.try_state::<crate::owl::DbExecutor>() {
        Some(executor) => executor.inner().clone(),
        None => return,
    };
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        for property_iri in properties {
            match crate::commands::formula_worker::cancel_and_create_property_job(
                &executor,
                &property_iri,
            )
            .await
            {
                Ok(job) => {
                    if let Some(worker) = app_handle.try_state::<FormulaWorker>() {
                        if let Err(error) = worker.enqueue(job, vec![], vec![]) {
                            crate::commands::log_backend("error", &format!("Failed to enqueue formula property recalculation {property_iri}: {error}"));
                        }
                    }
                }
                Err(error) => crate::commands::log_backend(
                    "error",
                    &format!(
                        "Failed to enqueue formula property recalculation {property_iri}: {error}"
                    ),
                ),
            }
        }
        for (instance_iri, changed_property_iri) in instances {
            match crate::commands::formula_worker::create_instance_recalc_jobs_for_change(
                &executor,
                &instance_iri,
                &changed_property_iri,
                before_tx,
                after_tx,
            ).await {
                Ok(jobs) => for job in jobs {
                    if let Some(worker) = app_handle.try_state::<FormulaWorker>() {
                        if let Err(error) = worker.enqueue(job, vec![], vec![]) {
                            crate::commands::log_backend("error", &format!("Failed to enqueue formula instance recalculation for {instance_iri}: {error}"));
                        }
                    }
                },
                Err(error) => crate::commands::log_backend("error", &format!("Failed to enqueue formula instance recalculation for {instance_iri}: {error}")),
            }
        }
    });
}

#[cfg(test)]
mod idempotency_tests {
    use super::{ingestion_action_context, run_atomic, with_ingestion_idempotency};
    use crate::ai::functions::ToolResult;
    use crate::eavto::test_helpers::setup_test_db;
    use crate::owl::Individual;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn action_key_ignores_object_key_order_but_scopes_to_batch_and_tool() {
        let first = ingestion_action_context(
            "foundation:IngestionBatch_a",
            "assert_individual",
            &json!({"iri":"foundation:Person_1", "label":"Ana"}),
        );
        let reordered = ingestion_action_context(
            "foundation:IngestionBatch_a",
            "assert_individual",
            &json!({"label":"Ana", "iri":"foundation:Person_1"}),
        );
        let other_batch = ingestion_action_context(
            "foundation:IngestionBatch_b",
            "assert_individual",
            &json!({"iri":"foundation:Person_1", "label":"Ana"}),
        );
        let other_tool = ingestion_action_context(
            "foundation:IngestionBatch_a",
            "replace_property_values",
            &json!({"iri":"foundation:Person_1", "label":"Ana"}),
        );

        assert_eq!(first.action_iri, reordered.action_iri);
        assert_ne!(first.action_iri, other_batch.action_iri);
        assert_ne!(first.action_iri, other_tool.action_iri);
    }

    #[test]
    fn action_key_is_stable_for_the_same_source_across_revisions_but_not_other_sources() {
        let first_revision = ingestion_action_context(
            "foundation:IngestionBatch_1|source-items=foundation:IngestionItem_status1",
            "assert_individual",
            &json!({"iri":"foundation:Event_1", "label":"Release"}),
        );
        let later_revision = ingestion_action_context(
            "foundation:IngestionBatch_2|source-items=foundation:IngestionItem_status1",
            "assert_individual",
            &json!({"label":"Release", "iri":"foundation:Event_1"}),
        );
        let another_source = ingestion_action_context(
            "foundation:IngestionBatch_2|source-items=foundation:IngestionItem_status2",
            "assert_individual",
            &json!({"iri":"foundation:Event_1", "label":"Release"}),
        );

        assert_eq!(first_revision.action_iri, later_revision.action_iri);
        assert_ne!(first_revision.batch_iri, later_revision.batch_iri);
        assert_ne!(first_revision.action_iri, another_source.action_iri);
    }

    #[test]
    fn committed_write_replays_result_without_running_mutation_again() {
        let mut conn = setup_test_db();
        crate::owl::seed_icon_library(&mut conn);
        crate::core_ontology::ingestion::sync_schema(&mut conn).unwrap();
        Individual::new("foundation:IngestionBatch_fixture")
            .assert(
                &mut conn,
                "foundation:IngestionBatch",
                "Fixture Batch",
                "home",
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionBatch_fixture_revision_2")
            .assert(
                &mut conn,
                "foundation:IngestionBatch",
                "Fixture Batch Revision 2",
                "home",
                "test",
            )
            .unwrap();
        let context = ingestion_action_context(
            "foundation:IngestionBatch_fixture|source-items=foundation:IngestionItem_fixture",
            "assert_individual",
            &json!({"iri":"foundation:IngestionFixture_1"}),
        );
        let mutation_count = AtomicUsize::new(0);
        let arguments = json!([{}]);

        let first = with_ingestion_idempotency(context.clone(), || {
            run_atomic(&mut conn, &arguments, None, |_conn, _operation| {
                mutation_count.fetch_add(1, Ordering::SeqCst);
                ToolResult {
                    success: true,
                    result: Some(json!({"iri":"foundation:IngestionFixture_1"})),
                    error: None,
                    concept: None,
                }
            })
        });
        let next_revision_context = ingestion_action_context(
            "foundation:IngestionBatch_fixture_revision_2|source-items=foundation:IngestionItem_fixture",
            "assert_individual",
            &json!({"iri":"foundation:IngestionFixture_1"}),
        );
        assert_eq!(context.action_iri, next_revision_context.action_iri);
        assert_ne!(context.batch_iri, next_revision_context.batch_iri);
        let second = with_ingestion_idempotency(next_revision_context, || {
            run_atomic(&mut conn, &arguments, None, |_conn, _operation| {
                mutation_count.fetch_add(1, Ordering::SeqCst);
                ToolResult {
                    success: true,
                    result: Some(json!({"iri":"foundation:IngestionFixture_1"})),
                    error: None,
                    concept: None,
                }
            })
        });

        assert!(first.success, "{:?}", first.error);
        assert!(second.success);
        assert_eq!(first.result, second.result);
        assert_eq!(mutation_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn committed_ingestion_facts_link_back_to_the_source_conversation() {
        // Same prerequisites as the queue's publication/conversation tests.
        let mut conn = crate::core_ontology::ingestion::tests::whatsapp_test_connection();
        if !crate::owl::Class::exists(&conn, "foundation:AbstractContinuant") {
            crate::owl::Class::new("foundation:AbstractContinuant")
                .assert(
                    &mut conn,
                    crate::owl::ClassType::OwlClass,
                    "Abstract Continuant",
                    "category",
                    None,
                    "test",
                )
                .unwrap();
        }
        Individual::new("foundation:WhatsAppConversation_fixture")
            .assert_without_icon(
                &mut conn,
                "foundation:WhatsAppConversation",
                "Conversation fixture",
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionSession_fixture")
            .assert_without_icon(
                &mut conn,
                "foundation:IngestionSession",
                "Session fixture",
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionSession_fixture")
            .add_property(
                &mut conn,
                "foundation:ingestionSourceConversation",
                vec![crate::owl::Object::Iri(
                    "foundation:WhatsAppConversation_fixture".into(),
                )],
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionBatch_fixture")
            .assert_without_icon(
                &mut conn,
                "foundation:IngestionBatch",
                "Batch fixture",
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionBatch_fixture")
            .add_property(
                &mut conn,
                "foundation:ingestionBatchSession",
                vec![crate::owl::Object::Iri(
                    "foundation:IngestionSession_fixture".into(),
                )],
                "test",
            )
            .unwrap();

        let context = ingestion_action_context(
            "foundation:IngestionBatch_fixture",
            "assert_individual",
            &json!({"iri":"foundation:RecordedFact_fixture"}),
        );
        let result = with_ingestion_idempotency(context, || {
            run_atomic(&mut conn, &json!([{}]), None, |conn, _operation| {
                crate::ai::functions::individual::assert_individual_one(
                    conn,
                    &json!({
                        "class_iri":"foundation:WhatsAppConversation",
                        "label":"Recorded conversation fact",
                        "icon":"forum"
                    }),
                )
            })
        });

        assert!(result.success, "{:?}", result.error);
        let recorded_iri = result
            .result
            .as_ref()
            .and_then(|result| result["results"][0]["iri"].as_str())
            .expect("assert_individual returns its ontology IRI");
        let source = Individual::get(&conn, "foundation:WhatsAppConversation_fixture")
            .unwrap()
            .unwrap();
        assert!(source.properties.iter().any(|(property, value)| {
            property == "foundation:ingestionProducedEntity" && value.as_iri() == Some(recorded_iri)
        }));

        crate::core_ontology::whatsapp::sync_schema(&mut conn).unwrap();
        Individual::new("foundation:WhatsAppStatus_fixture")
            .assert_without_icon(
                &mut conn,
                "foundation:WhatsAppStatus",
                "Publication fixture",
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionSession_publication_fixture")
            .assert_without_icon(
                &mut conn,
                "foundation:IngestionSession",
                "Publication ingestion session",
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionSession_publication_fixture")
            .add_property(
                &mut conn,
                "foundation:ingestionSourceType",
                vec![crate::owl::Object::Literal {
                    value: "publication".into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionSession_publication_fixture")
            .add_property(
                &mut conn,
                "foundation:ingestionSessionSourceEntity",
                vec![crate::owl::Object::Iri(
                    "foundation:WhatsAppStatus_fixture".into(),
                )],
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionBatch_publication_fixture")
            .assert_without_icon(
                &mut conn,
                "foundation:IngestionBatch",
                "Publication batch",
                "test",
            )
            .unwrap();
        Individual::new("foundation:IngestionBatch_publication_fixture")
            .add_property(
                &mut conn,
                "foundation:ingestionBatchSession",
                vec![crate::owl::Object::Iri(
                    "foundation:IngestionSession_publication_fixture".into(),
                )],
                "test",
            )
            .unwrap();
        let publication_context = ingestion_action_context(
            "foundation:IngestionBatch_publication_fixture|source-items=foundation:IngestionItem_publication",
            "assert_individual",
            &json!({"label":"Publication fact"}),
        );
        let publication_result = with_ingestion_idempotency(publication_context, || {
            run_atomic(&mut conn, &json!([{}]), None, |conn, _operation| {
                crate::ai::functions::individual::assert_individual_one(
                    conn,
                    &json!({
                        "class_iri":"foundation:AbstractContinuant",
                        "label":"Recorded publication fact",
                        "icon":"description"
                    }),
                )
            })
        });
        assert!(publication_result.success, "{:?}", publication_result.error);
        let publication_fact = publication_result
            .result
            .as_ref()
            .and_then(|result| result["results"][0]["iri"].as_str())
            .expect("publication action returns its ontology IRI");
        let publication = Individual::get(&conn, "foundation:WhatsAppStatus_fixture")
            .unwrap()
            .unwrap();
        assert!(publication.properties.iter().any(|(property, value)| {
            property == "foundation:ingestionProducedEntity"
                && value.as_iri() == Some(publication_fact)
        }));
    }
}
