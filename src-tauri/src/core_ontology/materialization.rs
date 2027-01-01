use foundation_core::owl::materialization::SnapshotDependencies;
use crate::owl::{Class, ClassType, Object, Property, PropertyType, Triple};
use foundation_core::owl::materialization::ComputedPropertyKind;

const ORIGIN: &str = "core_ontology_sync";

pub fn sync_schema(conn: &mut crate::owl::Connection) -> Result<(), String> {
    crate::owl::with_transaction(conn, |conn| {
        const CLASS: &str = "foundation:CalculatedValueMaterialization";
        if !Class::exists(conn, CLASS) {
            Class::new(CLASS)
                .assert(
                    conn,
                    ClassType::OwlClass,
                    "Calculated Value Materialization",
                    "sync_alt",
                    Some("foundation:AbstractContinuant"),
                    ORIGIN,
                )
                .map_err(|error| error.to_string())?;
        }
        for (iri, kind, label, range) in [
            (
                "foundation:materializationSubject",
                PropertyType::ObjectProperty,
                "Materialization Subject",
                "owl:Thing",
            ),
            (
                "foundation:materializationProperty",
                PropertyType::ObjectProperty,
                "Materialization Property",
                "rdf:Property",
            ),
            (
                "foundation:sourceSnapshotTx",
                PropertyType::DatatypeProperty,
                "Source Snapshot Transaction",
                "xsd:integer",
            ),
            (
                "foundation:materializationState",
                PropertyType::DatatypeProperty,
                "Materialization State",
                "xsd:string",
            ),
        ] {
            match Property::get(conn, iri).map_err(|error| error.to_string())? {
                Some(property)
                    if property.property_type == kind
                        && property.domains == [CLASS]
                        && property.ranges == [range] => {}
                Some(_) => {
                    return Err(format!(
                        "Incompatible calculated materialization schema for {iri}"
                    ))
                }
                None => Property::new(iri)
                    .assert(
                        conn,
                        kind,
                        label,
                        None,
                        &[CLASS],
                        Some(range),
                        if iri == "foundation:sourceSnapshotTx" {
                            Some("unit:Dimensionless")
                        } else {
                            None
                        },
                        ORIGIN,
                    )
                    .map_err(|error| error.to_string())?,
            }
        }
        Ok(())
    })
}

/// Record an observation in the caller's guarded transaction without changing
/// the prior value or storing an error payload.
pub(crate) fn record_observation(
    conn: &mut crate::owl::Connection,
    owner: &str,
    property: &str,
    snapshot: i64,
    state: &str,
) -> Result<(), String> {
    let record = formula_materialization_iri(owner, property);
    let mut facts = formula_materialization_facts(&record, owner, property, snapshot);
    facts.push(Triple::new(record, "foundation:materializationState", Object::Literal {
        value: state.into(), datatype: Some("xsd:string".into()), language: None,
    }));
    crate::owl::assert_raw_triples(conn, &facts, "formula_worker").map(|_| ())
}

pub fn formula_materialization_iri(instance: &str, property: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(instance.as_bytes());
    hash.update([0]);
    hash.update(property.as_bytes());
    format!(
        "foundation:CalculatedValueMaterialization_{}",
        hex::encode(hash.finalize())
    )
}

pub fn formula_materialization_facts(
    record: &str,
    instance: &str,
    property: &str,
    source_snapshot_tx: i64,
) -> Vec<Triple> {
    vec![
        Triple::new(
            record,
            "rdf:type",
            Object::Iri("foundation:CalculatedValueMaterialization".into()),
        ),
        Triple::new(
            record,
            "rdfs:label",
            Object::Literal {
                value: "Calculated value materialization".into(),
                datatype: Some("xsd:string".into()),
                language: None,
            },
        ),
        Triple::new(
            record,
            "foundation:materializationSubject",
            Object::Iri(instance.into()),
        ),
        Triple::new(
            record,
            "foundation:materializationProperty",
            Object::Iri(property.into()),
        ),
        Triple::new(
            record,
            "foundation:sourceSnapshotTx",
            Object::Integer(source_snapshot_tx),
        ),
    ]
}

/// Atomically stores a formula output and its read-snapshot provenance. `None`
/// dependency subjects mean that any change to the predicate invalidates this
/// snapshot; `Some(subject)` narrows validation to one source instance.
// @story foundation:UserStory_1797027681280
// @ac foundation:AcceptanceCriterion_1797027698759
pub async fn append_formula_result_if_fresh(
    executor: &crate::owl::DbExecutor,
    instance: String,
    property: String,
    value: String,
    datatype: String,
    snapshot_tx: i64,
    dependencies: impl Into<SnapshotDependencies>,
) -> Result<i64, String> {
    append_result_if_fresh(executor, instance, property, value, datatype, snapshot_tx,
        dependencies.into(), ComputedPropertyKind::Formula).await
}

pub(crate) async fn append_aggregate_if_fresh(
    executor: &crate::owl::DbExecutor,
    instance: String,
    property: String,
    value: String,
    datatype: String,
    snapshot_tx: i64,
    dependencies: SnapshotDependencies,
) -> Result<i64, String> {
    append_result_if_fresh(executor, instance, property, value, datatype, snapshot_tx,
        dependencies, ComputedPropertyKind::Aggregation).await
}

async fn append_result_if_fresh(
    executor: &crate::owl::DbExecutor,
    instance: String,
    property: String,
    value: String,
    datatype: String,
    snapshot_tx: i64,
    mut dependencies: SnapshotDependencies,
    kind: ComputedPropertyKind,
) -> Result<i64, String> {
    let record = formula_materialization_iri(&instance, &property);
    let companions = formula_materialization_facts(&record, &instance, &property, snapshot_tx);
    if !dependencies.queries.is_empty() {
        dependencies.keys.push((Some(record.clone()), "foundation:sourceSnapshotTx".into()));
    }
    foundation_core::owl::materialization::write_computed_property_state_with_dependencies(
        executor,
        instance,
        property,
        Some((value, datatype)),
        record,
        "foundation:materializationState".to_string(),
        "current".to_string(),
        snapshot_tx,
        dependencies,
        companions,
        kind,
        "foundation:formula".to_string(),
        "foundation:aggregation".to_string(),
    )
    .await
}

// @story foundation:UserStory_1797027681280
// @ac foundation:AcceptanceCriterion_1797027698852
pub async fn append_formula_waiting_if_fresh(
    executor: &crate::owl::DbExecutor,
    instance: String,
    property: String,
    snapshot_tx: i64,
    dependencies: impl Into<SnapshotDependencies>,
) -> Result<i64, String> {
    let mut dependencies = dependencies.into();
    let record = formula_materialization_iri(&instance, &property);
    let companions = formula_materialization_facts(&record, &instance, &property, snapshot_tx);
    if !dependencies.queries.is_empty() {
        dependencies.keys.push((Some(record.clone()), "foundation:sourceSnapshotTx".into()));
    }
    foundation_core::owl::materialization::write_computed_property_state_with_dependencies(
        executor,
        instance,
        property,
        None,
        record,
        "foundation:materializationState".to_string(),
        "awaiting_input".to_string(),
        snapshot_tx,
        dependencies,
        companions,
        ComputedPropertyKind::Formula,
        "foundation:formula".to_string(),
        "foundation:aggregation".to_string(),
    )
    .await
}
