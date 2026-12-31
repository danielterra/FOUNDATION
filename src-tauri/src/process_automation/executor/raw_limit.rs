//! A RAW is charged at workflow creation, in the same serialized transaction
//! as its execution, control, and triggeredBy edge. No charge for a dry run,
//! an idempotency hit, a busy worker, or a rolled-back start.
// @story foundation:UserStory_1780503992254
// @traceability-gap missing-ac Actual RAW starts and terminal limit (foundation:Solution_1798584099109).
use super::*;
use crate::core_ontology::data_sync::{self as sync, attempts};
use crate::owl::{self, Connection};

pub(super) fn transform_source(
    conn: &Connection,
    raw: &str,
    process: &str,
) -> Result<Option<String>> {
    if !owl::is_instance_of(conn, raw, "foundation:RawDataRecord") {
        return Ok(None);
    }
    let source = owl::get_iri_property(conn, raw, "foundation:belongsToDataSource")
        .map_err(|e| e.to_string())?
        .ok_or("RAW owner missing")?;
    Ok(
        (owl::get_iri_property(conn, &source, "foundation:transformAutomation")
            .map_err(|e| e.to_string())?
            .as_deref()
            == Some(process))
        .then_some(source),
    )
}

pub(super) fn begin(
    conn: &mut Connection,
    raw: &str,
    process: &str,
    key: Option<&str>,
) -> Result<Option<(String, String, bool)>> {
    begin_inner(conn, raw, process, key, None)
}

pub(super) fn begin_automatic(
    conn: &mut Connection,
    raw: &str,
    process: &str,
    source: &str,
) -> Result<Option<(String, String, bool)>> {
    begin_inner(conn, raw, process, None, Some(source))
}

fn begin_inner(
    conn: &mut Connection,
    raw: &str,
    process: &str,
    key: Option<&str>,
    automatic_data_source: Option<&str>,
) -> Result<Option<(String, String, bool)>> {
    owl::with_transaction(conn, |conn| {
        if let Some(source) = automatic_data_source {
            let owner = owl::get_iri_property(conn, raw, "foundation:belongsToDataSource")
                .map_err(|error| error.to_string())?;
            if owner.as_deref() != Some(source)
                || !crate::ai::functions::data_sync::automatic_source_allows_transform(
                    conn, source, process,
                )?
            {
                return Ok(None);
            }
        }
        let keyed = key.map(deterministic_execution_iri);
        if let Some(old) = keyed.as_deref() {
            for existing in [
                format!(
                    "{}{}",
                    attempts::RUN_PREFIX,
                    old.trim_start_matches("foundation:WorkflowExecution_")
                ),
                old.to_owned(),
            ] {
                if Individual::get(conn, &existing)
                    .map_err(|e| e.to_string())?
                    .is_some()
                {
                    if !owl::has_property_iri(conn, &existing, "foundation:triggeredBy", raw)
                        || !owl::has_property_iri(
                            conn,
                            &existing,
                            "foundation:executesProcess",
                            process,
                        )
                    {
                        return Err("Execution identity belongs to a different transform".into());
                    }
                    return Ok(Some((existing, String::new(), false)));
                }
            }
        }
        if !attempts::reserve(conn, raw, process)? {
            return Ok(None);
        }
        let suffix = keyed
            .map(|id| {
                id.trim_start_matches("foundation:WorkflowExecution_")
                    .to_owned()
            })
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        let iri = format!("{}{suffix}", attempts::RUN_PREFIX);
        let exec = create_execution_record(conn, process, Some(&iri))?;
        Individual::add_iri_value(
            conn,
            &exec,
            "foundation:triggeredBy",
            raw,
            "process_automation",
        )
        .map_err(|e| e.to_string())?;
        let control = create_control_instance(conn, &exec, process)?;
        Ok(Some((exec, control, true)))
    })
}

pub(super) fn finalize(
    conn: &mut Connection,
    source: &str,
    raw: &str,
    error: Option<&str>,
) -> Result<()> {
    let reason = error
        .map(|e| crate::ai::functions::data_sync::transform_failure_reason(Some(e)))
        .unwrap_or("transform_completed_without_result");
    attempts::finish_pending(conn, source, raw, reason)
}

