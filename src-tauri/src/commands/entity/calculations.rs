//! Add the same calculated-field evidence to visible widget values as to the Inspector.
// @story foundation:UserStory_1798720457230
// @ac foundation:AcceptanceCriterion_1798720439209
use crate::commands::formula_worker::{self, FormulaWorker};
use crate::core_ontology::semantic_widget_data::{EntityRecordRow, EntityRecordsSource, SnapshotPropertyPage};
use crate::owl::Connection;
use std::collections::HashMap;

pub(super) struct Projection<'a> {
    conn: &'a Connection,
    worker: Option<&'a FormulaWorker>,
    snapshot: i64,
    calculated: HashMap<String, bool>,
    states: HashMap<(String, String), String>,
}

impl<'a> Projection<'a> {
    pub(super) fn new(conn: &'a Connection, worker: Option<&'a FormulaWorker>, snapshot: i64) -> Self {
        Self { conn, worker, snapshot, calculated: HashMap::new(), states: HashMap::new() }
    }

    pub(super) fn state(&mut self, owner: &str, property: &str) -> Option<String> {
        let conn = self.conn;
        if !*self.calculated.entry(property.into()).or_insert_with(|| {
            ["foundation:formula", "foundation:aggregation", "foundation:queryConfig"].iter()
                .any(|p| crate::owl::get_literal_property(conn, property, p).ok().flatten().is_some())
        }) {
            return None;
        }
        let key = (owner.to_owned(), property.to_owned());
        Some(self.states.entry(key).or_insert_with(|| {
            if let Some(phase) = self.worker.and_then(|w| w.field_phase(owner, property)) {
                return phase.into();
            }
            formula_worker::display::at_snapshot(conn, owner, property, self.snapshot)
                .unwrap_or_else(|_| "unknown".into())
        }).clone())
    }

    pub(super) fn page(&mut self, page: &mut SnapshotPropertyPage) {
        page.calculation_state = self.state(&page.entity_iri, &page.property_iri);
        for item in &mut page.items {
            for child in item.projected_properties.iter_mut().flatten() {
                self.page(child);
            }
        }
    }

    pub(super) fn rows(&mut self, rows: &mut [EntityRecordRow], sources: &[EntityRecordsSource]) {
        for row in rows {
            let Some(source) = sources.iter().find(|s| s.alias == row.source_alias) else { continue };
            for (column, property) in &source.fields {
                if let Some(state) = self.state(&row.entity_iri, property) {
                    row.calculation_states.insert(column.clone(), state);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owl::{self, Object, Triple};

    // @bug foundation:Bug_1798651806892
    // @ac foundation:AcceptanceCriterion_1798651817669
    #[test]
    fn inspector_and_widget_read_one_receipt_without_evaluating_or_writing() {
        let mut conn = foundation_core::eavto::test_helpers::setup_test_db();
        let owner = "test:item";
        let property = "test:links";
        let iri = |s: &str,p: &str,o: &str| Triple::new(s,p,Object::Iri(o.into()));
        let definition = r#"{"targetClass":"test:Other","filters":[]}"#;
        owl::assert_raw_triples(&mut conn, &[
            iri("test:Owner", "rdf:type", "owl:Class"),
            iri("test:Other", "rdf:type", "owl:Class"),
            iri(owner, "rdf:type", "test:Owner"),
            iri(property, "rdf:type", "owl:ObjectProperty"),
            iri(property, "rdfs:domain", "test:Owner"),
            iri(property, "rdfs:range", "test:Other"),
            Triple::new(property, "foundation:queryConfig", Object::Literal {
                value: definition.into(), datatype: Some("xsd:string".into()), language: None,
            }),
        ], "test").unwrap();
        let check = |conn: &Connection, expected: &str, count: usize| {
            let before = owl::current_snapshot_tx(conn).unwrap();
            owl::with_read_snapshot(conn, |conn, tx| {
                let individual = owl::Individual::get(conn, owner).unwrap().unwrap();
                let data = super::super::individual::get_individual_data(conn, owner, (1,2,3), individual, tx)?;
                let props = data.properties.iter().filter(|p| p.property == property).collect::<Vec<_>>();
                assert_eq!(props.len(), count.max(1));
                assert!(props.iter().all(|p| p.is_query_property && p.is_empty == (count == 0)
                    && p.calculation_state.as_deref() == Some(expected)), "expected {expected}, received {:?}", props.iter().map(|p| (p.is_query_property, p.is_empty, &p.calculation_state)).collect::<Vec<_>>());
                let mut result = crate::core_ontology::semantic_widget_data::get_entity_property_snapshot(
                    conn, owner, &[property.into()], Some(tx), 20, None,
                )?;
                let page = &mut result.properties[0];
                Projection::new(conn, None, tx).page(page);
                assert_eq!(page.calculation_state.as_deref(), Some(expected));
                assert_eq!(page.items.len(), count);
                Ok(())
            }).unwrap();
            assert_eq!(owl::current_snapshot_tx(conn).unwrap(), before);
        };
        check(&conn, "pending", 0);
        let tx = owl::current_snapshot_tx(&conn).unwrap();
        crate::core_ontology::materialization::record_observation(&mut conn, owner, property, tx, "query_empty").unwrap();
        check(&conn, "empty", 0);
        check(&conn, "empty", 0);
        owl::assert_raw_triples(&mut conn, &[
            iri("test:a", "rdf:type", "test:Other"),
            iri("test:b", "rdf:type", "test:Other"),
        ], "test").unwrap();
        check(&conn, "pending", 0);
        owl::assert_raw_triples(&mut conn, &[
            iri(owner, property, "test:a"),
            iri(owner, property, "test:b"),
        ], "test").unwrap();
        check(&conn, "current", 2);
    }
}
