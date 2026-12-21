use std::collections::{HashMap, HashSet, VecDeque};

pub type ExecutionContext = HashMap<String, String>;

pub type FlowMap = HashMap<String, Vec<(String, Option<String>)>>;

const OUTPUT_PROPERTY_OVERLAY_PREFIX: &str = "__dryRunOutputProperty:";

fn output_property_overlay_key(entity_iri: &str, property_iri: &str) -> String {
    format!("{OUTPUT_PROPERTY_OVERLAY_PREFIX}{entity_iri}:{property_iri}")
}

pub(super) fn set_output_property_overlay(
    ctx: &mut ExecutionContext,
    entity_iri: &str,
    property_iri: &str,
    value: &str,
) {
    if value.is_empty() {
        return;
    }
    ctx.insert(
        output_property_overlay_key(entity_iri, property_iri),
        value.to_string(),
    );
}

pub(super) fn output_property_overlay_values(
    ctx: &ExecutionContext,
    entity_iri: &str,
    property_iri: &str,
) -> Option<Vec<String>> {
    let value = ctx.get(&output_property_overlay_key(entity_iri, property_iri))?;
    if value.is_empty() {
        return Some(Vec::new());
    }
    Some(
        super::executor::split_iri_lines(value)
            .unwrap_or_else(|| vec![value.clone()]),
    )
}

pub(super) async fn resolve_collection_property_values(
    ctx: &ExecutionContext,
    entity_iri: &str,
    property_iri: &str,
    executor: &crate::owl::DbExecutor,
) -> Result<Vec<String>, String> {
    if let Some(values) = output_property_overlay_values(ctx, entity_iri, property_iri) {
        return Ok(values);
    }

    let entity_iri = entity_iri.to_string();
    let property_iri = property_iri.to_string();
    executor
        .read(move |conn| {
            crate::owl::get_all_property_values(conn, &entity_iri, &property_iri)
                .map_err(|error| error.to_string())
        })
        .await
}

pub(super) fn evaluate_condition_ctx(expr: &str, ctx: &ExecutionContext) -> bool {
    let expr = expr.trim();

    if let Some(dot_pos) = expr.find(".includes(") {
        let key = expr[..dot_pos].trim();
        let rest = expr[dot_pos + ".includes(".len()..].trim_end_matches(')');
        let value = rest.trim().trim_matches('\'').trim_matches('"');
        return ctx.get(key).map(|v| v.contains(value)).unwrap_or(false);
    }

    for op in &["===", "!==", "==", "!="] {
        if let Some(op_pos) = expr.find(op) {
            let key = expr[..op_pos].trim();
            let val = expr[op_pos + op.len()..]
                .trim()
                .trim_matches('\'')
                .trim_matches('"');
            let ctx_val = ctx.get(key).map(|s| s.as_str()).unwrap_or("");
            return if op.starts_with('!') {
                ctx_val != val
            } else {
                ctx_val == val
            };
        }
    }

    if let Some(key) = expr.strip_prefix('!') {
        return ctx.get(key.trim()).map(|v| v.is_empty()).unwrap_or(true);
    }

    ctx.get(expr).map(|v| !v.is_empty()).unwrap_or(false)
}

async fn resolve_entity_property(
    ctx_key: &str,
    prop_name: &str,
    ctx: &ExecutionContext,
    executor: &crate::owl::DbExecutor,
) -> Option<String> {
    let entity_iri = ctx.get(ctx_key)?.clone();
    if !entity_iri.contains(':') || entity_iri.contains(' ') {
        return None;
    }
    let prop_iri = format!("foundation:{}", prop_name);
    if let Some(values) = output_property_overlay_values(ctx, &entity_iri, &prop_iri) {
        return Some(values.into_iter().next().unwrap_or_default());
    }
    executor
        .read(move |conn| {
            if let Ok(Some(v)) = crate::owl::get_iri_property(conn, &entity_iri, &prop_iri) {
                return Ok(Some(v));
            }
            crate::owl::get_literal_property(conn, &entity_iri, &prop_iri)
                .map_err(|e| e.to_string())
        })
        .await
        .ok()
        .flatten()
}

// @story foundation:UserStory_1773785262881
// @ac foundation:AcceptanceCriterion_1797091134845
pub(super) async fn evaluate_condition(
    expr: &str,
    ctx: &ExecutionContext,
    executor: &crate::owl::DbExecutor,
) -> bool {
    let expr_trimmed = expr.trim();

    if let Some(dot_pos) = expr_trimmed.find('.') {
        let potential_key = expr_trimmed[..dot_pos].trim();
        let rest = expr_trimmed[dot_pos + 1..].trim();

        if !rest.starts_with("includes(") && ctx.contains_key(potential_key) {
            for op in &["===", "!==", "==", "!="] {
                if let Some(op_pos) = rest.find(op) {
                    let prop_name = rest[..op_pos].trim();
                    let value = rest[op_pos + op.len()..]
                        .trim()
                        .trim_matches('\'')
                        .trim_matches('"');
                    if let Some(entity_val) =
                        resolve_entity_property(potential_key, prop_name, ctx, executor).await
                    {
                        return if op.starts_with('!') {
                            entity_val != value
                        } else {
                            entity_val == value
                        };
                    }
                }
            }
        }
    }

    evaluate_condition_ctx(expr_trimmed, ctx)
}

