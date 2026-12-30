// @story foundation:UserStory_1798649316758
//! Upgrade the vocabulary on an existing installation. This must never
//! configure a default, fill a user's data or start an import on startup.
use crate::owl::{self, defaults::PREDICATE, Connection, Object, Property, PropertyType, Triple};

pub fn sync_schema(conn: &mut Connection) -> Result<(), String> {
    owl::with_transaction(conn, |conn| {
        let lock = Triple::new(PREDICATE, "foundation:isSystemLocked", Object::Boolean(true));
        if let Some(p) = Property::get(conn, PREDICATE).map_err(|e| e.to_string())? {
            if p.property_type != PropertyType::DatatypeProperty
                || p.domains != ["foundation:MetaProperty"]
                || p.ranges != ["rdfs:Literal"]
                || !p.is_functional
            {
                return Err(format!("Incompatible property definition: {PREDICATE}"));
            }
            if !owl::is_system_locked(conn, PREDICATE) {
                owl::assert_raw_triples(conn, &[lock], "core_ontology_sync")?;
            }
            return Ok(());
        }
        let iri = |p: &str, target: &str| Triple::new(PREDICATE, p, Object::Iri(target.into()));
        let text = |p: &str, value: &str| {
            Triple::new(
                PREDICATE,
                p,
                Object::Literal {
                    value: value.into(),
                    datatype: Some("xsd:string".into()),
                    language: None,
                },
            )
        };
        owl::assert_raw_triples(conn, &[
            lock,
            iri("rdf:type","owl:DatatypeProperty"),
            iri("rdf:type","owl:FunctionalProperty"),
            iri("rdfs:domain","foundation:MetaProperty"),
            iri("rdfs:range","rdfs:Literal"),
            text("rdfs:label","Valor padrão"),
            text("rdfs:comment","A typed initial value for a plain data property. Only fill missing values in its domain."),
        ], "core_ontology_sync")?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn property_defaults_upgrade_older_schema_once_and_leave_data_unchanged() {
        let mut conn = crate::eavto::test_helpers::setup_test_db();
        sync_schema(&mut conn).unwrap();
        let first = owl::current_snapshot_tx(&conn).unwrap();
        sync_schema(&mut conn).unwrap();
        assert_eq!(first, owl::current_snapshot_tx(&conn).unwrap());
        let prop = Property::get(&conn, PREDICATE).unwrap().unwrap();
        assert!(prop.is_functional);
        assert!(owl::is_system_locked(&conn, PREDICATE));
        assert!(Property::new(PREDICATE)
            .assert(
                &mut conn, PropertyType::DatatypeProperty, "Changed", None,
                &["foundation:MetaProperty"], Some("rdfs:Literal"), None, "test",
            )
            .is_err());
        sync_schema(&mut conn).unwrap();
        assert_eq!(first, owl::current_snapshot_tx(&conn).unwrap());
        assert_eq!(prop.ranges, ["rdfs:Literal"]);
        assert!(owl::find_entities_with_predicate(&conn, PREDICATE)
            .unwrap()
            .is_empty());
    }
}
