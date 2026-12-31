use crate::core_ontology::data_sync::DATASOURCE_STATUS_ACTIVE;
use crate::data_sync::source::{
    default_transform_trigger_mode, TRANSFORM_TRIGGER_AFTER_EVENT, TRANSFORM_TRIGGER_AFTER_EXTRACT,
    TRANSFORM_TRIGGER_MANUAL, TRANSPORT_INTEGRATED_LIBRARY, TRANSPORT_REQUEST,
};
use crate::owl::{self, Connection};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const STATUS: &str = "foundation:hasStatus";
const TRANSPORT: &str = "foundation:transportKind";
const MODE: &str = "foundation:transformTriggerMode";
const CONNECTOR: &str = "foundation:usesConnector";
const AUTOMATION: &str = "foundation:transformAutomation";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trigger {
    Event,
    Extraction,
    Resume,
    ConfigurationChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConfigurationIssue {
    MissingConnector,
    MissingAutomation,
    UnsupportedMode,
}

impl ConfigurationIssue {
    pub(super) fn action(self) -> &'static str {
        match self {
            Self::MissingConnector => "Set usesConnector on the request DataSource",
            Self::MissingAutomation => "Set transformAutomation for the automatic trigger",
            Self::UnsupportedMode => "Correct transformTriggerMode",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Configuration {
    pub(super) mode: String,
    pub(super) automation: String,
    pub(super) integrated_library: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Readiness {
    Disabled,
    Incomplete(ConfigurationIssue),
    Ready(Configuration),
}

// Read only the dependencies of the automatic transform. Extraction, credentials,
// connection error reporting and manual transforms keep their own contracts.
pub(super) fn readiness(conn: &Connection, source: &str) -> Result<Readiness, String> {
    if iri(conn, source, STATUS)?.as_deref() != Some(DATASOURCE_STATUS_ACTIVE) {
        return Ok(Readiness::Disabled);
    }
    let transport = literal(conn, source, TRANSPORT)?;
    let transport = transport.as_deref().unwrap_or(TRANSPORT_REQUEST);
    let configured_mode = literal(conn, source, MODE)?;
    let mode = configured_mode
        .as_deref()
        .unwrap_or_else(|| default_transform_trigger_mode(transport));
    match mode {
        TRANSFORM_TRIGGER_MANUAL => return Ok(Readiness::Disabled),
        TRANSFORM_TRIGGER_AFTER_EVENT | TRANSFORM_TRIGGER_AFTER_EXTRACT => {}
        _ => return Ok(Readiness::Incomplete(ConfigurationIssue::UnsupportedMode)),
    }
    if transport == TRANSPORT_REQUEST && iri(conn, source, CONNECTOR)?.is_none() {
        return Ok(Readiness::Incomplete(ConfigurationIssue::MissingConnector));
    }
    let Some(automation) = iri(conn, source, AUTOMATION)? else {
        return Ok(if configured_mode.is_some() {
            Readiness::Incomplete(ConfigurationIssue::MissingAutomation)
        } else {
            Readiness::Disabled
        });
    };
    Ok(Readiness::Ready(Configuration {
        mode: mode.to_owned(),
        automation,
        integrated_library: transport == TRANSPORT_INTEGRATED_LIBRARY,
    }))
}

fn iri(conn: &Connection, source: &str, property: &str) -> Result<Option<String>, String> {
    owl::get_iri_property(conn, source, property).map_err(|error| error.to_string())
}

fn literal(conn: &Connection, source: &str, property: &str) -> Result<Option<String>, String> {
    owl::get_literal_property(conn, source, property).map_err(|error| error.to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Skip,
    Report(ConfigurationIssue),
    Run,
}

pub(super) fn decide(
    previous: Option<&Readiness>,
    current: &Readiness,
    trigger: Trigger,
) -> Decision {
    match current {
        Readiness::Disabled => Decision::Skip,
        Readiness::Incomplete(issue) if previous != Some(current) => Decision::Report(*issue),
        Readiness::Incomplete(_) => Decision::Skip,
        Readiness::Ready(config) => {
            let enabled = match trigger {
                Trigger::Event => config.mode == TRANSFORM_TRIGGER_AFTER_EVENT,
                Trigger::Extraction => config.mode == TRANSFORM_TRIGGER_AFTER_EXTRACT,
                Trigger::Resume => true,
                Trigger::ConfigurationChanged => previous != Some(current),
            };
            if enabled {
                Decision::Run
            } else {
                Decision::Skip
            }
        }
    }
}

#[derive(Default)]
pub(super) struct SourceCheck {
    pub(super) previous: tokio::sync::Mutex<Option<Readiness>>,
    wake_queued: AtomicBool,
}

impl SourceCheck {
    pub(super) fn queue_wake(&self) -> bool {
        !self.wake_queued.swap(true, Ordering::AcqRel)
    }

    pub(super) fn begin_wake(&self) {
        self.wake_queued.store(false, Ordering::Release);
    }

    pub(super) fn remember(
        previous: &mut Option<Readiness>,
        current: Readiness,
        decision: &Decision,
        trigger: Trigger,
    ) {
        if let Readiness::Ready(config) = &current {
            // A live event with the wrong mode must not consume the repair.
            // For integrated sources, live work does not resume scoped history.
            if decision != &Decision::Run
                || (trigger == Trigger::Event && config.integrated_library)
            {
                return;
            }
        }
        *previous = Some(current);
    }
}

#[derive(Default)]
pub(super) struct AutomaticSources(Mutex<HashMap<String, Arc<SourceCheck>>>);

impl AutomaticSources {
    pub(super) fn track(&self, source: &str) -> Arc<SourceCheck> {
        let mut sources = self.0.lock().unwrap_or_else(|error| error.into_inner());
        sources.entry(source.to_owned()).or_default().clone()
    }

    pub(super) fn changed(&self, source: &str, predicates: &[String]) -> bool {
        let configuration_written = predicates.iter().any(|predicate| {
            matches!(
                predicate.as_str(),
                TRANSPORT | MODE | CONNECTOR | AUTOMATION
            )
        });
        let status_written = predicates.iter().any(|predicate| predicate == STATUS);
        if !configuration_written && !status_written {
            return false;
        }
        let mut sources = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if configuration_written {
            // These predicates can also announce sources created after startup.
            return sources.entry(source.to_owned()).or_default().queue_wake();
        }
        sources.get(source).is_some_and(|check| check.queue_wake())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_ontology::data_sync::{self, DATASOURCE_STATUS_PAUSED};
    use crate::owl::{DbExecutor, Individual, Object};
    use chrono::Utc;
    use std::collections::HashSet;

    const A: &str = "foundation:DataSource_automatic_test_a";
    const B: &str = "foundation:DataSource_automatic_test_b";
    const LINK: &str = "foundation:Connector_automatic_test";
    const PROCESS: &str = "foundation:Automation_automatic_test";
    const RAW_A: &str = "foundation:RawDataRecord_automatic_test_a";
    const RAW_B: &str = "foundation:RawDataRecord_automatic_test_b";

    fn fixture() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let mut conn =
            crate::eavto::connection::initialize_db(&dir.path().join("test.db")).unwrap();
        owl::seed_icon_library(&mut conn);
        data_sync::sync_schema(&mut conn).unwrap();
        (dir, conn)
    }

    fn entity(conn: &mut Connection, subject: &str, class: &str) {
        if owl::Class::get(conn, class).unwrap().is_none() {
            let result = crate::ai::functions::execute_tool(
                conn,
                &crate::ai::functions::ToolCall {
                    name: "define_class".into(),
                    arguments: serde_json::json!({
                        "operations": [{
                            "iri": class, "label": class, "super_classes": ["owl:Thing"],
                        }],
                    }),
                },
                None,
                None,
            );
            assert!(result.success, "{:?}", result.error);
        }
        Individual::new(subject)
            .assert(conn, class, subject, "sync", "test")
            .unwrap();
    }

    fn set_iri(conn: &mut Connection, subject: &str, property: &str, value: &str) {
        Individual::clear_property(conn, subject, property, "test").unwrap();
        Individual::new(subject)
            .add_property(conn, property, vec![Object::Iri(value.into())], "test")
            .unwrap();
    }

    fn set_literal(conn: &mut Connection, subject: &str, property: &str, value: &str) {
        Individual::clear_property(conn, subject, property, "test").unwrap();
        Individual::new(subject)
            .add_property(
                conn,
                property,
                vec![Object::Literal {
                    value: value.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                }],
                "test",
            )
            .unwrap();
    }

    fn stage(conn: &mut Connection, source: &str, status: &str, raw: &str) {
        entity(conn, source, "foundation:DataSource");
        set_iri(conn, source, STATUS, status);
        entity(conn, raw, "foundation:RawDataRecord");
        set_iri(conn, raw, "foundation:belongsToDataSource", source);
        set_iri(conn, raw, STATUS, "foundation:Pending");
    }

    #[test]
    fn paused_source_does_not_require_a_connector() {
        let (_dir, mut conn) = fixture();
        stage(&mut conn, A, DATASOURCE_STATUS_PAUSED, RAW_A);
        set_literal(&mut conn, A, MODE, "invalid_mode");
        let state = readiness(&conn, A).unwrap();
        assert_eq!(state, Readiness::Disabled);
        assert_eq!(decide(None, &state, Trigger::Resume), Decision::Skip);
    }

    #[test]
    fn missing_automation_is_an_error_only_for_an_explicit_automatic_mode() {
        let (_dir, mut conn) = fixture();
        stage(&mut conn, A, DATASOURCE_STATUS_ACTIVE, RAW_A);
        entity(&mut conn, LINK, "foundation:ExternalServiceConnector");
        set_iri(&mut conn, A, CONNECTOR, LINK);
        assert_eq!(readiness(&conn, A).unwrap(), Readiness::Disabled);
        set_literal(&mut conn, A, MODE, TRANSFORM_TRIGGER_AFTER_EXTRACT);
        let missing = Readiness::Incomplete(ConfigurationIssue::MissingAutomation);
        assert_eq!(readiness(&conn, A).unwrap(), missing);
        assert_eq!(
            decide(None, &missing, Trigger::Resume),
            Decision::Report(ConfigurationIssue::MissingAutomation)
        );
        set_literal(&mut conn, A, MODE, TRANSFORM_TRIGGER_MANUAL);
        assert_eq!(readiness(&conn, A).unwrap(), Readiness::Disabled);
        set_literal(&mut conn, A, MODE, "unknown_mode");
        assert_eq!(
            readiness(&conn, A).unwrap(),
            Readiness::Incomplete(ConfigurationIssue::UnsupportedMode)
        );
    }

    async fn evaluate(
        db: &DbExecutor,
        check: &SourceCheck,
        source: &'static str,
        trigger: Trigger,
    ) -> Decision {
        let mut last = check.previous.lock().await;
        if trigger == Trigger::ConfigurationChanged {
            check.begin_wake();
        }
        let current = db
            .read(move |conn| owl::with_read_snapshot(conn, |conn, _| readiness(conn, source)))
            .await
            .unwrap();
        let decision = decide(last.as_ref(), &current, trigger);
        SourceCheck::remember(&mut last, current, &decision, trigger);
        decision
    }

    #[tokio::test]
    async fn committed_repair_wakes_only_the_affected_source() {
        let (dir, mut conn) = fixture();
        stage(&mut conn, A, DATASOURCE_STATUS_ACTIVE, RAW_A);
        stage(&mut conn, B, DATASOURCE_STATUS_ACTIVE, RAW_B);
        entity(&mut conn, PROCESS, "foundation:Automation");
        entity(&mut conn, LINK, "foundation:ExternalServiceConnector");
        for source in [A, B] {
            set_iri(&mut conn, source, AUTOMATION, PROCESS);
        }
        set_literal(&mut conn, B, TRANSPORT, TRANSPORT_INTEGRATED_LIBRARY);
        let (tx, mut changes) = tokio::sync::mpsc::unbounded_channel();
        let db = DbExecutor::new_with_notify(conn, dir.path().join("test.db"), Some(tx));
        let watch = AutomaticSources::default();
        let a = watch.track(A);
        let b = watch.track(B);
        let snapshot = db.current_snapshot_tx().await.unwrap();
        assert_eq!(
            evaluate(&db, &a, A, Trigger::Resume).await,
            Decision::Report(ConfigurationIssue::MissingConnector)
        );
        assert_eq!(evaluate(&db, &b, B, Trigger::Resume).await, Decision::Run);
        assert_eq!(evaluate(&db, &b, B, Trigger::Event).await, Decision::Run);
        assert_eq!(
            evaluate(&db, &b, B, Trigger::Extraction).await,
            Decision::Skip
        );

        // Force ten stale timer or ingress checks. They neither submit a RAW
        // nor write a status, receipt or deadline for the preflight failure.
        for _ in 0..10 {
            assert_eq!(evaluate(&db, &a, A, Trigger::Resume).await, Decision::Skip);
        }
        assert_eq!(db.current_snapshot_tx().await.unwrap(), snapshot);
        assert!(!watch.changed(A, &["rdfs:label".into()]));
        assert!(!watch.changed(RAW_A, &[STATUS.into()]));

        db.write(|conn| {
            let result = crate::ai::functions::execute_tool(
                conn,
                &crate::ai::functions::ToolCall {
                    name: "replace_property_values".into(),
                    arguments: serde_json::json!({
                        "operations": [{ "iri": A, "property_iri": CONNECTOR, "values": [LINK] }],
                    }),
                },
                None,
                None,
            );
            if !result.success {
                return Err(result
                    .error
                    .unwrap_or_else(|| "source repair failed".into()));
            }
            Ok(String::new())
        })
        .await
        .unwrap();
        let (subjects, _, _) =
            tokio::time::timeout(std::time::Duration::from_secs(3), changes.recv())
                .await
                .unwrap()
                .unwrap();
        let predicates = subjects.get(A).expect("committed source configuration");
        assert_eq!(evaluate(&db, &a, A, Trigger::Event).await, Decision::Skip);
        assert!(watch.changed(A, predicates));
        assert!(!watch.changed(A, predicates));
        assert_eq!(
            evaluate(&db, &a, A, Trigger::ConfigurationChanged).await,
            Decision::Run
        );
        assert!(watch.changed(A, predicates));
        assert_eq!(
            evaluate(&db, &a, A, Trigger::ConfigurationChanged).await,
            Decision::Skip
        );
        assert_eq!(evaluate(&db, &a, A, Trigger::Event).await, Decision::Skip);
        assert_eq!(
            evaluate(&db, &a, A, Trigger::Extraction).await,
            Decision::Run
        );
        db.read(|conn| {
            for (source, raw) in [(A, RAW_A), (B, RAW_B)] {
                let (items, invalid) = data_sync::list_eligible_raw_iris_for_raws(
                    conn,
                    source,
                    10,
                    Utc::now(),
                    &HashSet::new(),
                    None,
                )?;
                assert_eq!(items, [raw]);
                assert!(invalid.is_empty());
                assert_eq!(data_sync::attempts::history(conn, source, raw)?.starts, 0);
                assert!(literal(conn, raw, "foundation:rawNextRetryAt")?.is_none());
                assert!(literal(conn, raw, "foundation:transformError")?.is_none());
            }
            Ok(())
        })
        .await
        .unwrap();

        drop(db);
        let path = dir.path().join("test.db");
        let reopened = DbExecutor::new(Connection::open(&path).unwrap(), path);
        assert_eq!(
            evaluate(
                &reopened,
                &AutomaticSources::default().track(A),
                A,
                Trigger::Resume,
            )
            .await,
            Decision::Run
        );
    }
}