pub(super) async fn choose_gateway_target(
    outgoing: &[(String, Option<String>)],
    ctx: &ExecutionContext,
    executor: &crate::owl::DbExecutor,
) -> Option<String> {
    for (target, condition) in outgoing {
        if let Some(condition) = condition {
            if evaluate_condition(condition, ctx, executor).await {
                return Some(target.clone());
            }
        }
    }
    outgoing
        .iter()
        .find(|(_, condition)| condition.is_none())
        .map(|(target, _)| target.clone())
}

pub(super) fn reachable_from(start: &str, adjacency: &FlowMap) -> HashSet<String> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(start.to_string());
    while let Some(node) = queue.pop_front() {
        if visited.insert(node.clone()) {
            if let Some(neighbors) = adjacency.get(&node) {
                for (target, _) in neighbors {
                    queue.push_back(target.clone());
                }
            }
        }
    }
    visited
}

pub fn interpolate(template: &str, ctx: &ExecutionContext) -> String {
    let mut result = template.to_string();
    for (key, value) in ctx {
        result = result.replace(&format!("{{{{{}}}}}", key), value);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{DbExecutor, Object, Triple};

    #[tokio::test]
    async fn gateway_condition_accepts_multi_iri_control_output() {
        let control = "foundation:AutomationExecutionControl_gateway_fixture";
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("gateway-condition.db");
        let mut conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        crate::eavto::store::assert_triples(
            &mut conn,
            &[
                Triple::new(
                    control,
                    "foundation:selectedDataSyncRawRecord",
                    Object::Iri("foundation:RawDataRecord_one".into()),
                ),
                Triple::new(
                    control,
                    "foundation:selectedDataSyncRawRecord",
                    Object::Iri("foundation:RawDataRecord_two".into()),
                ),
            ],
            "test",
        )
        .unwrap();
        let executor = DbExecutor::new(conn, db_path);
        let mut ctx = ExecutionContext::new();
        ctx.insert("self".into(), control.into());

        let outgoing = vec![
            ("foundation:End_empty".into(), None),
            (
                "foundation:CodeTask_materialize".into(),
                Some("self.selectedDataSyncRawRecord != ''".into()),
            ),
        ];
        assert_eq!(
            choose_gateway_target(&outgoing, &ctx, &executor).await.as_deref(),
            Some("foundation:CodeTask_materialize"),
        );
    }

    #[tokio::test]
    async fn gateway_uses_default_end_when_control_output_is_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("gateway-condition-empty.db");
        let conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let executor = DbExecutor::new(conn, db_path);
        let mut ctx = ExecutionContext::new();
        ctx.insert(
            "self".into(),
            "foundation:AutomationExecutionControl_empty_fixture".into(),
        );
        let outgoing = vec![
            ("foundation:End_empty".into(), None),
            (
                "foundation:CodeTask_materialize".into(),
                Some("self.selectedDataSyncRawRecord != ''".into()),
            ),
        ];

        assert_eq!(
            choose_gateway_target(&outgoing, &ctx, &executor).await.as_deref(),
            Some("foundation:End_empty"),
        );
    }

    #[tokio::test]
    async fn gateway_reads_dry_run_output_overlay_without_persisting_it() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("gateway-dry-run-overlay.db");
        let mut conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let control = "foundation:AutomationExecutionControl_dry_run_fixture";
        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                control,
                "foundation:selectedDataSyncRawRecord",
                Object::Iri("foundation:RawDataRecord_persisted".into()),
            )],
            "test",
        )
        .unwrap();
        let executor = DbExecutor::new(conn, db_path);
        let mut ctx = ExecutionContext::new();
        ctx.insert("self".into(), control.into());
        set_output_property_overlay(
            &mut ctx,
            control,
            "foundation:selectedDataSyncRawRecord",
            "foundation:RawDataRecord_fixture",
        );
        let outgoing = vec![
            ("foundation:End_empty".into(), None),
            (
                "foundation:CodeTask_materialize".into(),
                Some("self.selectedDataSyncRawRecord != ''".into()),
            ),
        ];

        assert_eq!(
            choose_gateway_target(&outgoing, &ctx, &executor).await.as_deref(),
            Some("foundation:CodeTask_materialize"),
        );
        assert_eq!(
            resolve_entity_property("self", "selectedDataSyncRawRecord", &ctx, &executor).await,
            Some("foundation:RawDataRecord_fixture".into()),
        );
        assert_eq!(
            output_property_overlay_values(
                &ctx,
                control,
                "foundation:selectedDataSyncRawRecord",
            ),
            Some(vec!["foundation:RawDataRecord_fixture".into()]),
        );
        assert_eq!(
            executor
                .read(move |conn| {
                    crate::owl::get_iri_property(
                        conn,
                        control,
                        "foundation:selectedDataSyncRawRecord",
                    )
                    .map_err(|error| error.to_string())
                })
                .await
                .unwrap(),
            Some("foundation:RawDataRecord_persisted".into()),
        );
    }

    #[tokio::test]
    async fn empty_dry_run_output_preserves_previous_overlay_and_persisted_value() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("gateway-dry-run-empty-overlay.db");
        let mut conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let control = "foundation:AutomationExecutionControl_dry_run_empty_fixture";
        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                control,
                "foundation:selectedDataSyncRawRecord",
                Object::Iri("foundation:RawDataRecord_persisted".into()),
            )],
            "test",
        )
        .unwrap();
        let executor = DbExecutor::new(conn, db_path);
        let mut ctx = ExecutionContext::new();
        ctx.insert("self".into(), control.into());
        set_output_property_overlay(
            &mut ctx,
            control,
            "foundation:selectedDataSyncRawRecord",
            "foundation:RawDataRecord_previous_stage",
        );
        set_output_property_overlay(
            &mut ctx,
            control,
            "foundation:selectedDataSyncRawRecord",
            "",
        );
        let outgoing = vec![
            ("foundation:End_empty".into(), None),
            (
                "foundation:CodeTask_materialize".into(),
                Some("self.selectedDataSyncRawRecord != ''".into()),
            ),
        ];

        assert_eq!(
            choose_gateway_target(&outgoing, &ctx, &executor).await.as_deref(),
            Some("foundation:CodeTask_materialize"),
        );
        assert_eq!(
            output_property_overlay_values(
                &ctx,
                control,
                "foundation:selectedDataSyncRawRecord",
            ),
            Some(vec!["foundation:RawDataRecord_previous_stage".into()]),
        );
        assert_eq!(
            executor
                .read(move |conn| {
                    crate::owl::get_iri_property(
                        conn,
                        control,
                        "foundation:selectedDataSyncRawRecord",
                    )
                    .map_err(|error| error.to_string())
                })
                .await
                .unwrap(),
            Some("foundation:RawDataRecord_persisted".into()),
        );
    }

    #[tokio::test]
    async fn subprocess_loop_collection_reads_dry_run_overlay_without_persisting() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("loop-collection-dry-run-overlay.db");
        let mut conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let control = "foundation:AutomationExecutionControl_loop_fixture";
        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                control,
                "foundation:selectedDataSyncRawRecord",
                Object::Iri("foundation:RawDataRecord_persisted".into()),
            )],
            "test",
        )
        .unwrap();
        let executor = DbExecutor::new(conn, db_path);
        let mut ctx = ExecutionContext::new();
        set_output_property_overlay(
            &mut ctx,
            control,
            "foundation:selectedDataSyncRawRecord",
            "foundation:RawDataRecord_first\nfoundation:RawDataRecord_second",
        );

        assert_eq!(
            resolve_collection_property_values(
                &ctx,
                control,
                "foundation:selectedDataSyncRawRecord",
                &executor,
            )
            .await
            .unwrap(),
            vec![
                "foundation:RawDataRecord_first",
                "foundation:RawDataRecord_second",
            ],
        );
        assert_eq!(
            executor
                .read(move |conn| {
                    crate::owl::get_all_property_values(
                        conn,
                        control,
                        "foundation:selectedDataSyncRawRecord",
                    )
                    .map_err(|error| error.to_string())
                })
                .await
                .unwrap(),
            vec!["foundation:RawDataRecord_persisted"],
        );
    }

    #[tokio::test]
    async fn empty_loop_collection_overlay_is_authoritative_and_db_fallback_still_works() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("loop-collection-empty-overlay.db");
        let mut conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let control = "foundation:AutomationExecutionControl_loop_empty_fixture";
        crate::eavto::store::assert_triples(
            &mut conn,
            &[Triple::new(
                control,
                "foundation:selectedDataSyncRawRecord",
                Object::Iri("foundation:RawDataRecord_persisted".into()),
            )],
            "test",
        )
        .unwrap();
        let executor = DbExecutor::new(conn, db_path);
        let mut ctx = ExecutionContext::new();

        assert_eq!(
            resolve_collection_property_values(
                &ctx,
                control,
                "foundation:selectedDataSyncRawRecord",
                &executor,
            )
            .await
            .unwrap(),
            vec!["foundation:RawDataRecord_persisted"],
        );

        ctx.insert(
            output_property_overlay_key(control, "foundation:selectedDataSyncRawRecord"),
            String::new(),
        );
        assert_eq!(
            resolve_collection_property_values(
                &ctx,
                control,
                "foundation:selectedDataSyncRawRecord",
                &executor,
            )
            .await
            .unwrap(),
            Vec::<String>::new(),
        );
        assert_eq!(
            executor
                .read(move |conn| {
                    crate::owl::get_all_property_values(
                        conn,
                        control,
                        "foundation:selectedDataSyncRawRecord",
                    )
                    .map_err(|error| error.to_string())
                })
                .await
                .unwrap(),
            vec!["foundation:RawDataRecord_persisted"],
        );
    }
}
