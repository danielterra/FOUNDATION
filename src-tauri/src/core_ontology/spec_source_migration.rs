use crate::owl::{self, Class, Connection, Individual, Object};
use serde::{Deserialize, Serialize};

const SPEC_CLASS: &str = "foundation:JsonRenderSpec";
const SPEC_SOURCE: &str = "foundation:specSource";
const ORIGIN: &str = "spec_source_json_migration";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SpecSourceMigration {
    pub migrated: usize,
    pub issues: Vec<String>,
}

/// Retype existing source literals without changing their lexical content.
pub fn migrate_spec_sources(conn: &mut Connection) -> Result<SpecSourceMigration, String> {
    let specs = Class::get_instances(conn, SPEC_CLASS).map_err(|error| error.to_string())?;
    let snapshot = owl::current_snapshot_tx(conn)?;
    let mut report = SpecSourceMigration::default();

    for iri in specs {
        let source = Individual::first_property_value_as_of(conn, &iri, SPEC_SOURCE, snapshot)
            .map_err(|error| error.to_string())?;
        let Some(Object::Literal {
            value,
            datatype: Some(datatype),
            language,
        }) = source
        else {
            continue;
        };
        if datatype != "xsd:string" {
            continue;
        }
        if let Err(error) = serde_json::from_str::<serde_json::Value>(&value) {
            report.issues.push(format!(
                "{iri}: invalid JSON at line {}, column {}",
                error.line(),
                error.column()
            ));
            continue;
        }
        let updated = Object::Literal {
            value: value.clone(),
            datatype: Some("rdf:JSON".into()),
            language,
        };
        if let Err(error) = Individual::new(&iri).replace_property_literals(
            conn,
            SPEC_SOURCE,
            vec![updated],
            ORIGIN,
        ) {
            report
                .issues
                .push(format!("{iri}: could not retype source: {error}"));
            continue;
        }
        let readback = owl::get_literal_property(conn, &iri, SPEC_SOURCE)
            .map_err(|error| error.to_string())?;
        if readback.as_deref() != Some(value.as_str()) {
            return Err(format!("{iri}: source readback differs after migration"));
        }
        report.migrated += 1;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eavto::{store, test_helpers::setup_test_db, Triple};

    #[test]
    fn migrates_only_valid_spec_strings_and_is_idempotent() {
        let mut conn = setup_test_db();
        Class::new(SPEC_CLASS)
            .assert(
                &mut conn,
                owl::ClassType::OwlClass,
                "Spec",
                "schema",
                Some("owl:Thing"),
                "test",
            )
            .unwrap();
        owl::Property::new(SPEC_SOURCE)
            .assert(
                &mut conn,
                owl::PropertyType::DatatypeProperty,
                "Source",
                None,
                &[SPEC_CLASS],
                Some("rdf:JSON"),
                None,
                "test",
            )
            .unwrap();
        let source = " { \"root\": \"root\", \"elements\": {} }\n";
        let literal = |value: &str, datatype: &str| Object::Literal {
            value: value.into(),
            datatype: Some(datatype.into()),
            language: None,
        };
        store::assert_triples(
            &mut conn,
            &[
                Triple::new("test:valid", "rdf:type", Object::Iri(SPEC_CLASS.into())),
                Triple::new("test:valid", SPEC_SOURCE, literal(source, "xsd:string")),
                Triple::new("test:invalid", "rdf:type", Object::Iri(SPEC_CLASS.into())),
                Triple::new(
                    "test:invalid",
                    SPEC_SOURCE,
                    literal("{invalid", "xsd:string"),
                ),
                Triple::new("test:typed", "rdf:type", Object::Iri(SPEC_CLASS.into())),
                Triple::new("test:typed", SPEC_SOURCE, literal("{}", "rdf:JSON")),
                Triple::new(
                    "test:other",
                    "rdf:type",
                    Object::Iri("test:OtherClass".into()),
                ),
                Triple::new("test:other", SPEC_SOURCE, literal("{}", "xsd:string")),
            ],
            "test",
        )
        .unwrap();
        let first = migrate_spec_sources(&mut conn).unwrap();
        assert_eq!(first.migrated, 1);
        assert_eq!(first.issues.len(), 1);
        assert!(first.issues[0].contains("test:invalid"));
        let snapshot = owl::current_snapshot_tx(&conn).unwrap();
        for (iri, expected, datatype) in [
            ("test:valid", source, "rdf:JSON"),
            ("test:invalid", "{invalid", "xsd:string"),
            ("test:typed", "{}", "rdf:JSON"),
            ("test:other", "{}", "xsd:string"),
        ] {
            assert_eq!(
                owl::get_literal_property(&conn, iri, SPEC_SOURCE)
                    .unwrap()
                    .as_deref(),
                Some(expected)
            );
            assert!(
                matches!(Individual::first_property_value_as_of(&conn, iri, SPEC_SOURCE, snapshot).unwrap(),
                Some(Object::Literal { value, datatype: Some(dt), .. }) if value == expected && dt == datatype)
            );
        }
        let compatibility =
            crate::core_ontology::semantic_catalog::inspect_semantic_spec_compatibility(
                &conn,
                "test:valid",
            )
            .unwrap();
        assert_eq!(compatibility.spec_source, source);
        let second = migrate_spec_sources(&mut conn).unwrap();
        assert_eq!(second.migrated, 0);
        assert_eq!(second.issues.len(), 1);
        assert_eq!(snapshot, owl::current_snapshot_tx(&conn).unwrap());
    }
}
