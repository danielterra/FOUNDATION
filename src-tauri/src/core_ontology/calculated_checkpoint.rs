//! Generic ontology schema for calculated-property replay checkpoints.
//!
//! The canonical schema also ships in foundation-core's base ontology. This
//! idempotent synchronizer brings existing local databases forward; it never
//! seeds checkpoint individuals, which are created deterministically at runtime.

use crate::owl::{Class, ClassType, Connection, Property, PropertyType};

const ORIGIN: &str = "core_ontology_sync";
const CLASS: &str = "foundation:CalculatedPropertyCheckpoint";

pub fn sync_schema(conn: &mut Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        if !Class::exists(conn, CLASS) {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "Calculated Property Checkpoint",
                    "sync_alt",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|e| e.to_string())?;
        }

        ensure_property(
            conn,
            "foundation:checkpointForInstance",
            PropertyType::ObjectProperty,
            "Checkpoint For Instance",
            "owl:Thing",
        )?;
        ensure_property(
            conn,
            "foundation:checkpointForProperty",
            PropertyType::ObjectProperty,
            "Checkpoint For Property",
            "rdf:Property",
        )?;
        ensure_property(
            conn,
            "foundation:processedThroughTx",
            PropertyType::DatatypeProperty,
            "Processed Through Transaction",
            "xsd:integer",
        )?;
        // @story foundation:UserStory_1797955838984
        // @ac foundation:AcceptanceCriterion_1797955881541
        ensure_property(
            conn,
            "foundation:temporalCheckpoint",
            PropertyType::DatatypeProperty,
            "Temporal evaluation time and next wake",
            "rdf:JSON",
        )?;
        ensure_property(
            conn,
            RECOVERY_CURSOR,
            PropertyType::DatatypeProperty,
            "Formula recovery cursor",
            "rdf:JSON",
        )?;
        for property in [
            RECOVERY_CURSOR,
            "foundation:temporalCheckpoint",
            "foundation:checkpointForInstance",
            "foundation:checkpointForProperty",
            "foundation:processedThroughTx",
        ] {
            crate::owl::cardinality::add_class_max_cardinality(conn, CLASS, property, 1, ORIGIN)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    })
}

const RECOVERY: &str = "foundation:CalculatedPropertyCheckpoint_FormulaRecovery";
const RECOVERY_CURSOR: &str = "foundation:formulaRecoveryCursor";

pub(crate) fn read_recovery_cursor(conn: &Connection) -> Result<Option<String>, String> {
    crate::owl::get_literal_property(conn, RECOVERY, RECOVERY_CURSOR).map_err(|e| e.to_string())
}

pub(crate) async fn save_recovery_cursor(
    executor: &crate::owl::DbExecutor,
    json: String,
) -> Result<(), String> {
    use crate::owl::{Object, Triple};
    executor.write(move |conn| {
        crate::owl::assert_raw_triples(conn, &[
            Triple::new(RECOVERY, "rdf:type", Object::Iri(CLASS.into())),
            Triple::new(RECOVERY, RECOVERY_CURSOR, Object::Literal {
                value: json, datatype: Some("rdf:JSON".into()), language: None,
            }),
        ], ORIGIN).map(|tx| tx.to_string())
    }).await.map(|_| ())
}