// An interrupted RAW workflow is not a license for the generic resumable
// step runner to re-enter an effect that may already have committed.
pub(super) async fn recover(executor: &DbExecutor, exec: &str) -> Result<bool> {
    if !exec.starts_with(attempts::RUN_PREFIX) {
        return Ok(false);
    }
    let id = exec.to_owned();
    let raw = executor
        .read(move |conn| {
            owl::get_iri_property(conn, &id, "foundation:triggeredBy")
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "Missing RAW on interrupted execution".to_string())
        })
        .await?;
    let Some(_guard) = try_acquire_datasync_raw_guard(&raw)? else {
        return Ok(true);
    };
    let id = exec.to_owned();
    executor
        .write(move |conn| {
            owl::with_transaction(conn, |conn| {
                if owl::get_iri_property(conn, &id, "foundation:hasStatus")
                    .map_err(|e| e.to_string())?
                    .as_deref()
                    != Some(STATUS_IN_PROGRESS)
                {
                    return Ok(String::new());
                }
                let source = owl::get_iri_property(conn, &raw, "foundation:belongsToDataSource")
                    .map_err(|e| e.to_string())?
                    .ok_or("Missing RAW owner")?;
                let control = owl::get_iri_property(conn, &id, "foundation:controlInstance")
                    .map_err(|e| e.to_string())?
                    .ok_or("Missing execution control")?;
                let cause = "transform_interrupted_without_result";
                finish_execution_record(conn, &id, Some(cause))?;
                owl::replace_all_property_iris(
                    conn,
                    &control,
                    "foundation:hasStatus",
                    &[STATUS_FAILED],
                    "process_automation",
                )
                .map_err(|e| e.to_string())?;
                attempts::finish_pending(conn, &source, &raw, cause)?;
                Ok(String::new())
            })
        })
        .await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::functions::data_sync::multi_entity_transform_tests::{define, setup};
    use crate::eavto::{store::assert_triples, Triple};
    use serde_json::json;
    const AUTO: &str = "test:Transform";
    fn fixture() -> (Connection, &'static str, &'static str) {
        let (mut c, s, r) = setup();
        let props = [
            ("foundation:executesProcess", "object", "owl:Thing"),
            ("foundation:triggeredBy", "object", "owl:Thing"),
            ("foundation:controlInstance", "object", "owl:Thing"),
            ("foundation:startedAt", "datatype", "xsd:dateTime"),
            ("foundation:hasStartTime", "datatype", "xsd:dateTime"),
            ("foundation:hasEndTime", "datatype", "xsd:dateTime"),
            ("foundation:errorMessage", "datatype", "xsd:string"),
        ];
        for (iri, ty, range) in props {
            define(
                &mut c,
                "define_property",
                json!({"operations":[{"iri":iri,"label":iri,"property_type":ty,"range":range}]}),
            );
        }
        let mut fields = props.iter().map(|x| x.0).collect::<Vec<_>>();
        fields.push("foundation:hasStatus");
        for iri in ["foundation:WorkflowExecution", "test:Control"] {
            define(
                &mut c,
                "define_class",
                json!({"operations":[{"iri":iri,"label":iri,"super_classes":["owl:Thing"],"icon":"sync_alt","add_properties":fields}]}),
            );
        }
        let iri = |s: &str| Object::Iri(s.into());
        let mut rows = vec![
            Triple::new(
                "foundation:icon-material-symbols-name-play_circle",
                "foundation:iconKey",
                lit_str("play_circle"),
            ),
            Triple::new(AUTO, "rdf:type", iri("owl:Thing")),
            Triple::new(AUTO, "foundation:controlClass", iri("test:Control")),
            Triple::new(s, "foundation:transformAutomation", iri(AUTO)),
        ];
        for status in [STATUS_COMPLETED, STATUS_IN_PROGRESS, STATUS_FAILED] {
            rows.push(Triple::new(status, "rdf:type", iri("foundation:Status")));
        }
        assert_triples(&mut c, &rows, "fixture").unwrap();
        (c, s, r)
    }
    fn advance(c: &mut Connection, r: &str) {
        Individual::clear_property(c, r, "foundation:rawNextRetryAt", "fixture").unwrap();
    }

    #[test]
    fn automatic_start_rechecks_source_and_binding_in_the_reservation() {
        let (mut conn, source, raw) = fixture();
        let active = sync::DATASOURCE_STATUS_ACTIVE;
        let paused = sync::DATASOURCE_STATUS_PAUSED;
        const REPLACEMENT: &str = "test:ReplacementTransform";
        if owl::Class::get(&conn, "foundation:Automation").unwrap().is_none() {
            define(
                &mut conn,
                "define_class",
                json!({"operations":[{"iri":"foundation:Automation","label":"Automation","super_classes":["owl:Thing"],"icon":"sync_alt"}]}),
            );
        }
        assert_triples(&mut conn, &[
            Triple::new(source, "foundation:transportKind", lit_str("integrated_library")),
            Triple::new(REPLACEMENT, "rdf:type", Object::Iri("foundation:Automation".into())),
        ], "fixture").unwrap();

        let set_iri = |conn: &mut Connection, property, value| {
            owl::replace_all_property_iris(conn, source, property, &[value], "fixture").unwrap();
        };
        set_iri(&mut conn, "foundation:hasStatus", active);
        assert!(crate::ai::functions::data_sync::automatic_source_allows_transform(
            &conn, source, AUTO,
        ).unwrap());

        // Both writes occur between a successful source check and reservation.
        set_iri(&mut conn, "foundation:hasStatus", paused);
        let paused_at = owl::current_snapshot_tx(&conn).unwrap();
        assert!(begin_automatic(&mut conn, raw, AUTO, source).unwrap().is_none());
        assert_eq!(owl::current_snapshot_tx(&conn).unwrap(), paused_at);
        set_iri(&mut conn, "foundation:hasStatus", active);
        set_iri(&mut conn, "foundation:transformAutomation", REPLACEMENT);
        let changed_at = owl::current_snapshot_tx(&conn).unwrap();
        assert!(begin_automatic(&mut conn, raw, AUTO, source).unwrap().is_none());
        assert_eq!(owl::current_snapshot_tx(&conn).unwrap(), changed_at);
        assert_eq!(attempts::history(&conn, source, raw).unwrap().starts, 0);

        assert_triples(&mut conn, &[Triple::new(
            AUTO, "rdf:type", Object::Iri("foundation:Automation".into()),
        )], "fixture").unwrap();
        set_iri(&mut conn, "foundation:transformAutomation", AUTO);
        assert!(begin_automatic(&mut conn, raw, AUTO, "test:AnotherSource").unwrap().is_none());
        let (_, _, started) = begin_automatic(&mut conn, raw, AUTO, source).unwrap().unwrap();
        assert!(started);
        assert!(begin_automatic(&mut conn, raw, AUTO, source).is_err());
        assert_eq!(attempts::history(&conn, source, raw).unwrap().starts, 1);
    }

    fn failed_run(c: &mut Connection, s: &str, r: &str, key: &str, err: Option<&str>) -> String {
        let (exec, _, started) = begin(c, r, AUTO, Some(key)).unwrap().unwrap();
        assert!(started);
        owl::with_transaction(c, |c| {
            finish_execution_record(c, &exec, err)?;
            finalize(c, s, r, err)
        })
        .unwrap();
        exec
    }
    fn nine() -> (Connection, &'static str, &'static str) {
        let (mut c, s, r) = fixture();
        for n in 1..=9 {
            let key = format!("k{n}");
            let exec = failed_run(&mut c, s, r, &key, Some("timeout"));
            assert_eq!(
                begin(&mut c, r, AUTO, Some(&key)).unwrap().unwrap(),
                (exec, String::new(), false)
            );
            let state = sync::inspect_raw_record(&c, r).unwrap();
            assert_eq!(state.retry_count, Some(n));
            assert_eq!(
                state.transform_status.as_deref(),
                Some(sync::STATUS_PENDING)
            );
            assert!(
                owl::get_literal_property(&c, r, "foundation:rawNextRetryAt")
                    .unwrap()
                    .is_some()
            );
            advance(&mut c, r);
        }
        (c, s, r)
    }
    #[test]
    fn nine_then_success_or_explicit_unsupported_remains_terminal() {
        for success in [true, false] {
            let (mut c, s, r) = nine();
            let (exec, _, _) = begin(&mut c, r, AUTO, None).unwrap().unwrap();
            assert!(
                begin(&mut c, r, AUTO, None).is_err(),
                "concurrent owner at ten"
            );
            if success {
                sync::mark_raw_transformed(&mut c, r, &[]).unwrap();
            } else {
                sync::raw_outcome::record(
                    &mut c,
                    s,
                    r,
                    "unsupported:unknown",
                    sync::raw_outcome::Outcome::Ignored,
                    None,
                )
                .unwrap();
            }
            finish_execution_record(&mut c, &exec, None).unwrap();
            finalize(&mut c, s, r, None).unwrap();
            assert!(begin(&mut c, r, AUTO, None).is_err());
            let state = sync::inspect_raw_record(&c, r).unwrap();
            assert_eq!(state.retry_count, Some(10));
            assert_eq!(
                state.transform_status.as_deref(),
                Some(if success {
                    sync::STATUS_TRANSFORMED
                } else {
                    sync::STATUS_SKIPPED
                })
            );
        }
    }
    #[test]
    fn timeout_and_no_result_are_terminal_exactly_on_tenth_start() {
        for error in [Some("timeout"), None] {
            let (mut c, s, r) = nine();
            failed_run(&mut c, s, r, "last", error);
            assert!(begin(&mut c, r, AUTO, None).is_err());
            assert!(!begin(&mut c, r, AUTO, Some("last")).unwrap().unwrap().2);
            assert_eq!(attempts::history(&c, s, r).unwrap().starts, 10);
            assert!(sync::validate_retryable(&c, r).is_err());
            let state = sync::inspect_raw_record(&c, r).unwrap();
            assert_eq!(state.transform_status.as_deref(), Some(sync::STATUS_ERROR));
            assert_eq!(
                state.transform_error.as_deref(),
                Some(if error.is_some() {
                    "transform_execution_timeout"
                } else {
                    "transform_completed_without_result"
                })
            );
        }
    }
    #[test]
    fn rollback_does_not_charge_an_unstarted_execution() {
        let (mut c, s, r) = fixture();
        Individual::clear_property(&mut c, AUTO, "foundation:controlClass", "fixture").unwrap();
        assert!(begin(&mut c, r, AUTO, None).is_err());
        assert_eq!(sync::inspect_raw_record(&c, r).unwrap().retry_count, None);
        assert_eq!(attempts::history(&c, s, r).unwrap().starts, 0);
    }
    #[tokio::test]
    async fn racing_for_last_start_and_reopening_committed_workflow_never_runs_eleven() {
        let (c, s, r) = nine();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("synthetic.db");
        // Only the synthetic in-memory fixture goes to disk. Re-open the
        // committed workflow with a new worker and no in-memory gate.
        c.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
            .unwrap();
        drop(c);
        let open =
            || foundation_core::eavto::test_helpers::open_isolated_fixture_executor(&path).unwrap();
        let db = open();
        let launch = || db.write(move |c| Ok(begin(c, r, AUTO, None)?.ok_or("unexpected stop")?.0));
        let (a, b) = tokio::join!(launch(), launch());
        let exec = match (a, b) {
            (Ok(id), Err(busy)) | (Err(busy), Ok(id)) => {
                assert!(busy.contains(DATASYNC_RAW_BUSY_ERROR), "{busy}");
                id
            }
            other => panic!("expected exactly one last start: {other:?}"),
        };
        drop(db);
        let db = open();
        assert!(recover(&db, &exec).await.unwrap());
        assert!(recover(&db, &exec).await.unwrap());
        db.write(move |c| {
            assert!(begin(c, r, AUTO, None).is_err());
            let h = attempts::history(c, s, r)?;
            assert_eq!(h.starts, 10);
            assert!(!h.active);
            let detail = sync::inspect_raw_record(c, r)?;
            assert_eq!(detail.transform_status.as_deref(), Some(sync::STATUS_ERROR));
            assert_eq!(
                detail.transform_error.as_deref(),
                Some("transform_interrupted_without_result")
            );
            assert_eq!(detail.retry_count, Some(10));
            assert!(!attempts::retry_allowed(c, s, r)?);
            Ok(String::new())
        })
        .await
        .unwrap();
    }

    #[test]
    fn preview_another_automation_and_duplicate_identity_spend_no_balance() {
        let (mut c, s, r) = fixture();
        assert_triples(
            &mut c,
            &[Triple::new(
                "test:not_the_transform",
                "rdf:type",
                Object::Iri("owl:Thing".into()),
            )],
            "fixture",
        )
        .unwrap();
        for (id, process) in [
            (format!("{}dry", attempts::PREVIEW_PREFIX), AUTO),
            ("test:other".to_string(), "test:not_the_transform"),
        ] {
            let exec = create_execution_record(&mut c, process, Some(&id)).unwrap();
            Individual::add_iri_value(&mut c, &exec, "foundation:triggeredBy", r, "fixture")
                .unwrap();
            finish_execution_record(&mut c, &exec, None).unwrap();
        }
        let key = Some("same");
        let first = begin(&mut c, r, AUTO, key).unwrap().unwrap();
        assert!(first.2);
        let again = begin(&mut c, r, AUTO, key).unwrap().unwrap();
        assert_eq!(again.0, first.0);
        assert!(!again.2);
        assert_eq!(attempts::history(&c, s, r).unwrap().starts, 1);
    }
}
