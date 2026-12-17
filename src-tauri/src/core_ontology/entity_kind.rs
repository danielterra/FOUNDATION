use crate::owl::{self, Class, Connection, Individual, Property, Result};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntityKind {
    Class,
    Individual,
}

pub fn resolve_entity_kind(conn: &Connection, iri: &str) -> Result<Option<EntityKind>> {
    if Class::exists(conn, iri) {
        return Ok(Some(EntityKind::Class));
    }

    if Individual::exists(conn, iri)? {
        return Ok(Some(EntityKind::Individual));
    }

    Ok(None)
}

pub fn resolve_entity_kinds(
    conn: &Connection,
    iris: &[String],
) -> Result<HashMap<String, EntityKind>> {
    if iris.is_empty() {
        return Ok(HashMap::new());
    }
    let started = std::time::Instant::now();
    let mut kinds = HashMap::with_capacity(iris.len());
    let mut type_batches = 0;
    let mut point_fallbacks = 0;
    const TYPE: &str = "rdf:type";

    // The scalar lookup uses the latest transaction when a predicate is functional.
    // An explicitly typed resource is known to exist without a second lookup.
    if !Property::is_functional(conn, TYPE).unwrap_or(false) {
        for batch in iris.chunks(500) {
            type_batches += 1;
            let Ok(types) = owl::get_predicates_for_subjects(conn, batch, &[TYPE]) else {
                continue;
            };
            for (subject, _, value) in types {
                if matches!(value.as_iri(), Some("owl:Class" | "rdfs:Class")) {
                    kinds.insert(subject, EntityKind::Class);
                } else {
                    kinds.entry(subject).or_insert(EntityKind::Individual);
                }
            }
        }
    }

    let mut seen = HashSet::new();

    for iri in iris {
        if !seen.insert(iri.as_str()) {
            continue;
        }

        if Class::is_builtin_root(iri) {
            kinds.insert(iri.clone(), EntityKind::Class);
        } else if !kinds.contains_key(iri) {
            point_fallbacks += 1;
            if let Some(kind) = resolve_entity_kind(conn, iri)? {
                kinds.insert(iri.clone(), kind);
            }
        }
    }

    if started.elapsed().as_millis() >= 100 {
        crate::diagnostics::log_backend("debug", &format!(
            "[INSPECTOR] entity_kind_batch subjects={} type_batches={type_batches} point_fallbacks={point_fallbacks} elapsed_us={}",
            seen.len(), started.elapsed().as_micros(),
        ));
    }

    Ok(kinds)
}

#[cfg(test)]
mod tests {
    use super::{resolve_entity_kind, resolve_entity_kinds, EntityKind};

    #[test]
    fn batched_kinds_match_scoped_point_reads() {
        use crate::eavto::{store, Object, Triple};

        let mut conn = crate::eavto::test_helpers::setup_test_db();
        let type_fact = |subject: &str, value: &str| {
            Triple::new(subject, "rdf:type", Object::Iri(value.into()))
        };
        let fact = Triple::new(
            "test:retired",
            "rdfs:label",
            Object::Literal {
                value: "retired".into(),
                datatype: None,
                language: None,
            },
        );
        let mut records = vec![
            fact.clone(),
            type_fact("test:class", "test:Ordinary"),
            type_fact("test:class", "owl:Class"),
            type_fact("test:rdfs", "rdfs:Class"),
            type_fact("owl:Thing", "test:Ordinary"),
            Triple::new(
                "test:reference",
                "test:link",
                Object::Iri("test:retired".into()),
            ),
            Triple::new(
                "test:literal-type",
                "rdf:type",
                Object::Literal {
                    value: "owl:Class".into(),
                    datatype: None,
                    language: None,
                },
            ),
        ];
        let mut iris = vec![
            "test:retired",
            "test:reference",
            "test:missing",
            "test:class",
            "test:rdfs",
            "test:literal-type",
            "owl:Thing",
            "rdfs:Class",
            "rdfs:Resource",
            "owl:Class",
            "test:class",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
        for i in 0..320 {
            let iri = format!("test:instance-{i}");
            records.push(type_fact(&iri, "test:Ordinary"));
            iris.push(iri);
        }
        store::assert_triples(&mut conn, &records, "test").unwrap();
        store::retract_triples(&mut conn, &[fact], "test").unwrap();
        crate::owl::with_read_snapshot(&conn, |conn, _| {
            let started = std::time::Instant::now();
            let point = iris
                .iter()
                .filter_map(|iri| {
                    resolve_entity_kind(conn, iri)
                        .unwrap()
                        .map(|kind| (iri.clone(), kind))
                })
                .collect();
            let point_us = started.elapsed().as_micros();
            let started = std::time::Instant::now();
            let batch = resolve_entity_kinds(conn, &iris).unwrap();
            let batch_us = started.elapsed().as_micros();
            assert_eq!(batch, point);
            eprintln!(
                "entity_kind_equivalence subjects={} point_us={point_us} batch_us={batch_us}",
                iris.len()
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn entity_kind_serializes_for_frontend_discriminator() {
        assert_eq!(
            serde_json::to_string(&EntityKind::Class).unwrap(),
            "\"class\""
        );
        assert_eq!(
            serde_json::to_string(&EntityKind::Individual).unwrap(),
            "\"individual\""
        );
    }
}