/// Lowest replay watermark per source predicate among COUNT and temporal checkpoints.
/// Purge keeps each predicate's snapshot anchor and every later event, while
/// unrelated predicates remain eligible for normal retention.
pub fn replay_history_floors(conn: &Connection) -> Result<Vec<(String, i64)>, String> {
    use std::collections::BTreeMap;
    let mut floors = BTreeMap::<String, i64>::new();
    let checkpoints = crate::owl::query_by_predicate(conn, "rdf:type")
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .filter(|triple| triple.object.as_iri() == Some(CLASS))
        .map(|triple| triple.subject)
        .collect::<Vec<_>>();

    for checkpoint in checkpoints {
        let property = crate::owl::query_by_entity_predicate(
            conn,
            &checkpoint,
            "foundation:checkpointForProperty",
        )
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .max_by_key(|triple| triple.tx)
        .and_then(|triple| triple.object.as_iri().map(str::to_owned));
        let watermark = crate::owl::query_by_entity_predicate(
            conn,
            &checkpoint,
            "foundation:processedThroughTx",
        )
        .map_err(|error| error.to_string())?
        .triples
        .into_iter()
        .max_by_key(|triple| triple.tx)
        .and_then(|triple| triple.object.as_literal()?.parse::<i64>().ok());
        let (Some(property), Some(watermark)) = (property, watermark) else {
            continue;
        };
        let aggregation =
            crate::owl::query_by_entity_predicate(conn, &property, "foundation:aggregation")
                .map_err(|error| error.to_string())?
                .triples
                .into_iter()
                .max_by_key(|triple| triple.tx)
                .and_then(|triple| triple.object.as_literal());
        let Some(aggregation) = aggregation else {
            continue;
        };
        let Ok(call) = foundation_core::owl::aggregation::parse_aggregation_call(&aggregation)
        else {
            continue;
        };
        if call.temporal.is_none() && call.func != foundation_core::owl::aggregation::AggregationFunc::Count {
            continue;
        }
        for predicate in call.temporal_predicates() {
            floors
                .entry(predicate)
                .and_modify(|floor| *floor = (*floor).min(watermark))
                .or_insert(watermark);
        }
    }
    Ok(floors.into_iter().collect())
}


/// Preserve a purge-start snapshot for every active replay-based aggregation.
/// Existing checkpoints may need an older floor. Read this on the serialized
/// writer before each batch so definitions created during maintenance are covered.
pub fn purge_replay_floors(
    conn: &Connection,
    initial_floors: &[(String, i64)],
    purge_start_tx: i64,
) -> Result<Vec<(String, i64)>, String> {
    use std::collections::BTreeMap;
    if purge_start_tx < 0 {
        return Err("purge snapshot cannot be negative".into());
    }
    let mut floors = initial_floors.iter().cloned().collect::<BTreeMap<_, _>>();
    for triple in crate::owl::query_by_predicate(conn, "foundation:aggregation")
        .map_err(|error| error.to_string())?.triples
    {
        let Some(definition) = triple.object.as_literal() else { continue };
        let Ok(call) = foundation_core::owl::aggregation::parse_aggregation_call(&definition) else { continue };
        if call.temporal.is_none() && call.func != foundation_core::owl::aggregation::AggregationFunc::Count {
            continue;
        }
        for predicate in call.temporal_predicates() {
            floors.entry(predicate)
                .and_modify(|floor| *floor = (*floor).min(purge_start_tx))
                .or_insert(purge_start_tx);
        }
    }
    Ok(floors.into_iter().collect())
}

