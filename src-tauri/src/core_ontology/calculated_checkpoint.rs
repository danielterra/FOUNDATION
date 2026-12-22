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
        for property in [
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