fn ensure_property(
    conn: &mut Connection,
    iri: &str,
    kind: PropertyType,
    label: &str,
    range: &str,
) -> Result<(), String> {
    match Property::get(conn, iri).map_err(|error| error.to_string())? {
        Some(property)
            if property.property_type == kind
                && property.domains == [CLASS]
                && property.ranges == [range] =>
        {
            Ok(())
        }
        Some(_) => Err(format!(
            "Incompatible calculated checkpoint schema for {iri}"
        )),
        None => Property::new(iri)
            .assert(
                conn,
                kind,
                label,
                None,
                &[CLASS],
                Some(range),
                if iri == "foundation:processedThroughTx" {
                    Some("unit:Count")
                } else {
                    None
                },
                ORIGIN,
            )
            .map_err(|error| error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owl::Class;

    fn insert_checkpoint_fact(
        conn: &Connection,
        subject: &str,
        predicate: &str,
        object: Option<&str>,
        value: Option<&str>,
        integer: Option<i64>,
        datatype: Option<&str>,
        tx: i64,
    ) {
        conn.execute(
            "INSERT OR IGNORE INTO origins(id, name) VALUES (1, 'checkpoint-test')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO transactions(tx, origin, created_at) VALUES (?1, 'checkpoint-test', ?1)",
            [tx],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO triples(subject,predicate,object,object_value,object_type,
                                 object_datatype,object_integer,tx,origin_id,created_at,
                                 retracted,is_current)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,1,?8,0,1)",
            rusqlite::params![
                subject,
                predicate,
                object,
                value,
                if object.is_some() { "iri" } else { "literal" },
                datatype,
                integer,
                tx
            ],
        )
        .unwrap();
    }

    #[test]
    fn purge_floors_cover_new_aggregations_and_keep_older_checkpoints() {
        let directory = tempfile::tempdir().unwrap();
        let conn = foundation_core::eavto::initialize_db(&directory.path().join("purge-floors.sqlite")).unwrap();
        insert_checkpoint_fact(&conn, "test:count", "foundation:aggregation", None,
            Some("COUNT({{test:related}})"), None, Some("xsd:string"), 1);
        let floors = purge_replay_floors(&conn, &[("test:related".into(), 3)], 8).unwrap();
        assert_eq!(floors.iter().find(|(predicate, _)| predicate == "test:related").map(|(_, floor)| *floor), Some(3));
        insert_checkpoint_fact(&conn, "test:later", "foundation:aggregation", None,
            Some("COUNT({{test:other}})"), None, Some("xsd:string"), 2);
        let floors = purge_replay_floors(&conn, &[("test:related".into(), 3)], 8).unwrap();
        assert_eq!(floors.iter().find(|(predicate, _)| predicate == "test:related").map(|(_, floor)| *floor), Some(3));
        assert_eq!(floors.iter().find(|(predicate, _)| predicate == "test:other").map(|(_, floor)| *floor), Some(8));
    }

    #[tokio::test]
    async fn purge_preserves_anchor_and_rejects_stale_count_checkpoint() {
        use foundation_core::owl::materialization::{
            write_computed_property_if_snapshot_current, ComputedPropertyKind,
        };
        use crate::owl::{DbExecutor, Object, Triple};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("purge-checkpoint.sqlite");
        let mut conn = foundation_core::eavto::initialize_db(&path).unwrap();
        let text = |value: &str| Object::Literal {
            value: value.into(),
            datatype: Some("xsd:string".into()),
            language: None,
        };
        crate::owl::assert_raw_triples(&mut conn, &[
            Triple::new("test:count", "foundation:aggregation", text("COUNT({{test:source}})")),
            Triple::new("test:item", "test:source", text("older")),
        ], "test").unwrap();
        crate::owl::assert_raw_triples(&mut conn, &[
            Triple::new("test:item", "test:source", text("baseline")),
        ], "test").unwrap();
        let snapshot = crate::owl::current_snapshot_tx(&conn).unwrap();
        conn.execute(
            "UPDATE triples SET created_at=1 WHERE subject='test:item' AND predicate='test:source'",
            [],
        ).unwrap();
        crate::owl::assert_raw_triples(&mut conn, &[
            Triple::new("test:item", "test:source", text("changed")),
        ], "test").unwrap();

        let floors = purge_replay_floors(&conn, &[], snapshot).unwrap();
        assert!(crate::owl::maintenance::purge_superseded_before(&mut conn, 50, 500, &floors).unwrap() > 0);
        let anchor_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM triples WHERE subject='test:item' AND predicate='test:source' AND tx=?1)",
            [snapshot], |row| row.get(0),
        ).unwrap();
        assert!(anchor_exists, "purge must retain the snapshot anchor");

        let executor = DbExecutor::new(conn, path);
        let commit = |snapshot| write_computed_property_if_snapshot_current(
            &executor, "test:owner".into(), "test:count".into(), "1".into(),
            "xsd:integer".into(), snapshot,
            vec![(String::new(), "test:source".into())],
            vec![Triple::new("test:checkpoint", "foundation:processedThroughTx", Object::Integer(snapshot))],
            ComputedPropertyKind::Aggregation, "foundation:formula".into(), "foundation:aggregation".into(),
        );
        let error = commit(snapshot).await.unwrap_err();
        assert!(error.starts_with("calculated-property snapshot conflict"));
        let stale_checkpoint = executor.read(|conn| {
            crate::owl::get_literal_property(conn, "test:checkpoint", "foundation:processedThroughTx")
                .map_err(|error| error.to_string())
        }).await.unwrap();
        assert!(stale_checkpoint.is_none(), "conflict must not commit a checkpoint");

        let current = executor.read(|conn| crate::owl::current_snapshot_tx(conn)).await.unwrap();
        commit(current).await.unwrap();
        let saved = executor.read(|conn| {
            let count = crate::owl::query_by_entity_predicate(conn, "test:owner", "test:count")
                .map_err(|error| error.to_string())?.triples;
            let checkpoint = crate::owl::query_by_entity_predicate(conn, "test:checkpoint", "foundation:processedThroughTx")
                .map_err(|error| error.to_string())?.triples;
            Ok((count, checkpoint))
        }).await.unwrap();
        assert_eq!(saved.0[0].object.as_literal().as_deref(), Some("1"));
        assert_eq!(saved.0[0].object.datatype(), Some("xsd:integer"));
        assert_eq!(saved.1[0].object.as_literal().as_deref(), Some(current.to_string().as_str()));
        assert_eq!(saved.0[0].tx, saved.1[0].tx, "value and checkpoint must commit together");
    }

    #[test]
    fn schema_sync_is_idempotent_and_creates_no_runtime_checkpoint() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        sync_schema(&mut conn).unwrap();
        sync_schema(&mut conn).unwrap();
        assert!(Class::exists(&conn, CLASS));
        assert!(Class::get_instances(&conn, CLASS).unwrap().is_empty());
        let property = Property::get(&conn, "foundation:processedThroughTx")
            .unwrap()
            .unwrap();
        assert_eq!(property.ranges, ["xsd:integer"]);
        assert_eq!(property.unit.as_deref(), Some("unit:Count"));
    }

    #[test]
    fn replay_floors_cover_count_sources_and_filter_predicates() {
        let directory = tempfile::tempdir().unwrap();
        let conn =
            foundation_core::eavto::initialize_db(&directory.path().join("floors.sqlite")).unwrap();
        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-one",
            "rdf:type",
            Some(CLASS),
            None,
            None,
            None,
            1,
        );
        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-one",
            "foundation:checkpointForProperty",
            Some("test:count-one"),
            None,
            None,
            None,
            2,
        );
        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-one",
            "foundation:processedThroughTx",
            None,
            Some("8"),
            Some(8),
            Some("xsd:integer"),
            3,
        );
        insert_checkpoint_fact(
            &conn,
            "test:count-one",
            "foundation:aggregation",
            None,
            Some("COUNT({{test:related}})"),
            None,
            Some("xsd:string"),
            4,
        );

        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-two",
            "rdf:type",
            Some(CLASS),
            None,
            None,
            None,
            5,
        );
        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-two",
            "foundation:checkpointForProperty",
            Some("test:count-two"),
            None,
            None,
            None,
            6,
        );
        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-two",
            "foundation:processedThroughTx",
            None,
            Some("3"),
            Some(3),
            Some("xsd:integer"),
            7,
        );
        insert_checkpoint_fact(
            &conn,
            "test:count-two",
            "foundation:aggregation",
            None,
            Some(
                r#"CONTAR({{test:related}}) FILTER {"filters":[{"propertyIri":"test:status","operator":"eq","value":"active"}]}"#,
            ),
            None,
            Some("xsd:string"),
            8,
        );

        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-sum",
            "rdf:type",
            Some(CLASS),
            None,
            None,
            None,
            9,
        );
        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-sum",
            "foundation:checkpointForProperty",
            Some("test:sum"),
            None,
            None,
            None,
            10,
        );
        insert_checkpoint_fact(
            &conn,
            "test:checkpoint-sum",
            "foundation:processedThroughTx",
            None,
            Some("1"),
            Some(1),
            Some("xsd:integer"),
            11,
        );
        insert_checkpoint_fact(
            &conn,
            "test:sum",
            "foundation:aggregation",
            None,
            Some("SUM({{test:unrelated}}.test:value)"),
            None,
            Some("xsd:string"),
            12,
        );

        assert_eq!(
            replay_history_floors(&conn).unwrap(),
            vec![("test:related".into(), 3), ("test:status".into(), 3)]
        );
    }
}
